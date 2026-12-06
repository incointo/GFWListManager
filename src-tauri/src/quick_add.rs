use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

use crate::connection::{self, TrayPreferences};
use crate::domain::{Entry, MatchKind, normalize_domain};
use crate::{
    AppSnapshot, AppState, CommandError, RuntimeStatus, connected_profile, restart_and_verify,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Context {
    mode: &'static str,
    target_label: String,
    can_write: bool,
    reason: Option<String>,
    entries: Vec<Entry>,
    revision: String,
    target_key: String,
    match_kind: MatchKind,
    strip_www: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Receipt {
    added: usize,
    revision: String,
    target_label: String,
    reload_required: bool,
    message: String,
    can_restart: bool,
}

pub(crate) struct BusyGuard<'a>(&'a AtomicBool);

impl<'a> BusyGuard<'a> {
    pub(crate) fn new(flag: &'a AtomicBool) -> Result<Self, CommandError> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| CommandError::new("busy", "快速添加正在处理，请稍后重试。"))?;
        Ok(Self(flag))
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Context {
    fn from_snapshot(snapshot: &AppSnapshot, preferences: &TrayPreferences) -> Self {
        let (mode, target_label, reason, entries, revision, target_key) = match snapshot {
            AppSnapshot::Offline(snapshot) => (
                "offline",
                "离线个人名单".into(),
                None,
                &snapshot.entries,
                &snapshot.revision,
                "offline".into(),
            ),
            AppSnapshot::RoutingOnly(snapshot) => (
                "routingOnly",
                "v2rayN 路由组".into(),
                Some(snapshot.group_connection.gfw_error.clone()),
                &snapshot.entries,
                &snapshot.revision,
                String::new(),
            ),
            AppSnapshot::Connected(snapshot) => {
                let connection = &snapshot.connection;
                let label = match (&connection.target_rule_label, connection.target_rule_index) {
                    (Some(rule), Some(index)) => {
                        format!("{} · #{} {rule}", connection.profile_name, index + 1)
                    }
                    (Some(rule), None) => format!("{} · {rule}", connection.profile_name),
                    (None, _) => connection.profile_name.clone(),
                };
                let reason = if connection.needs_target_selection {
                    Some("请先在主窗口选择要管理的目标规则。".into())
                } else if !connection.can_write {
                    Some("目标规则或 v2rayN 数据库为只读。".into())
                } else {
                    None
                };
                let identity = serde_json::json!([
                    connection.folder.to_string_lossy(),
                    connection.profile_id,
                    connection.target_rule,
                    connection.target_rule_guard,
                ]);
                let key = format!("{:x}", Sha256::digest(identity.to_string()));
                (
                    "connected",
                    label,
                    reason,
                    &snapshot.entries,
                    &snapshot.revision,
                    key,
                )
            }
        };
        Self {
            mode,
            target_label,
            can_write: reason.is_none(),
            reason,
            entries: entries.clone(),
            revision: revision.clone(),
            target_key,
            match_kind: preferences.default_match_kind,
            strip_www: preferences.strip_www,
        }
    }
}

fn current_snapshot(state: &AppState) -> Result<AppSnapshot, CommandError> {
    match state.current_folder()? {
        Some(folder) => state.load_connected_snapshot(folder),
        None => Ok(AppSnapshot::Offline(state.offline.load_list()?)),
    }
}

fn covers(suffixes: &HashSet<&str>, mut host: &str, inclusive: bool) -> bool {
    if inclusive && suffixes.contains(host) {
        return true;
    }
    while let Some((_, parent)) = host.split_once('.') {
        if suffixes.contains(parent) {
            return true;
        }
        host = parent;
    }
    false
}

fn merge_entries(current: &[Entry], incoming: &[Entry]) -> Result<Vec<Entry>, CommandError> {
    if incoming.len() > 4096 {
        return Err(CommandError::new(
            "invalid_entries",
            "单次最多添加 4096 条域名。",
        ));
    }
    if incoming
        .iter()
        .any(|entry| normalize_domain(&entry.host).as_ref().ok() != Some(&entry.host))
    {
        return Err(CommandError::new(
            "invalid_entries",
            "请重新预览后提交有效域名。",
        ));
    }

    let suffixes: HashSet<_> = current
        .iter()
        .chain(incoming)
        .filter(|entry| entry.match_kind == MatchKind::Suffix)
        .map(|entry| entry.host.as_str())
        .collect();
    let mut exact_and_suffix: HashSet<_> = current.iter().collect();
    let mut merged = current.to_vec();
    for entry in incoming {
        if !covers(&suffixes, &entry.host, entry.match_kind == MatchKind::Exact)
            && exact_and_suffix.insert(entry)
        {
            merged.push(entry.clone());
        }
    }
    if merged.len() != current.len() {
        merged.sort_unstable_by(|a, b| {
            (&a.host, a.match_kind == MatchKind::Suffix)
                .cmp(&(&b.host, b.match_kind == MatchKind::Suffix))
        });
    }
    Ok(merged)
}

fn write_entries(
    state: &AppState,
    snapshot: &AppSnapshot,
    context: &Context,
    target_key: &str,
    entries: &[Entry],
) -> Result<(usize, Option<AppSnapshot>), CommandError> {
    if !context.can_write {
        return Err(CommandError::new(
            "quick_add_target",
            context.reason.as_deref().unwrap_or("当前目标不可写。"),
        ));
    }
    if context.target_key != target_key {
        return Err(CommandError::new(
            "conflict",
            "同步目标已切换，请核对新的目标后再添加。",
        ));
    }
    let merged = merge_entries(&context.entries, entries)?;
    let added = merged.len() - context.entries.len();
    if added == 0 {
        return Ok((0, None));
    }
    let result = match snapshot {
        AppSnapshot::Offline(_) => {
            AppSnapshot::Offline(state.offline.apply_list(&merged, &context.revision)?)
        }
        AppSnapshot::Connected(_) => {
            let profile = connected_profile(state)?;
            let mut saved = profile.apply(&merged, &context.revision)?;
            if saved.connection.auto_restart && saved.connection.active {
                match restart_and_verify(&profile, &saved) {
                    Ok(restarted) => saved = restarted,
                    Err(error) => saved.connection.runtime_notice = Some(error.message),
                }
            }
            AppSnapshot::Connected(Box::new(saved))
        }
        AppSnapshot::RoutingOnly(_) => {
            return Err(CommandError::new(
                "quick_add_target",
                "请先在主窗口选择可编辑的 GFW 路由方案。",
            ));
        }
    };
    Ok((added, Some(result)))
}

#[tauri::command]
pub(crate) async fn get_quick_add_context(app: AppHandle) -> Result<Context, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _lock = state.lock_connection()?;
        let preferences = connection::load_tray_preferences(&state.data_dir).unwrap_or_default();
        Ok(Context::from_snapshot(
            &current_snapshot(&state)?,
            &preferences,
        ))
    })
    .await
    .map_err(|_| CommandError::new("quick_add", "无法读取快速添加目标。"))?
}

#[tauri::command]
pub(crate) async fn quick_add_entries(
    app: AppHandle,
    target_key: String,
    entries: Vec<Entry>,
) -> Result<Receipt, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _writing = BusyGuard::new(&state.quick_add_busy)?;
        let _lock = state.lock_connection()?;
        let snapshot = current_snapshot(&state)?;
        let preferences = TrayPreferences::default();
        let context = Context::from_snapshot(&snapshot, &preferences);
        let (added, updated) = write_entries(&state, &snapshot, &context, &target_key, &entries)?;
        let Some(updated) = updated else {
            return Ok(Receipt {
                added,
                revision: context.revision,
                target_label: context.target_label,
                reload_required: false,
                message: "有效域名已在名单中或被现有规则覆盖。".into(),
                can_restart: false,
            });
        };
        let next = Context::from_snapshot(&updated, &preferences);
        let mut message = format!("已添加 {added} 条到「{}」。", next.target_label);
        let mut reload_required = false;
        if let AppSnapshot::Connected(saved) = &updated {
            let connection = &saved.connection;
            reload_required =
                connection.active && connection.runtime_status != RuntimeStatus::Current;
            if let Some(notice) = &connection.runtime_notice {
                message.push_str(notice);
            } else if reload_required {
                message.push_str("请在 v2rayN 按 F5 重载。");
            } else if !connection.active {
                message.push_str("请在 v2rayN 选中此方案后重载。");
            }
        }
        let _ = app.emit_to("main", "list-updated", &updated);
        Ok(Receipt {
            added,
            revision: next.revision,
            target_label: next.target_label,
            reload_required,
            message,
            can_restart: reload_required,
        })
    })
    .await
    .map_err(|_| CommandError::new("quick_add", "快速添加未完成，请重新读取名单。"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(host: &str, match_kind: MatchKind) -> Entry {
        Entry {
            host: host.into(),
            match_kind,
        }
    }

    #[test]
    fn merge_keeps_existing_rules_and_filters_semantic_duplicates() {
        use MatchKind::{Exact, Suffix};
        let current = vec![entry("example.org", Suffix), entry("docs.test", Exact)];
        let incoming = vec![
            entry("api.example.org", Exact),
            entry("example.org", Suffix),
            entry("docs.test", Exact),
            entry("docs.test", Suffix),
            entry("api.docs.test", Exact),
            entry("notexample.org", Exact),
        ];
        assert_eq!(
            merge_entries(&current, &incoming).unwrap(),
            vec![
                entry("docs.test", Exact),
                entry("docs.test", Suffix),
                entry("example.org", Suffix),
                entry("notexample.org", Exact)
            ]
        );
        assert!(merge_entries(&[], &[entry("https://example.org/", Exact)]).is_err());
    }

    #[test]
    fn quick_add_reads_latest_entries_preserves_v2rayn_target_and_keeps_backup() {
        let temp = tempfile::tempdir().unwrap();
        let state = AppState::new(temp.path().to_owned());
        let start = current_snapshot(&state).unwrap();
        let settings = TrayPreferences::default();
        let initial = Context::from_snapshot(&start, &settings);
        let existing = entry("a.example", MatchKind::Exact);
        state
            .offline
            .apply_list(std::slice::from_ref(&existing), &initial.revision)
            .unwrap();
        let current = current_snapshot(&state).unwrap();
        let context = Context::from_snapshot(&current, &settings);
        let added = entry("b.example", MatchKind::Suffix);
        let incoming = std::slice::from_ref(&added);
        assert!(write_entries(&state, &current, &context, "other folder", incoming).is_err());
        let (count, Some(AppSnapshot::Offline(saved))) =
            write_entries(&state, &current, &context, &initial.target_key, incoming).unwrap()
        else {
            panic!("offline append should save");
        };
        assert_eq!(count, 1);
        assert_eq!(saved.entries, [existing.clone(), added.clone()]);
        let newest = current_snapshot(&state).unwrap();
        let newest_context = Context::from_snapshot(&newest, &settings);
        assert!(
            write_entries(
                &state,
                &newest,
                &newest_context,
                &initial.target_key,
                incoming
            )
            .unwrap()
            .1
            .is_none()
        );
        assert_eq!(
            state
                .offline
                .restore_previous(&saved.revision)
                .unwrap()
                .entries,
            [existing]
        );
    }
}

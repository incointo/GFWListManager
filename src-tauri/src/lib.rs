mod connection;
pub mod domain;
pub mod exchange;
pub mod group_exchange;
mod quick_add;
pub mod ruleset;
pub mod store;
mod tray;
pub mod v2rayn_group;
mod v2rayn_hot;
mod v2rayn_process;
pub mod v2rayn_profile;
pub mod v2rayn_rules;
mod v2rayn_runtime;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;

use crate::domain::{BatchPreview, Entry, MatchKind, PreviewOptions};
use crate::exchange::{
    ExportFormat, ImportFormat, ImportInspection, MAX_IMPORT_BYTES, UnifiedImportKind,
    inspect_unified_import_bytes,
};
use crate::group_exchange::{
    GroupExportFormat, GroupImportInspection, inspect_routing_group_bytes,
};
use crate::store::{BindingPaths, RulesStore, Snapshot, StoreError};
use crate::v2rayn_group::{GroupError, GroupList, GroupMutation, GroupWriteOptions, RoutingGroups};
use crate::v2rayn_profile::{ProfileError, ProfileSnapshot, RuntimeStatus, V2raynProfile};
use crate::v2rayn_rules::{OtherRuleImport, TargetRuleRef};

#[derive(Debug, Serialize)]
struct CommandError {
    code: &'static str,
    message: String,
}

impl CommandError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<StoreError> for CommandError {
    fn from(error: StoreError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

impl From<ProfileError> for CommandError {
    fn from(error: ProfileError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

impl From<GroupError> for CommandError {
    fn from(error: GroupError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum ImportTargetKind {
    Personal,
    Group,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UnifiedImportFile {
    file_name: String,
    cache_token: Option<Uuid>,
    kind: UnifiedImportKind,
    default_target: ImportTargetKind,
    personal: Option<ImportInspection>,
    group: Option<GroupImportInspection>,
    catalog: Option<GroupList>,
    group_error: Option<String>,
}

#[derive(Clone)]
struct CachedImportSession {
    token: Uuid,
    file_name: String,
    bytes: Arc<[u8]>,
    connected_folder: Option<PathBuf>,
    groups_revision: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportReceipt {
    file_name: String,
    count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GroupConnection {
    folder: PathBuf,
    database_path: PathBuf,
    gfw_error: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RoutingOnlySnapshot {
    entries: Vec<Entry>,
    revision: String,
    can_restore: bool,
    group_connection: GroupConnection,
}

#[derive(Serialize)]
#[serde(untagged)]
enum AppSnapshot {
    Offline(Snapshot),
    Connected(Box<ProfileSnapshot>),
    RoutingOnly(RoutingOnlySnapshot),
}

impl AppSnapshot {
    fn connected_folder(&self) -> Option<&Path> {
        match self {
            Self::Connected(snapshot) => Some(&snapshot.connection.folder),
            Self::RoutingOnly(snapshot) => Some(&snapshot.group_connection.folder),
            Self::Offline(_) => None,
        }
    }
}

struct AppState {
    data_dir: PathBuf,
    offline: RulesStore,
    connection_lock: Mutex<()>,
    import_session: Mutex<Option<CachedImportSession>>,
    quick_add_busy: AtomicBool,
}

impl AppState {
    fn new(data_dir: PathBuf) -> Self {
        Self {
            offline: RulesStore::new(data_dir.clone()),
            data_dir,
            connection_lock: Mutex::new(()),
            import_session: Mutex::new(None),
            quick_add_busy: AtomicBool::new(false),
        }
    }

    fn lock_connection(&self) -> Result<MutexGuard<'_, ()>, CommandError> {
        self.connection_lock
            .lock()
            .map_err(|_| CommandError::new("busy", "v2rayN 连接繁忙，请重试。"))
    }

    fn lock_import_session(
        &self,
    ) -> Result<MutexGuard<'_, Option<CachedImportSession>>, CommandError> {
        self.import_session
            .lock()
            .map_err(|_| CommandError::new("import", "导入预览暂不可用，请重新打开文件。"))
    }

    fn load_import_session(&self, token: Uuid) -> Result<CachedImportSession, CommandError> {
        self.lock_import_session()?
            .as_ref()
            .filter(|session| session.token == token)
            .cloned()
            .ok_or_else(|| {
                CommandError::new("import_expired", "此导入预览已关闭，请重新打开文件。")
            })
    }

    fn clear_cached_import(&self, token: Uuid) -> Result<(), CommandError> {
        let mut session = self.lock_import_session()?;
        if session
            .as_ref()
            .is_some_and(|session| session.token == token)
        {
            *session = None;
        }
        Ok(())
    }

    fn require_import_folder(
        &self,
        expected_folder: Option<&Path>,
        file_name: &str,
    ) -> Result<(), CommandError> {
        if self.current_folder()?.as_deref() != expected_folder {
            return Err(CommandError::new(
                "conflict",
                format!("打开「{file_name}」后，v2rayN 连接目录已更改，请重新选择文件。"),
            ));
        }
        Ok(())
    }

    fn inspect_selected_import(
        &self,
        file_name: String,
        bytes: Vec<u8>,
        connected_folder: Option<PathBuf>,
    ) -> Result<UnifiedImportFile, CommandError> {
        let inspected = inspect_unified_import_bytes(
            &bytes,
            PreviewOptions {
                match_kind: MatchKind::Exact,
                strip_www: true,
            },
        )
        .map_err(|error| CommandError::new("import", error.to_string()))?;
        let _connection = self.lock_connection()?;
        self.require_import_folder(connected_folder.as_deref(), &file_name)?;

        let mut group_error = inspected.group_error;
        let catalog = match (&connected_folder, &inspected.group) {
            (Some(folder), Some(_)) => {
                match RoutingGroups::new(folder.clone(), self.data_dir.clone()).list() {
                    Ok(catalog) => Some(catalog),
                    Err(error) => {
                        group_error = Some(error.to_string());
                        None
                    }
                }
            }
            _ => None,
        };
        let groups_revision = catalog
            .as_ref()
            .filter(|catalog| catalog.can_write)
            .map(|catalog| catalog.groups_revision.clone());
        let can_import_personal = inspected.kind == UnifiedImportKind::DualV2rayn
            && connected_folder.as_ref().is_none_or(|folder| {
                V2raynProfile::new(folder.clone(), self.data_dir.clone())
                    .load()
                    .is_ok_and(|profile| {
                        profile.connection.can_write && !profile.connection.needs_target_selection
                    })
            });
        let default_target = default_import_target(
            inspected.kind,
            inspected.prefer_personal,
            can_import_personal,
            groups_revision.is_some(),
        );
        let can_repreview_text = inspected.personal.as_ref().is_some_and(|personal| {
            personal.format == ImportFormat::PlainText && personal.has_unprefixed_lines
        });
        let session =
            (can_repreview_text || groups_revision.is_some()).then(|| CachedImportSession {
                token: Uuid::new_v4(),
                file_name: file_name.clone(),
                bytes: bytes.into(),
                connected_folder,
                groups_revision,
            });
        let cache_token = session.as_ref().map(|session| session.token);
        *self.lock_import_session()? = session;
        Ok(UnifiedImportFile {
            file_name,
            cache_token,
            kind: inspected.kind,
            default_target,
            personal: inspected.personal,
            group: inspected.group,
            catalog,
            group_error,
        })
    }

    fn repreview_cached_text(
        &self,
        token: Uuid,
        options: PreviewOptions,
    ) -> Result<ImportInspection, CommandError> {
        let session = {
            let _connection = self.lock_connection()?;
            let session = self.load_import_session(token)?;
            self.require_import_folder(session.connected_folder.as_deref(), &session.file_name)?;
            session
        };
        if session.groups_revision.is_some() {
            return Err(CommandError::new("import", "该导入会话不支持文本预览。"));
        }
        exchange::inspect_import_bytes(&session.bytes, options)
            .map_err(|error| CommandError::new("import", error.to_string()))
    }

    fn commit_group_import(
        &self,
        token: Uuid,
        options: &GroupWriteOptions,
        expected_revision: &str,
    ) -> Result<GroupMutation, CommandError> {
        let _connection = self.lock_connection()?;
        let session = self.load_import_session(token)?;
        self.require_import_folder(session.connected_folder.as_deref(), &session.file_name)?;
        if session.groups_revision.as_deref() != Some(expected_revision) {
            return Err(CommandError::new(
                "conflict",
                "路由组列表或导入预览已更改，请重新打开文件。",
            ));
        }
        let inspection = inspect_routing_group_bytes(&session.bytes)
            .map_err(|error| CommandError::new("import", error.to_string()))?;
        let result =
            self.current_routing_groups()?
                .import(&inspection, options, expected_revision)?;
        // Preserve the successful commit response even if cache cleanup fails.
        let _ = self.clear_cached_import(token);
        Ok(result)
    }

    fn current_folder(&self) -> Result<Option<PathBuf>, CommandError> {
        connection::load_folder(&self.data_dir).map_err(|_| {
            CommandError::new(
                "needs_v2rayn",
                "无法读取保存的 v2rayN 目录。请选择目录重新连接。",
            )
        })
    }

    fn current_profile(&self) -> Result<Option<V2raynProfile>, CommandError> {
        Ok(self
            .current_folder()?
            .map(|folder| V2raynProfile::new(folder, self.data_dir.clone())))
    }

    fn current_routing_groups(&self) -> Result<RoutingGroups, CommandError> {
        let folder = self
            .current_folder()?
            .ok_or_else(|| CommandError::new("needs_v2rayn", "请先连接 v2rayN 文件夹。"))?;
        Ok(RoutingGroups::new(folder, self.data_dir.clone()))
    }

    fn load_connected_snapshot(&self, folder: PathBuf) -> Result<AppSnapshot, CommandError> {
        let profile = V2raynProfile::new(folder.clone(), self.data_dir.clone());
        match profile.load() {
            Ok(snapshot) => Ok(AppSnapshot::Connected(Box::new(snapshot))),
            Err(
                error @ (ProfileError::NoGfwProfile
                | ProfileError::AmbiguousProfile
                | ProfileError::InvalidRules(_)
                | ProfileError::HotBindingChanged
                | ProfileError::LegacyHotMigration { .. }
                | ProfileError::UnsupportedDatabase),
            ) => {
                let catalog = RoutingGroups::new(folder, self.data_dir.clone()).list();
                let Ok(catalog) = catalog else {
                    return Err(error.into());
                };
                Ok(AppSnapshot::RoutingOnly(RoutingOnlySnapshot {
                    entries: Vec::new(),
                    revision: catalog.groups_revision,
                    can_restore: false,
                    group_connection: GroupConnection {
                        folder: catalog.folder,
                        database_path: catalog.database_path,
                        gfw_error: error.to_string(),
                    },
                }))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn save_folder(&self, folder: Option<&Path>) -> Result<(), CommandError> {
        connection::save_folder(&self.data_dir, folder)
            .map_err(|_| CommandError::new("connection", "无法保存 v2rayN 连接设置。"))
    }
}

#[tauri::command]
fn load_list(state: State<'_, AppState>) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    match state.current_folder()? {
        Some(folder) => state.load_connected_snapshot(folder),
        None => Ok(AppSnapshot::Offline(state.offline.load_list()?)),
    }
}

#[tauri::command]
async fn choose_v2rayn_folder(app: AppHandle) -> Result<Option<AppSnapshot>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut dialog = app.dialog().file().set_title("选择 v2rayN 解压目录");
        if let Ok(desktop) = app.path().desktop_dir() {
            dialog = dialog.set_directory(desktop);
        }
        let Some(selected) = dialog.blocking_pick_folder() else {
            return Ok(None);
        };
        let folder = selected
            .into_path()
            .map_err(|_| CommandError::new("needs_v2rayn", "请选择本机的 v2rayN 解压目录。"))?;
        let state = app.state::<AppState>();
        let _lock = state.lock_connection()?;
        let snapshot = state.load_connected_snapshot(folder)?;
        state.save_folder(snapshot.connected_folder())?;
        Ok(Some(snapshot))
    })
    .await
    .map_err(|_| CommandError::new("connection", "目录选择窗口未能完成。"))?
}

#[tauri::command]
fn disconnect_v2rayn(state: State<'_, AppState>) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    let offline = state.offline.load_list()?;
    state.save_folder(None)?;
    Ok(AppSnapshot::Offline(offline))
}

#[tauri::command]
fn preview_inputs(text: String, match_kind: MatchKind, strip_www: Option<bool>) -> BatchPreview {
    domain::preview_inputs(
        &text,
        PreviewOptions {
            match_kind,
            strip_www: strip_www.unwrap_or(true),
        },
    )
}

fn default_import_target(
    kind: UnifiedImportKind,
    prefer_personal: bool,
    can_import_personal: bool,
    can_import_group: bool,
) -> ImportTargetKind {
    match kind {
        UnifiedImportKind::PersonalOnly => ImportTargetKind::Personal,
        UnifiedImportKind::GroupOnly => ImportTargetKind::Group,
        UnifiedImportKind::DualV2rayn => match (can_import_personal, can_import_group) {
            (true, false) => ImportTargetKind::Personal,
            (false, true) => ImportTargetKind::Group,
            _ if prefer_personal => ImportTargetKind::Personal,
            _ => ImportTargetKind::Group,
        },
    }
}

#[tauri::command]
async fn select_unified_import(app: AppHandle) -> Result<Option<UnifiedImportFile>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let connected_folder = {
            let _connection = state.lock_connection()?;
            let folder = state.current_folder()?;
            *state.lock_import_session()? = None;
            folder
        };
        let Some(selected) = app
            .dialog()
            .file()
            .set_title("选择要导入的规则文件")
            .add_filter("支持的文件", &["json", "txt"])
            .add_filter("JSON 文件", &["json"])
            .add_filter("文本清单", &["txt"])
            .blocking_pick_file()
        else {
            return Ok(None);
        };
        let path = selected
            .into_path()
            .map_err(|_| CommandError::new("import", "请选择本地规则文件。"))?;
        let bytes = read_import_bytes(&path)?;
        state
            .inspect_selected_import(selected_file_name(&path), bytes, connected_folder)
            .map(Some)
    })
    .await
    .map_err(|_| CommandError::new("import", "导入窗口未能完成。"))?
}

#[tauri::command]
async fn repreview_import_text(
    cache_token: Uuid,
    match_kind: MatchKind,
    strip_www: bool,
    app: AppHandle,
) -> Result<ImportInspection, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<AppState>().repreview_cached_text(
            cache_token,
            PreviewOptions {
                match_kind,
                strip_www,
            },
        )
    })
    .await
    .map_err(|_| CommandError::new("import", "未能重新预览文本文件。"))?
}

#[tauri::command]
fn clear_import_session(cache_token: Uuid, state: State<'_, AppState>) -> Result<(), CommandError> {
    state.clear_cached_import(cache_token)
}

fn read_import_bytes(path: &Path) -> Result<Vec<u8>, CommandError> {
    let file = File::open(path).map_err(|_| CommandError::new("import", "无法打开所选文件。"))?;
    let metadata = file
        .metadata()
        .map_err(|_| CommandError::new("import", "无法读取所选文件。"))?;
    if !metadata.is_file() {
        return Err(CommandError::new("import", "请选择常规规则文件。"));
    }
    let limit = MAX_IMPORT_BYTES as u64;
    let too_large = || CommandError::new("import", "规则文件超过 4 MB。");
    if metadata.len() > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CommandError::new("import", "无法读取所选文件。"))?;
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

#[tauri::command]
async fn export_entries(
    entries: Vec<Entry>,
    format: ExportFormat,
    app: AppHandle,
) -> Result<Option<ExportReceipt>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = exchange::render_export(&entries, format)
            .map_err(|error| CommandError::new("export", error.to_string()))?;
        let Some(selected) = app
            .dialog()
            .file()
            .set_title("选择规则导出位置")
            .set_file_name(format.file_name())
            .add_filter(
                if format.extension() == "txt" {
                    "文本清单"
                } else {
                    "JSON 文件"
                },
                &[format.extension()],
            )
            .blocking_save_file()
        else {
            return Ok(None);
        };
        let path = selected
            .into_path()
            .map_err(|_| CommandError::new("export", "请选择本地保存位置。"))?;
        exchange::write_export_file(&path, &bytes)
            .map_err(|error| CommandError::new("export", error.to_string()))?;
        Ok(Some(ExportReceipt {
            file_name: selected_file_name(&path),
            count: entries
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
        }))
    })
    .await
    .map_err(|_| CommandError::new("export", "导出窗口未能完成。"))?
}

fn selected_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "规则文件".into())
}

#[tauri::command]
async fn list_routing_groups(app: AppHandle) -> Result<GroupList, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _lock = state.lock_connection()?;
        Ok(state.current_routing_groups()?.list()?)
    })
    .await
    .map_err(|_| CommandError::new("group_read", "未能读取路由组列表。"))?
}

#[tauri::command]
async fn export_routing_group(
    group_id: String,
    format: GroupExportFormat,
    expected_revision: String,
    app: AppHandle,
) -> Result<Option<ExportReceipt>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let prepared = {
            let _lock = state.lock_connection()?;
            state
                .current_routing_groups()?
                .export(&group_id, format, &expected_revision)?
        };
        let Some(selected) = app
            .dialog()
            .file()
            .set_title("选择路由组导出位置")
            .set_file_name(prepared.file_name)
            .add_filter("JSON 文件", &["json"])
            .blocking_save_file()
        else {
            return Ok(None);
        };
        let path = selected
            .into_path()
            .map_err(|_| CommandError::new("export", "请选择本地保存位置。"))?;
        exchange::write_export_file(&path, &prepared.bytes)
            .map_err(|error| CommandError::new("export", error.to_string()))?;
        Ok(Some(ExportReceipt {
            file_name: selected_file_name(&path),
            count: prepared.rule_count,
        }))
    })
    .await
    .map_err(|_| CommandError::new("export", "路由组导出窗口未能完成。"))?
}

#[tauri::command]
async fn import_routing_group(
    cache_token: Uuid,
    options: GroupWriteOptions,
    expected_revision: String,
    app: AppHandle,
) -> Result<GroupMutation, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<AppState>()
            .commit_group_import(cache_token, &options, &expected_revision)
    })
    .await
    .map_err(|_| CommandError::new("import", "路由组导入任务未能完成。"))?
}

#[tauri::command]
async fn undo_routing_group_import(
    expected_revision: String,
    app: AppHandle,
) -> Result<GroupMutation, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _lock = state.lock_connection()?;
        Ok(state.current_routing_groups()?.undo(&expected_revision)?)
    })
    .await
    .map_err(|_| CommandError::new("group_undo", "撤销路由组导入的任务未能完成。"))?
}

#[tauri::command]
async fn apply_list(
    entries: Vec<Entry>,
    expected_revision: String,
    app: AppHandle,
) -> Result<AppSnapshot, CommandError> {
    sync_list(app, expected_revision, SyncAction::Apply(entries)).await
}

#[tauri::command]
async fn restore_previous(
    expected_revision: String,
    app: AppHandle,
) -> Result<AppSnapshot, CommandError> {
    sync_list(app, expected_revision, SyncAction::Restore).await
}

enum SyncAction {
    Apply(Vec<Entry>),
    Restore,
}

async fn sync_list(
    app: AppHandle,
    expected_revision: String,
    action: SyncAction,
) -> Result<AppSnapshot, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _lock = state.lock_connection()?;
        if let Some(profile) = state.current_profile()? {
            let mut snapshot = match action {
                SyncAction::Apply(entries) => profile.apply(&entries, &expected_revision)?,
                SyncAction::Restore => profile.restore(&expected_revision)?,
            };
            if snapshot.connection.auto_restart
                && snapshot.connection.active
                && snapshot.connection.runtime_status != RuntimeStatus::Current
                && snapshot.revision != expected_revision
            {
                match restart_and_verify(&profile, &snapshot) {
                    Ok(verified) => snapshot = verified,
                    Err(error) => snapshot.connection.runtime_notice = Some(error.message),
                }
            }
            return Ok(AppSnapshot::Connected(Box::new(snapshot)));
        }
        let snapshot = match action {
            SyncAction::Apply(entries) => state.offline.apply_list(&entries, &expected_revision)?,
            SyncAction::Restore => state.offline.restore_previous(&expected_revision)?,
        };
        Ok(AppSnapshot::Offline(snapshot))
    })
    .await
    .map_err(|_| CommandError::new("sync", "名单同步任务未能完成，请重新读取名单。"))?
}

#[tauri::command]
fn check_runtime_status(state: State<'_, AppState>) -> Result<AppSnapshot, CommandError> {
    load_list(state)
}

#[tauri::command]
fn set_auto_restart(
    expected_revision: String,
    enabled: bool,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    let profile = connected_profile(&state)?;
    Ok(AppSnapshot::Connected(Box::new(
        profile.set_auto_restart(enabled, &expected_revision)?,
    )))
}

#[tauri::command]
async fn restart_v2rayn(
    expected_revision: String,
    app: AppHandle,
    window: WebviewWindow,
) -> Result<AppSnapshot, CommandError> {
    let quick = window.label() == "quick-add";
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _writing = if quick {
            Some(quick_add::BusyGuard::new(&state.quick_add_busy)?)
        } else {
            None
        };
        let _lock = state.lock_connection()?;
        let profile = connected_profile(&state)?;
        let snapshot = profile.load()?;
        if snapshot.revision != expected_revision {
            return Err(ProfileError::Conflict.into());
        }
        let verified = restart_and_verify(&profile, &snapshot)?;
        let result = AppSnapshot::Connected(Box::new(verified));
        if quick {
            let _ = app.emit_to("main", "list-updated", &result);
        }
        Ok(result)
    })
    .await
    .map_err(|_| CommandError::new("restart", "重启任务未能完成，可回到 v2rayN 按 F5。"))?
}

fn connected_profile(state: &AppState) -> Result<V2raynProfile, CommandError> {
    state
        .current_profile()?
        .ok_or_else(|| CommandError::new("needs_v2rayn", "请先连接 v2rayN 文件夹。"))
}

fn restart_and_verify(
    profile: &V2raynProfile,
    initial: &ProfileSnapshot,
) -> Result<ProfileSnapshot, CommandError> {
    use std::time::{Duration, Instant};

    if !initial.connection.active {
        return Err(CommandError::new(
            "inactive_profile",
            "请先在 v2rayN 选中该 GFW 方案。",
        ));
    }
    let runtime_path = initial
        .connection
        .folder
        .join("binConfigs")
        .join("config.json");
    let modified = || {
        std::fs::metadata(&runtime_path)
            .and_then(|file| file.modified())
            .ok()
    };
    let before = modified();
    v2rayn_process::restart(&initial.connection.folder)
        .map_err(|error| CommandError::new(error.code(), error.to_string()))?;

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut snapshot = profile.load()?;
        if snapshot.revision != initial.revision {
            return Err(ProfileError::Conflict.into());
        }
        let refreshed = modified().is_some_and(|stamp| Some(stamp) != before);
        if refreshed && snapshot.connection.runtime_status == RuntimeStatus::Current {
            return Ok(snapshot);
        }
        if Instant::now() >= deadline {
            if !refreshed {
                snapshot.connection.runtime_status = RuntimeStatus::Unverified;
            }
            snapshot.connection.runtime_notice =
                Some("已发起启动。暂未验证到生成配置更新并匹配，请检查 v2rayN 后刷新状态。".into());
            return Ok(snapshot);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[tauri::command]
fn select_target_rule(
    target_rule: TargetRuleRef,
    expected_revision: String,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    let profile = state
        .current_profile()?
        .ok_or_else(|| CommandError::new("needs_v2rayn", "请先连接 v2rayN 文件夹。"))?;
    Ok(AppSnapshot::Connected(Box::new(
        profile.select_target(&target_rule, &expected_revision)?,
    )))
}

#[tauri::command]
fn list_profile_import_rules(
    expected_revision: String,
    state: State<'_, AppState>,
) -> Result<Vec<OtherRuleImport>, CommandError> {
    let _lock = state.lock_connection()?;
    let profile = state
        .current_profile()?
        .ok_or_else(|| CommandError::new("needs_v2rayn", "请先连接 v2rayN 文件夹。"))?;
    Ok(profile.list_other_imports(&expected_revision)?)
}

#[tauri::command]
fn initialize_binding(state: State<'_, AppState>) -> Result<BindingPaths, CommandError> {
    Ok(state.offline.initialize_binding()?)
}

#[tauri::command]
fn reveal_binding(state: State<'_, AppState>) -> Result<(), CommandError> {
    let paths = state.offline.initialize_binding()?;
    let windows = std::env::var_os("SystemRoot")
        .ok_or_else(|| CommandError::new("open_folder", "无法定位 Windows 目录。"))?;
    std::process::Command::new(Path::new(&windows).join("explorer.exe"))
        .arg(paths.data_dir)
        .spawn()
        .map_err(|_| CommandError::new("open_folder", "无法在文件资源管理器中打开规则目录。"))?;
    Ok(())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            let _ = tray::show_main(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tray::shortcut_plugin())
        .setup(|app| {
            let directory = app.path().app_local_data_dir()?;
            app.manage(AppState::new(directory.clone()));
            if let Err(error) = tray::setup(app.handle(), &directory) {
                eprintln!("无法初始化系统托盘：{error}");
            }
            Ok(())
        })
        .on_window_event(tray::watch_window)
        .invoke_handler(tauri::generate_handler![
            load_list,
            choose_v2rayn_folder,
            disconnect_v2rayn,
            preview_inputs,
            select_unified_import,
            repreview_import_text,
            clear_import_session,
            export_entries,
            list_routing_groups,
            export_routing_group,
            import_routing_group,
            undo_routing_group_import,
            select_target_rule,
            list_profile_import_rules,
            apply_list,
            restore_previous,
            check_runtime_status,
            set_auto_restart,
            restart_v2rayn,
            initialize_binding,
            reveal_binding,
            quick_add::get_quick_add_context,
            quick_add::quick_add_entries,
            tray::get_tray_shortcut_settings,
            tray::update_tray_shortcut_settings,
            tray::open_quick_add,
            tray::show_main_window,
            tray::hide_quick_add,
            tray::resize_quick_add,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run GFW List Manager");
}

#[cfg(test)]
mod unified_import_tests {
    use super::*;
    use crate::v2rayn_group::GroupImportMode;

    const NATIVE: &[u8] = br#"[{"OutboundTag":"proxy","Domain":["domain:example.org"]}]"#;
    const PACKAGE: &[u8] = br#"{"format":"gfw-list-manager-routing-group","schemaVersion":1,
        "group":{"remarks":"Shared GFW","rules":[{"OutboundTag":"proxy","Domain":["geosite:gfw"]}]}}"#;

    fn make_routing_folder(root: &Path) -> PathBuf {
        let folder = root.join("installation");
        let gui = folder.join("guiConfigs");
        std::fs::create_dir_all(&gui).unwrap();
        let conn = rusqlite::Connection::open(gui.join("guiNDB.db")).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE RoutingItem (
                Id TEXT PRIMARY KEY, Remarks TEXT, RuleSet TEXT, RuleNum INTEGER,
                Enabled INTEGER, Locked INTEGER, Sort INTEGER, IsActive INTEGER
            );
            INSERT INTO RoutingItem VALUES ('local','Local','[]',0,1,0,0,1);
        ",
        )
        .unwrap();
        folder
    }

    fn create_group() -> GroupWriteOptions {
        GroupWriteOptions {
            mode: GroupImportMode::Create,
            remarks: None,
            target_id: None,
            domain_strategy: None,
            make_active: false,
        }
    }

    #[test]
    fn dual_target_prefers_the_only_available_target_then_rule_shape() {
        use ImportTargetKind::{Group, Personal};
        use UnifiedImportKind::{DualV2rayn, GroupOnly, PersonalOnly};
        for (available_personal, available_group, simple, expected) in [
            (true, true, true, Personal),
            (true, true, false, Group),
            (true, false, false, Personal),
            (false, true, true, Group),
        ] {
            assert_eq!(
                default_import_target(DualV2rayn, simple, available_personal, available_group),
                expected
            );
        }
        assert_eq!(
            default_import_target(PersonalOnly, false, false, true),
            Personal
        );
        assert_eq!(default_import_target(GroupOnly, true, true, false), Group);
    }

    #[test]
    fn one_session_replaces_text_tokens_and_keeps_group_package_preview_offline() {
        let data = tempfile::tempdir().unwrap();
        let app = AppState::new(data.path().to_owned());
        let first = app
            .inspect_selected_import("previous.txt".into(), b"www.example.org".to_vec(), None)
            .unwrap();
        let token = first.cache_token.unwrap();
        let latest = app
            .inspect_selected_import("latest.txt".into(), b"www.example.net".to_vec(), None)
            .unwrap();
        let current = latest.cache_token.unwrap();
        assert!(app.load_import_session(token).is_err());
        app.clear_cached_import(token).unwrap();
        assert_eq!(
            app.load_import_session(current).unwrap().file_name,
            "latest.txt"
        );
        let normalized = app
            .repreview_cached_text(
                current,
                PreviewOptions {
                    match_kind: MatchKind::Suffix,
                    strip_www: true,
                },
            )
            .unwrap();
        assert_eq!(normalized.entries[0].host, "example.net");
        assert_eq!(normalized.entries[0].match_kind, MatchKind::Suffix);
        assert!(
            app.commit_group_import(current, &create_group(), "wrong-kind")
                .is_err()
        );
        let result = app
            .inspect_selected_import("group.json".into(), PACKAGE.to_vec(), None)
            .unwrap();
        assert!(result.cache_token.is_none());
        assert!(result.group.is_some());
        assert!(result.catalog.is_none());
        assert!(app.load_import_session(current).is_err());
    }

    #[test]
    fn folder_changes_reject_selection_and_existing_group_commit() {
        let data = tempfile::tempdir().unwrap();
        let app = AppState::new(data.path().join("app-data"));
        let original = make_routing_folder(data.path());
        app.save_folder(Some(&original)).unwrap();
        assert_eq!(
            app.inspect_selected_import("native.json".into(), NATIVE.to_vec(), None)
                .unwrap_err()
                .code,
            "conflict"
        );
        let preview = app
            .inspect_selected_import(
                "group.json".into(),
                PACKAGE.to_vec(),
                Some(original.clone()),
            )
            .unwrap();
        let rev = preview.catalog.as_ref().unwrap().groups_revision.clone();
        let token = preview.cache_token.unwrap();
        let new_root = data.path().join("other");
        let new_folder = make_routing_folder(&new_root);
        app.save_folder(Some(&new_folder)).unwrap();
        assert_eq!(
            app.commit_group_import(token, &create_group(), &rev)
                .unwrap_err()
                .code,
            "conflict"
        );
        assert_eq!(
            RoutingGroups::new(original, app.data_dir.clone())
                .list()
                .unwrap()
                .groups
                .len(),
            1
        );
        assert_eq!(
            RoutingGroups::new(new_folder, app.data_dir.clone())
                .list()
                .unwrap()
                .groups
                .len(),
            1
        );
    }

    #[test]
    fn importing_a_gfw_group_enables_personal_management_and_consumes_token() {
        let data = tempfile::tempdir().unwrap();
        let app = AppState::new(data.path().join("app-data"));
        let folder = make_routing_folder(data.path());
        app.save_folder(Some(&folder)).unwrap();
        assert!(matches!(
            app.load_connected_snapshot(folder.clone()).unwrap(),
            AppSnapshot::RoutingOnly(_)
        ));
        let native = app
            .inspect_selected_import("native.json".into(), NATIVE.to_vec(), Some(folder.clone()))
            .unwrap();
        assert_eq!(native.default_target, ImportTargetKind::Group);
        assert!(native.personal.is_some() && native.group.is_some());

        let selected = app
            .inspect_selected_import("group.json".into(), PACKAGE.to_vec(), Some(folder.clone()))
            .unwrap();
        let rev = selected.catalog.as_ref().unwrap().groups_revision.clone();
        let token = selected.cache_token.unwrap();
        assert!(
            app.repreview_cached_text(
                token,
                PreviewOptions {
                    match_kind: MatchKind::Suffix,
                    strip_www: true,
                }
            )
            .is_err()
        );
        assert_eq!(
            app.commit_group_import(token, &create_group(), "stale")
                .unwrap_err()
                .code,
            "conflict"
        );
        let result = app
            .commit_group_import(token, &create_group(), &rev)
            .unwrap();
        assert!(result.changed);
        assert!(matches!(
            app.load_connected_snapshot(folder).unwrap(),
            AppSnapshot::Connected(_)
        ));
        assert!(app.load_import_session(token).is_err());
    }

    #[test]
    fn selecting_the_gfw_target_restores_the_personal_default_for_a_simple_array() {
        let data = tempfile::tempdir().unwrap();
        let app = AppState::new(data.path().join("app-data"));
        let folder = make_routing_folder(data.path());
        app.save_folder(Some(&folder)).unwrap();
        let connection = rusqlite::Connection::open(folder.join("guiConfigs/guiNDB.db")).unwrap();
        let rules = r#"[{"Id":"first","OutboundTag":"proxy","Domain":["domain:one.example"]},
            {"Id":"second","OutboundTag":"proxy","Domain":["domain:two.example"]},
            {"Id":"gfw","OutboundTag":"proxy","Domain":["geosite:gfw"]}]"#;
        connection
            .execute("UPDATE RoutingItem SET RuleSet = ?1, RuleNum = 3", [rules])
            .unwrap();
        let profile = V2raynProfile::new(folder.clone(), app.data_dir.clone());
        let original = profile.load().unwrap();
        assert!(original.connection.needs_target_selection);

        let preview = app
            .inspect_selected_import("native.json".into(), NATIVE.to_vec(), Some(folder.clone()))
            .unwrap();
        assert_eq!(preview.default_target, ImportTargetKind::Group);
        profile
            .select_target(&TargetRuleRef::ById("first".into()), &original.revision)
            .unwrap();
        let preview = app
            .inspect_selected_import("native.json".into(), NATIVE.to_vec(), Some(folder.clone()))
            .unwrap();
        assert_eq!(preview.default_target, ImportTargetKind::Personal);
        let preview = app
            .inspect_selected_import("multi.json".into(), rules.as_bytes().to_vec(), Some(folder))
            .unwrap();
        assert_eq!(preview.default_target, ImportTargetKind::Group);
    }

    #[test]
    fn catalog_failure_preserves_the_personal_preview_and_explains_the_group_error() {
        let data = tempfile::tempdir().unwrap();
        let app = AppState::new(data.path().to_owned());
        let missing = data.path().join("missing-installation");
        app.save_folder(Some(&missing)).unwrap();
        let selected = app
            .inspect_selected_import("native.json".into(), NATIVE.to_vec(), Some(missing))
            .unwrap();
        assert_eq!(selected.kind, UnifiedImportKind::DualV2rayn);
        assert!(!selected.personal.unwrap().rules[0].entries.is_empty());
        assert!(selected.group.is_some());
        assert!(selected.catalog.is_none());
        assert!(selected.group_error.is_some());
        assert!(selected.cache_token.is_none());
    }

    #[test]
    fn native_form_reader_rejects_a_file_larger_than_four_megabytes() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("large.txt");
        File::create(&path)
            .unwrap()
            .set_len(4 * 1024 * 1024 + 1)
            .unwrap();
        let error = read_import_bytes(&path).unwrap_err();
        assert_eq!(error.code, "import");
        assert!(error.message.contains("4 MB"));
    }
}

use crate::connection::{
    self, HotTransition, SavedHotReload, SavedProfile, SavedTarget, get_profile_state,
    save_profile_state,
};
use crate::domain::Entry;
use crate::store::{Snapshot, StoreError};
use crate::v2rayn_hot::{HotError, HotPaths};
use crate::v2rayn_rules::{
    GfwPosition, OtherRuleImport, RuleCandidate, RulesError, TargetRuleInspection, TargetRuleRef,
    disable_hot_rule, enable_hot_rule, has_gfw_tag, inline_hot_rule, inspect_rules,
    list_other_importable_rules, merge_target_rule, read_target_rule, target_index_guard,
    validate_hot_rule, validate_target_selection,
};
pub use crate::v2rayn_runtime::RuntimeStatus;
use crate::v2rayn_runtime::{self, RuntimeTarget};
use rusqlite::{Connection, ErrorCode, MAIN_DB, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const BACKUP_DIR: &str = "v2rayn-profile-backups";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSnapshot {
    pub entries: Vec<Entry>,
    pub revision: String,
    pub can_restore: bool,
    pub connection: ProfileConnection,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileConnection {
    pub folder: PathBuf,
    pub profile_name: String,
    pub profile_id: String,
    pub database_path: PathBuf,
    pub active: bool,
    pub can_write: bool,
    pub runtime_status: RuntimeStatus,
    pub sync_mode: SyncMode,
    pub can_enable_hot_reload: bool,
    pub auto_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_notice: Option<String>,
    pub target_rule: Option<TargetRuleRef>,
    pub target_rule_guard: Option<String>,
    pub target_rule_label: Option<String>,
    pub target_rule_index: Option<usize>,
    pub target_rule_position: Option<GfwPosition>,
    pub needs_target_selection: bool,
    pub candidates: Vec<RuleCandidate>,
    pub preserved_pattern_count: usize,
    pub other_importable_count: usize,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncMode {
    Inline,
    HotReload,
}

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("未找到 v2rayN 的路由数据库，请选择含有 guiConfigs 的 v2rayN 文件夹。")]
    NeedsV2rayn,
    #[error("此数据库的路由表结构无法识别。请确认所选文件夹及 v2rayN 版本。")]
    UnsupportedDatabase,
    #[error("没有找到已启用的 GFW 路由方案。")]
    NoGfwProfile,
    #[error("无法唯一确定 GFW 路由方案，请先在 v2rayN 启用并选中所需方案，再重新读取。")]
    AmbiguousProfile,
    #[error("v2rayN 的路由方案或规则已更改，请重新读取后再同步。")]
    Conflict,
    #[error("请先为当前 v2rayN 方案选择一条目标规则。")]
    NeedsTargetSelection,
    #[error("此 v2rayN 方案或数据库是只读的。")]
    ReadOnly,
    #[error("v2rayN 数据库正忙，请稍后重试。")]
    Busy,
    #[error("没有可恢复的上一版 v2rayN 路由。")]
    NoBackup,
    #[error("无法{operation}。{source}")]
    Io {
        operation: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("无法保存或读取 v2rayN 路由的备份。")]
    Backup(#[source] serde_json::Error),
    #[error("无法读取或更新 v2rayN 路由数据库。{0}")]
    Database(#[source] rusqlite::Error),
    #[error("无法读取或更新 v2rayN 路由规则。{0}")]
    InvalidRules(#[from] RulesError),
    #[error("v2rayN 路由规则数量超出支持范围。")]
    RuleCount,
    #[error("当前核心或数据库不支持 sing-box 热重载。")]
    UnsupportedHotReload,
    #[error("请先退出热重载，再切换目标规则。")]
    HotTargetLocked,
    #[error("热重载绑定已在 v2rayN 中更改，请检查该方案的自定义规则集配置。")]
    HotBindingChanged,
    #[error(transparent)]
    Hot(#[from] HotError),
    #[error(transparent)]
    HotStore(#[from] StoreError),
}

impl ProfileError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NeedsV2rayn | Self::UnsupportedDatabase | Self::NoGfwProfile => "needs_v2rayn",
            Self::AmbiguousProfile => "ambiguous_profile",
            Self::Conflict => "conflict",
            Self::NeedsTargetSelection => "needs_target_selection",
            Self::ReadOnly => "readonly",
            Self::Busy => "busy",
            Self::NoBackup => "no_backup",
            Self::InvalidRules(_) | Self::RuleCount => "invalid_rules",
            Self::Io { .. } | Self::Backup(_) => "io",
            Self::Database(_) => "database",
            Self::UnsupportedHotReload => "hot_unsupported",
            Self::HotTargetLocked => "hot_target_locked",
            Self::HotBindingChanged => "conflict",
            Self::Hot(error) => error.code(),
            Self::HotStore(error) => error.code(),
        }
    }
}

impl From<rusqlite::Error> for ProfileError {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Busy,
            Some(ErrorCode::ReadOnly | ErrorCode::PermissionDenied) => Self::ReadOnly,
            Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt) => Self::UnsupportedDatabase,
            _ => Self::Database(error),
        }
    }
}

pub struct V2raynProfile {
    folder: PathBuf,
    app_data: PathBuf,
}

pub(crate) struct Installation {
    pub(crate) folder: PathBuf,
    pub(crate) database_path: PathBuf,
    pub(crate) read_only: bool,
}

struct ProfileRow {
    id: String,
    name: Option<String>,
    rules: StoredRules,
    custom_mapping: Option<String>,
    supports_custom_mapping: bool,
    enabled: bool,
    locked: bool,
    active: bool,
}

struct SelectedProfile {
    row: ProfileRow,
    active: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
struct StoredRules {
    rule_set: String,
    rule_num: Option<i64>,
}

#[derive(Deserialize, Serialize)]
struct ProfileBackup {
    #[serde(flatten)]
    rules: StoredRules,
    state: SavedProfile,
}

enum Edit<'a> {
    Apply(&'a [Entry]),
    Restore,
    SetHot(bool),
}

struct ActiveHot {
    paths: HotPaths,
    source: Snapshot,
    mapping_revision: String,
}

struct ProfileTarget {
    inspection: TargetRuleInspection,
    state: SavedProfile,
}

impl V2raynProfile {
    pub fn new(folder: PathBuf, app_data: PathBuf) -> Self {
        Self { folder, app_data }
    }

    pub fn load(&self) -> Result<ProfileSnapshot, ProfileError> {
        let installation = Installation::discover(&self.folder)?;
        let conn = installation.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let profile = installation.select(&conn)?;
        let remembered = self.get_profile_state(&installation, &profile)?;
        let target = resolve_target(&profile.row.rules, &remembered)?;
        if remembered != target.state {
            self.save_profile_state(&installation, &profile, &target.state)?;
        }
        self.snapshot(&installation, &profile, &profile.row.rules, target, false)
    }

    pub fn select_target(
        &self,
        target: &TargetRuleRef,
        expected_revision: &str,
    ) -> Result<ProfileSnapshot, ProfileError> {
        let installation = Installation::discover(&self.folder)?;
        let mut conn = installation.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let transaction = conn.transaction()?;
        let profile = installation.select_for_edit(&transaction)?;
        let remembered = self.get_profile_state(&installation, &profile)?;
        let rules = &profile.row.rules;
        let current = resolve_target(rules, &remembered)?;
        let hot = self.active_hot(&profile, rules, &current.state)?;
        let revision = self.revision(&installation, &profile, rules, &current.state, hot.as_ref());
        if revision != expected_revision {
            return Err(ProfileError::Conflict);
        }
        if hot.is_some() {
            return Err(ProfileError::HotTargetLocked);
        }
        if current.inspection.selected.as_ref() != Some(target) {
            validate_target_selection(&rules.rule_set, target, &remembered.tracking)?;
        }
        let selected = SavedProfile {
            binding: Some(binding_for(rules, target.clone())?),
            tracking: current.state.tracking,
            hot_reload: None,
            hot_transition: None,
        };
        let next = resolve_target(rules, &selected)?;
        if next.state != selected {
            return Err(ProfileError::Conflict);
        }
        let snapshot = self.snapshot(&installation, &profile, rules, next, false)?;
        if remembered != selected {
            self.save_profile_state(&installation, &profile, &selected)?;
        }
        Ok(snapshot)
    }

    pub fn list_other_imports(
        &self,
        expected_revision: &str,
    ) -> Result<Vec<OtherRuleImport>, ProfileError> {
        let installation = Installation::discover(&self.folder)?;
        let conn = installation.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let profile = installation.select_for_edit(&conn)?;
        let remembered = self.get_profile_state(&installation, &profile)?;
        let rules = &profile.row.rules;
        let current = resolve_target(rules, &remembered)?;
        let hot = self.active_hot(&profile, rules, &current.state)?;
        let revision = self.revision(&installation, &profile, rules, &current.state, hot.as_ref());
        if revision != expected_revision {
            return Err(ProfileError::Conflict);
        }
        let target = current
            .inspection
            .selected
            .ok_or(ProfileError::NeedsTargetSelection)?;
        Ok(list_other_importable_rules(&rules.rule_set, &target)?)
    }

    pub fn apply(
        &self,
        entries: &[Entry],
        expected_revision: &str,
    ) -> Result<ProfileSnapshot, ProfileError> {
        self.edit(expected_revision, Edit::Apply(entries))
    }

    pub fn restore(&self, expected_revision: &str) -> Result<ProfileSnapshot, ProfileError> {
        self.edit(expected_revision, Edit::Restore)
    }

    pub fn set_hot_reload(
        &self,
        enabled: bool,
        expected_revision: &str,
    ) -> Result<ProfileSnapshot, ProfileError> {
        self.edit(expected_revision, Edit::SetHot(enabled))
    }

    pub fn set_auto_restart(
        &self,
        enabled: bool,
        expected_revision: &str,
    ) -> Result<ProfileSnapshot, ProfileError> {
        let mut snapshot = self.load()?;
        if snapshot.revision != expected_revision {
            return Err(ProfileError::Conflict);
        }
        connection::set_auto_restart(&self.app_data, &snapshot.connection.folder, enabled)
            .map_err(|error| io_error("保存自动重启偏好", error))?;
        snapshot.connection.auto_restart = enabled;
        Ok(snapshot)
    }

    fn edit(
        &self,
        expected_revision: &str,
        edit: Edit<'_>,
    ) -> Result<ProfileSnapshot, ProfileError> {
        let installation = Installation::discover(&self.folder)?;
        if installation.read_only {
            return Err(ProfileError::ReadOnly);
        }
        let mut conn = installation.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if conn.is_readonly(MAIN_DB)? {
            return Err(ProfileError::ReadOnly);
        }
        let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut profile = installation.select_for_edit(&transaction)?;
        let remembered = self.get_profile_state(&installation, &profile)?;
        let current = profile.row.rules.clone();
        let target = resolve_target(&current, &remembered)?;
        let hot = self.active_hot(&profile, &current, &target.state)?;
        if self.revision(
            &installation,
            &profile,
            &current,
            &target.state,
            hot.as_ref(),
        ) != expected_revision
        {
            return Err(ProfileError::Conflict);
        }
        if profile.row.locked {
            return Err(ProfileError::ReadOnly);
        }
        let binding = target
            .state
            .binding
            .as_ref()
            .ok_or(ProfileError::NeedsTargetSelection)?;

        if let Some(hot) = hot.as_ref() {
            let store = hot.paths.store();
            match edit {
                Edit::Apply(entries) => {
                    let source = store.apply_list(entries, &hot.source.revision)?;
                    return self.make_snapshot(
                        &installation,
                        &profile,
                        &current,
                        target,
                        false,
                        Some(ActiveHot {
                            paths: hot.paths.clone(),
                            source,
                            mapping_revision: hot.mapping_revision.clone(),
                        }),
                    );
                }
                Edit::Restore => {
                    let source = store.restore_previous(&hot.source.revision)?;
                    return self.make_snapshot(
                        &installation,
                        &profile,
                        &current,
                        target,
                        false,
                        Some(ActiveHot {
                            paths: hot.paths.clone(),
                            source,
                            mapping_revision: hot.mapping_revision.clone(),
                        }),
                    );
                }
                Edit::SetHot(_) => {}
            }
        }

        let mapping_before = profile.row.custom_mapping.clone();
        let mut next_mapping = mapping_before.clone();
        let transition = matches!(edit, Edit::SetHot(_));
        let (next, next_state) = match edit {
            Edit::SetHot(true) if hot.is_none() => {
                if !profile.row.supports_custom_mapping
                    || !v2rayn_runtime::supports_hot_reload(&installation.folder)
                {
                    return Err(ProfileError::UnsupportedHotReload);
                }
                let entries = read_target_rule(&current.rule_set, &binding.target_rule)?;
                let merged = enable_hot_rule(
                    &current.rule_set,
                    &binding.target_rule,
                    &target.state.tracking,
                )?;
                let (rules, mut state) = merged_rules(merged.rule)?;
                let generation = uuid::Uuid::new_v4();
                let paths = HotPaths::new(&self.app_data, generation);
                let contents = paths.initial_contents(
                    &installation.folder,
                    mapping_before.as_deref(),
                    &entries,
                )?;
                paths.replace(&Default::default(), &contents)?;
                next_mapping = Some(paths.mapping.to_string_lossy().into_owned());
                state.hot_reload = Some(SavedHotReload {
                    generation,
                    previous_mapping: mapping_before.clone(),
                    layout: merged.layout,
                });
                (rules, state)
            }
            Edit::SetHot(false) if hot.is_some() => {
                let hot = hot.as_ref().expect("matched active hot reload");
                let hot_state = target
                    .state
                    .hot_reload
                    .as_ref()
                    .expect("matched active hot reload");
                let merged = disable_hot_rule(
                    &current.rule_set,
                    &binding.target_rule,
                    &hot.source.entries,
                    &target.state.tracking,
                    hot_state.layout.as_ref(),
                )?;
                next_mapping = hot_state.previous_mapping.clone();
                merged_rules(merged)?
            }
            Edit::SetHot(_) => {
                return self.snapshot(&installation, &profile, &current, target, false);
            }
            Edit::Apply(entries) => {
                let merged = merge_target_rule(
                    &current.rule_set,
                    &binding.target_rule,
                    entries,
                    &target.state.tracking,
                )?;
                if merged.rule_set == current.rule_set {
                    return self.snapshot(&installation, &profile, &current, target, false);
                }
                merged_rules(merged)?
            }
            Edit::Restore => {
                let key = installation.backup_key(&profile, &current, &target.state);
                let bytes = fs::read(self.backup_path(&key)).map_err(|error| {
                    if error.kind() == io::ErrorKind::NotFound {
                        ProfileError::NoBackup
                    } else {
                        io_error("读取 v2rayN 路由备份", error)
                    }
                })?;
                let backup: ProfileBackup =
                    serde_json::from_slice(&bytes).map_err(ProfileError::Backup)?;
                if backup.state.hot_reload.is_some() {
                    return Err(ProfileError::Conflict);
                }
                (backup.rules, backup.state)
            }
        };
        if current == next && target.state == next_state && mapping_before == next_mapping {
            return self.snapshot(&installation, &profile, &current, target, false);
        }
        let next_target = resolve_target(&next, &next_state)?;
        if next_target.state != next_state || next_state.binding.is_none() {
            return Err(ProfileError::Conflict);
        }
        profile.row.custom_mapping = next_mapping;
        let snapshot = self.snapshot(&installation, &profile, &next, next_target, !transition)?;

        if !transition {
            self.save_backup(
                &installation.backup_key(&profile, &next, &next_state),
                &current,
                &target.state,
            )?;
        }
        let updated = if transition {
            transaction.execute(
                "UPDATE RoutingItem SET RuleSet = ?1, RuleNum = ?2, CustomRulesetPath4Singbox = ?3 WHERE Id = ?4",
                params![next.rule_set, next.rule_num, profile.row.custom_mapping, profile.row.id],
            )?
        } else {
            transaction.execute(
                "UPDATE RoutingItem SET RuleSet = ?1, RuleNum = ?2 WHERE Id = ?3",
                params![next.rule_set, next.rule_num, profile.row.id],
            )?
        };
        if updated != 1 {
            return Err(ProfileError::Conflict);
        }
        let state_changed = remembered != next_state;
        if transition {
            // The database mapping selects the correct settings if interrupted during commit.
            let mut staged = remembered.clone();
            staged.hot_transition = Some(Box::new(HotTransition {
                mapping_before,
                mapping_after: profile.row.custom_mapping.clone(),
                next: next_state.clone(),
            }));
            self.save_profile_state(&installation, &profile, &staged)?;
        } else if state_changed {
            // A settings failure leaves the SQL transaction uncommitted.
            self.save_profile_state(&installation, &profile, &next_state)?;
        }
        if let Err(error) = transaction.commit() {
            if transition {
                let _ = self.save_profile_state(&installation, &profile, &remembered);
            } else if state_changed {
                self.save_profile_state(&installation, &profile, &remembered)?;
            }
            return Err(error.into());
        }
        if transition {
            // The staged settings are usable even if the final write is interrupted.
            let _ = self.save_profile_state(&installation, &profile, &next_state);
        }
        Ok(snapshot)
    }

    fn active_hot(
        &self,
        profile: &SelectedProfile,
        rules: &StoredRules,
        state: &SavedProfile,
    ) -> Result<Option<ActiveHot>, ProfileError> {
        self.load_hot_source(
            profile.row.custom_mapping.as_deref(),
            &rules.rule_set,
            state,
        )
    }

    fn load_hot_source(
        &self,
        mapping: Option<&str>,
        rule_set: &str,
        state: &SavedProfile,
    ) -> Result<Option<ActiveHot>, ProfileError> {
        let Some(hot) = &state.hot_reload else {
            return Ok(None);
        };
        let binding = state
            .binding
            .as_ref()
            .ok_or(ProfileError::HotBindingChanged)?;
        let paths = HotPaths::new(&self.app_data, hot.generation);
        if mapping.map(Path::new) != Some(paths.mapping.as_path()) {
            return Err(ProfileError::HotBindingChanged);
        }
        validate_hot_rule(rule_set, &binding.target_rule, hot.layout.as_ref())?;
        let mapping_revision = paths.validate_mapping()?;
        if !paths.source.is_file() {
            return Err(ProfileError::HotBindingChanged);
        }
        let source = paths.store().load_list()?;
        Ok(Some(ActiveHot {
            paths,
            source,
            mapping_revision,
        }))
    }

    fn revision(
        &self,
        installation: &Installation,
        profile: &SelectedProfile,
        rules: &StoredRules,
        state: &SavedProfile,
        hot: Option<&ActiveHot>,
    ) -> String {
        let base = installation.revision(profile, rules, state);
        match hot {
            Some(hot) => format!("{base}:{}:{}", hot.mapping_revision, hot.source.revision),
            None => base,
        }
    }

    fn get_profile_state(
        &self,
        installation: &Installation,
        profile: &SelectedProfile,
    ) -> Result<SavedProfile, ProfileError> {
        self.group_settings(
            installation,
            &profile.row.id,
            profile.row.custom_mapping.as_deref(),
        )
    }

    fn group_settings(
        &self,
        installation: &Installation,
        id: &str,
        mapping: Option<&str>,
    ) -> Result<SavedProfile, ProfileError> {
        let mut state = get_profile_state(&self.app_data, &display_path(&installation.folder), id)
            .map_err(|error| io_error("读取 v2rayN 目标规则设置", error))?;
        if let Some(staged) = state.hot_transition.take() {
            if mapping == staged.mapping_after.as_deref() {
                return Ok(staged.next);
            }
            if mapping != staged.mapping_before.as_deref() {
                return Err(ProfileError::HotBindingChanged);
            }
        }
        Ok(state)
    }

    pub(crate) fn group_hot_managed(
        &self,
        installation: &Installation,
        id: &str,
        mapping: Option<&str>,
    ) -> Result<bool, ProfileError> {
        if mapping
            .map(Path::new)
            .is_some_and(|path| path.starts_with(self.app_data.join("v2rayn-hot-reload")))
        {
            return Ok(true);
        }
        match self.group_settings(installation, id, mapping) {
            Ok(settings) => Ok(settings.hot_reload.is_some()),
            Err(ProfileError::HotBindingChanged) => Ok(true),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn inline_group_hot_rules(
        &self,
        installation: &Installation,
        id: &str,
        rule_set: &str,
        mapping: Option<&str>,
    ) -> Result<String, ProfileError> {
        let state = self.group_settings(installation, id, mapping)?;
        let hot = state
            .hot_reload
            .as_ref()
            .ok_or(ProfileError::HotBindingChanged)?;
        let source = self
            .load_hot_source(mapping, rule_set, &state)?
            .ok_or(ProfileError::HotBindingChanged)?;
        let binding = state
            .binding
            .as_ref()
            .ok_or(ProfileError::HotBindingChanged)?;
        if let TargetRuleRef::ByIndex(_) = binding.target_rule
            && target_index_guard(rule_set, &binding.target_rule)? != binding.index_guard
        {
            return Err(ProfileError::HotBindingChanged);
        }
        let merged = inline_hot_rule(
            rule_set,
            &binding.target_rule,
            &source.source.entries,
            &state.tracking,
            hot.layout.as_ref(),
        )?;
        Ok(merged.rule_set)
    }

    fn save_profile_state(
        &self,
        installation: &Installation,
        profile: &SelectedProfile,
        state: &SavedProfile,
    ) -> Result<(), ProfileError> {
        save_profile_state(
            &self.app_data,
            &display_path(&installation.folder),
            &profile.row.id,
            state,
        )
        .map_err(|error| io_error("保存 v2rayN 目标规则设置", error))
    }

    fn snapshot(
        &self,
        installation: &Installation,
        profile: &SelectedProfile,
        rules: &StoredRules,
        target: ProfileTarget,
        changed: bool,
    ) -> Result<ProfileSnapshot, ProfileError> {
        let hot = self.active_hot(profile, rules, &target.state)?;
        self.make_snapshot(installation, profile, rules, target, changed, hot)
    }

    fn make_snapshot(
        &self,
        installation: &Installation,
        profile: &SelectedProfile,
        rules: &StoredRules,
        target: ProfileTarget,
        changed: bool,
        hot: Option<ActiveHot>,
    ) -> Result<ProfileSnapshot, ProfileError> {
        let revision = self.revision(installation, profile, rules, &target.state, hot.as_ref());
        let needs_target_selection = target.state.binding.is_none();
        let can_write = !installation.read_only && !profile.row.locked && !needs_target_selection;
        let selected = target.inspection.selected;
        let supports_hot_reload = v2rayn_runtime::supports_hot_reload(&installation.folder);
        let runtime_target = match &hot {
            Some(hot) => RuntimeTarget::Hot {
                path: &hot.paths.source,
            },
            None => RuntimeTarget::Direct {
                rule_set: &rules.rule_set,
                target: selected.as_ref(),
            },
        };
        let runtime_status =
            v2rayn_runtime::check(&installation.folder, profile.active, runtime_target);
        let sync_mode = if hot.is_some() {
            SyncMode::HotReload
        } else {
            SyncMode::Inline
        };
        let (entries, can_restore) = match hot {
            Some(hot) => (hot.source.entries, can_write && hot.source.can_restore),
            None => (
                match &selected {
                    Some(target_rule) => read_target_rule(&rules.rule_set, target_rule)?,
                    None => Vec::new(),
                },
                can_write
                    && (changed
                        || self
                            .backup_path(&installation.backup_key(profile, rules, &target.state))
                            .is_file()),
            ),
        };
        let layout = target
            .state
            .hot_reload
            .as_ref()
            .and_then(|hot| hot.layout.as_ref());
        let embeds_marker = sync_mode == SyncMode::HotReload && layout.is_none();
        let mut candidates = target.inspection.candidates;
        if let Some(layout) = layout {
            let companion = TargetRuleRef::ById(layout.marker_id.clone());
            candidates.retain(|candidate| candidate.target_rule != companion);
        }
        let (index, label, position, preserved_pattern_count) = match target.inspection.candidate {
            Some(candidate) => (
                Some(candidate.index),
                Some(candidate.label),
                Some(candidate.position),
                candidate
                    .preserved_pattern_count
                    .saturating_sub(usize::from(embeds_marker)),
            ),
            None => (None, None, None, 0),
        };
        let folder = display_path(&installation.folder);
        let auto_restart = connection::auto_restart(&self.app_data, &folder).unwrap_or(false);
        Ok(ProfileSnapshot {
            entries,
            can_restore,
            revision,
            connection: ProfileConnection {
                folder,
                profile_name: profile
                    .row
                    .name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| "未命名方案".into()),
                profile_id: profile.row.id.clone(),
                database_path: display_path(&installation.database_path),
                active: profile.active,
                can_write,
                runtime_status,
                sync_mode,
                can_enable_hot_reload: can_write
                    && profile.row.supports_custom_mapping
                    && supports_hot_reload,
                auto_restart,
                runtime_notice: None,
                target_rule: selected,
                target_rule_guard: target.state.binding.and_then(|binding| binding.index_guard),
                target_rule_label: label,
                target_rule_index: index,
                target_rule_position: position,
                needs_target_selection,
                candidates,
                preserved_pattern_count,
                other_importable_count: target.inspection.other_importable_count,
            },
        })
    }

    fn backup_path(&self, key: &str) -> PathBuf {
        self.app_data.join(BACKUP_DIR).join(format!("{key}.json"))
    }

    fn save_backup(
        &self,
        key: &str,
        rules: &StoredRules,
        state: &SavedProfile,
    ) -> Result<(), ProfileError> {
        let backup_dir = self.app_data.join(BACKUP_DIR);
        fs::create_dir_all(&backup_dir)
            .map_err(|error| io_error("创建 v2rayN 路由备份目录", error))?;
        let mut staged = tempfile::NamedTempFile::new_in(backup_dir)
            .map_err(|error| io_error("创建 v2rayN 路由备份", error))?;
        let bytes = serde_json::to_vec(&ProfileBackup {
            rules: rules.clone(),
            state: state.clone(),
        })
        .map_err(ProfileError::Backup)?;
        staged
            .write_all(&bytes)
            .and_then(|()| staged.as_file().sync_all())
            .map_err(|error| io_error("写入 v2rayN 路由备份", error))?;
        // Keep the live revision's backup available until the SQLite commit succeeds.
        staged
            .persist(self.backup_path(key))
            .map_err(|error| io_error("保存 v2rayN 路由备份", error.error))?;
        Ok(())
    }
}

impl Installation {
    pub(crate) fn discover(folder: &Path) -> Result<Self, ProfileError> {
        let folder = fs::canonicalize(folder).map_err(discovery_error)?;
        let database_path = folder.join("guiConfigs").join("guiNDB.db");
        let metadata = fs::metadata(&database_path).map_err(discovery_error)?;
        if !metadata.is_file() {
            return Err(ProfileError::NeedsV2rayn);
        }
        Ok(Self {
            folder,
            database_path,
            read_only: metadata.permissions().readonly(),
        })
    }

    pub(crate) fn open(&self, flags: OpenFlags) -> Result<Connection, ProfileError> {
        let conn = Connection::open_with_flags(&self.database_path, flags)?;
        conn.busy_timeout(Duration::from_millis(750))?;
        Ok(conn)
    }

    fn select(&self, conn: &Connection) -> Result<SelectedProfile, ProfileError> {
        let columns = routing_columns(conn)?;
        let has_column = |name| {
            columns
                .iter()
                .any(|column| column.eq_ignore_ascii_case(name))
        };
        if !["Id", "Remarks", "RuleSet", "RuleNum", "Enabled", "Locked"]
            .into_iter()
            .all(has_column)
        {
            return Err(ProfileError::UnsupportedDatabase);
        }
        let active = if has_column("IsActive") {
            "COALESCE(IsActive = 1, 0)"
        } else {
            "0"
        };
        let supports_custom_mapping = has_column("CustomRulesetPath4Singbox");
        let custom_mapping = if supports_custom_mapping {
            "CustomRulesetPath4Singbox"
        } else {
            "NULL"
        };
        let mut statement = conn.prepare(&format!(
            "SELECT Id, Remarks, COALESCE(RuleSet, '[]'), RuleNum,\
             COALESCE(Enabled = 1, 1), COALESCE(Locked = 1, 0), {active}, {custom_mapping} FROM RoutingItem"
        ))?;
        let mut profiles = statement
            .query_map([], |row| {
                Ok(ProfileRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    rules: StoredRules {
                        rule_set: row.get(2)?,
                        rule_num: row.get(3)?,
                    },
                    enabled: row.get(4)?,
                    locked: row.get(5)?,
                    active: row.get(6)?,
                    custom_mapping: row.get(7)?,
                    supports_custom_mapping,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut active_profiles = profiles.iter().filter(|row| row.active);
        let marked_active = active_profiles.next().map(|row| row.id.clone());
        if active_profiles.next().is_some() {
            return Err(ProfileError::AmbiguousProfile);
        }
        let active_id = match marked_active {
            Some(id) => Some(id),
            None => self.legacy_active_id()?,
        };
        if let Some(index) = profiles
            .iter()
            .position(|row| row.enabled && Some(&row.id) == active_id.as_ref())
        {
            let row = profiles.swap_remove(index);
            if is_gfw(&row)? {
                return Ok(SelectedProfile { row, active: true });
            }
        }

        let mut matching = None;
        for row in profiles.into_iter().filter(|row| row.enabled) {
            if is_gfw(&row)? && matching.replace(row).is_some() {
                return Err(ProfileError::AmbiguousProfile);
            }
        }
        matching
            .map(|row| SelectedProfile { row, active: false })
            .ok_or(ProfileError::NoGfwProfile)
    }

    fn select_for_edit(&self, conn: &Connection) -> Result<SelectedProfile, ProfileError> {
        self.select(conn).map_err(|error| match error {
            ProfileError::NoGfwProfile | ProfileError::AmbiguousProfile => ProfileError::Conflict,
            other => other,
        })
    }

    pub(crate) fn legacy_active_id(&self) -> Result<Option<String>, ProfileError> {
        let config_path = self.folder.join("guiConfigs").join("guiNConfig.json");
        let bytes = match fs::read(config_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error("读取 v2rayN 设置", error)),
        };
        let config = serde_json::from_slice::<Value>(
            bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
        )
        .map_err(|_| ProfileError::UnsupportedDatabase)?;
        Ok(property(&config, "RoutingBasicItem")
            .and_then(|routing| property(routing, "RoutingIndexId"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned))
    }

    fn revision(
        &self,
        profile: &SelectedProfile,
        rules: &StoredRules,
        state: &SavedProfile,
    ) -> String {
        let mut digest = self.rules_digest(profile, rules, state);
        digest.update([
            u8::from(profile.active),
            u8::from(profile.row.active),
            u8::from(profile.row.enabled),
            u8::from(profile.row.locked),
        ]);
        if let Some(mapping) = &profile.row.custom_mapping {
            digest.update((mapping.len() as u64).to_le_bytes());
            digest.update(mapping.as_bytes());
        }
        format!("{:x}", digest.finalize())
    }

    fn backup_key(
        &self,
        profile: &SelectedProfile,
        rules: &StoredRules,
        state: &SavedProfile,
    ) -> String {
        // A profile can be activated or unlocked after saving while its rule contents stay the same.
        format!("{:x}", self.rules_digest(profile, rules, state).finalize())
    }

    fn rules_digest(
        &self,
        profile: &SelectedProfile,
        rules: &StoredRules,
        state: &SavedProfile,
    ) -> Sha256 {
        let mut digest = Sha256::new();
        for field in [
            self.folder.as_os_str().as_encoded_bytes(),
            profile.row.id.as_bytes(),
            rules.rule_set.as_bytes(),
        ] {
            digest.update((field.len() as u64).to_le_bytes());
            digest.update(field);
        }
        digest.update([u8::from(rules.rule_num.is_some())]);
        digest.update(rules.rule_num.unwrap_or_default().to_le_bytes());
        let target = state.binding.as_ref();
        match target.map(|binding| &binding.target_rule) {
            None => digest.update([0]),
            Some(TargetRuleRef::ById(id)) => {
                digest.update([1]);
                digest.update((id.len() as u64).to_le_bytes());
                digest.update(id.as_bytes());
            }
            Some(TargetRuleRef::ByIndex(index)) => {
                digest.update([2]);
                digest.update((*index as u64).to_le_bytes());
            }
            Some(TargetRuleRef::CreateManaged) => digest.update([3]),
        }
        let guard = target
            .and_then(|binding| binding.index_guard.as_deref())
            .unwrap_or_default();
        digest.update((guard.len() as u64).to_le_bytes());
        digest.update(guard.as_bytes());
        for ids in [&state.tracking.created, &state.tracking.auto_disabled] {
            digest.update((ids.len() as u64).to_le_bytes());
            for id in ids {
                digest.update((id.len() as u64).to_le_bytes());
                digest.update(id.as_bytes());
            }
        }
        digest
    }
}

fn merged_rules(
    merged: crate::v2rayn_rules::TargetRuleMerge,
) -> Result<(StoredRules, SavedProfile), ProfileError> {
    let rules = StoredRules {
        rule_set: merged.rule_set,
        rule_num: Some(i64::try_from(merged.rule_num).map_err(|_| ProfileError::RuleCount)?),
    };
    let state = SavedProfile {
        binding: Some(binding_for(&rules, merged.target_rule)?),
        tracking: merged.tracking,
        hot_reload: None,
        hot_transition: None,
    };
    Ok((rules, state))
}

fn resolve_target(
    rules: &StoredRules,
    remembered: &SavedProfile,
) -> Result<ProfileTarget, ProfileError> {
    let binding = remembered
        .binding
        .as_ref()
        .filter(|binding| match binding.target_rule {
            TargetRuleRef::ByIndex(_) => binding.index_guard.as_ref().is_some_and(|saved| {
                target_index_guard(&rules.rule_set, &binding.target_rule)
                    .is_ok_and(|actual| actual.as_ref() == Some(saved))
            }),
            _ => true,
        });
    let inspection = inspect_rules(
        &rules.rule_set,
        binding.map(|binding| &binding.target_rule),
        &remembered.tracking,
    )?;
    if remembered.hot_reload.is_some()
        && (binding.is_none()
            || inspection.selected.as_ref() != binding.map(|binding| &binding.target_rule))
    {
        return Err(ProfileError::HotBindingChanged);
    }
    let binding = inspection
        .selected
        .clone()
        .map(|target| binding_for(rules, target))
        .transpose()?;
    Ok(ProfileTarget {
        inspection,
        state: SavedProfile {
            binding,
            tracking: remembered.tracking.clone(),
            hot_reload: remembered.hot_reload.clone(),
            hot_transition: None,
        },
    })
}

fn binding_for(
    rules: &StoredRules,
    target_rule: TargetRuleRef,
) -> Result<SavedTarget, ProfileError> {
    let index_guard = target_index_guard(&rules.rule_set, &target_rule)?;
    Ok(SavedTarget {
        target_rule,
        index_guard,
    })
}

fn is_gfw(row: &ProfileRow) -> Result<bool, ProfileError> {
    if row.rules.rule_set.trim().is_empty() {
        return Ok(false);
    }
    Ok(has_gfw_tag(&row.rules.rule_set)?)
}

fn property<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    value
        .as_object()?
        .iter()
        .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
}

fn discovery_error(error: io::Error) -> ProfileError {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => ProfileError::NeedsV2rayn,
        _ => io_error("定位 v2rayN 数据库", error),
    }
}

fn io_error(operation: &'static str, source: io::Error) -> ProfileError {
    ProfileError::Io { operation, source }
}

pub(crate) fn routing_columns(conn: &Connection) -> Result<Vec<String>, ProfileError> {
    let mut schema = conn.prepare("PRAGMA table_info(RoutingItem)")?;
    let columns = schema
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(columns)
}

pub(crate) fn display_path(path: &Path) -> PathBuf {
    let path_text = path.to_string_lossy();
    if cfg!(windows) && !matches!(path_text, std::borrow::Cow::Owned(_)) {
        if let Some(unc) = path_text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(drive) = path_text.strip_prefix(r"\\?\")
            && drive.as_bytes().get(1) == Some(&b':')
        {
            return PathBuf::from(drive);
        }
    }
    path.to_owned()
}

use crate::connection::{SavedProfile, SavedTarget, get_profile_state, save_profile_state};
use crate::domain::Entry;
use crate::v2rayn_rules::{
    GfwPosition, OtherRuleImport, RuleCandidate, RuleTracking, RulesError, TargetRuleInspection,
    TargetRuleRef, has_gfw_tag, inspect_rules, list_other_importable_rules, merge_target_rule,
    read_target_rule, target_index_guard, validate_target_selection,
};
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
pub enum RuntimeStatus {
    Pending,
    Unverified,
    Inactive,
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

struct Installation {
    folder: PathBuf,
    database_path: PathBuf,
    read_only: bool,
}

struct ProfileRow {
    id: String,
    name: Option<String>,
    rules: StoredRules,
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
        if installation.revision(&profile, rules, &current.state) != expected_revision {
            return Err(ProfileError::Conflict);
        }
        if current.inspection.selected.as_ref() != Some(target) {
            validate_target_selection(&rules.rule_set, target, &remembered.tracking)?;
        }
        let selected = SavedProfile {
            binding: Some(binding_for(rules, target.clone())?),
            tracking: current.state.tracking,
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
        if installation.revision(&profile, rules, &current.state) != expected_revision {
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
        self.edit(expected_revision, |current, target, tracking, _| {
            let next =
                merge_target_rule(&current.rule_set, &target.target_rule, entries, tracking)?;
            if next.rule_set == current.rule_set {
                return Ok(None);
            }
            let rule_num = i64::try_from(next.rule_num).map_err(|_| ProfileError::RuleCount)?;
            let rules = StoredRules {
                rule_set: next.rule_set,
                rule_num: Some(rule_num),
            };
            let state = SavedProfile {
                binding: Some(binding_for(&rules, next.target_rule)?),
                tracking: next.tracking,
            };
            Ok(Some(ProfileBackup { rules, state }))
        })
    }

    pub fn restore(&self, expected_revision: &str) -> Result<ProfileSnapshot, ProfileError> {
        self.edit(expected_revision, |_, _, _, backup_key| {
            let backup = fs::read(self.backup_path(backup_key)).map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    ProfileError::NoBackup
                } else {
                    io_error("读取 v2rayN 路由备份", error)
                }
            })?;
            serde_json::from_slice(&backup)
                .map(Some)
                .map_err(ProfileError::Backup)
        })
    }

    fn edit(
        &self,
        expected_revision: &str,
        prepare: impl FnOnce(
            &StoredRules,
            &SavedTarget,
            &RuleTracking,
            &str,
        ) -> Result<Option<ProfileBackup>, ProfileError>,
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
        let profile = installation.select_for_edit(&transaction)?;
        let remembered = self.get_profile_state(&installation, &profile)?;
        let current = &profile.row.rules;
        let target = resolve_target(current, &remembered)?;
        if installation.revision(&profile, current, &target.state) != expected_revision {
            return Err(ProfileError::Conflict);
        }
        if profile.row.locked {
            return Err(ProfileError::ReadOnly);
        }

        let current_binding = target
            .state
            .binding
            .as_ref()
            .ok_or(ProfileError::NeedsTargetSelection)?;
        let key = installation.backup_key(&profile, current, &target.state);
        let Some(ProfileBackup {
            rules: next,
            state: next_state,
        }) = prepare(current, current_binding, &target.state.tracking, &key)?
        else {
            return self.snapshot(&installation, &profile, current, target, false);
        };
        if current == &next && target.state == next_state {
            return self.snapshot(&installation, &profile, current, target, false);
        }
        let next_target = resolve_target(&next, &next_state)?;
        if next_target.state != next_state || next_state.binding.is_none() {
            return Err(ProfileError::Conflict);
        }
        let snapshot = self.snapshot(&installation, &profile, &next, next_target, true)?;

        self.save_backup(
            &installation.backup_key(&profile, &next, &next_state),
            current,
            &target.state,
        )?;
        let updated = transaction.execute(
            "UPDATE RoutingItem SET RuleSet = ?1, RuleNum = ?2 WHERE Id = ?3",
            params![next.rule_set, next.rule_num, profile.row.id],
        )?;
        if updated != 1 {
            return Err(ProfileError::Conflict);
        }
        let state_changed = remembered != next_state;
        if state_changed {
            // A settings failure leaves the SQL transaction uncommitted.
            self.save_profile_state(&installation, &profile, &next_state)?;
        }
        if let Err(error) = transaction.commit() {
            if state_changed {
                self.save_profile_state(&installation, &profile, &remembered)?;
            }
            return Err(error.into());
        }
        Ok(snapshot)
    }

    fn get_profile_state(
        &self,
        installation: &Installation,
        profile: &SelectedProfile,
    ) -> Result<SavedProfile, ProfileError> {
        get_profile_state(
            &self.app_data,
            &display_path(&installation.folder),
            &profile.row.id,
        )
        .map_err(|error| io_error("读取 v2rayN 目标规则设置", error))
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
        let revision = installation.revision(profile, rules, &target.state);
        let needs_target_selection = target.state.binding.is_none();
        let can_write = !installation.read_only && !profile.row.locked && !needs_target_selection;
        let runtime_status = match (profile.active, changed) {
            (false, _) => RuntimeStatus::Inactive,
            (true, true) => RuntimeStatus::Pending,
            (true, false) => RuntimeStatus::Unverified,
        };
        let selected = target.inspection.selected;
        let entries = match &selected {
            Some(target_rule) => read_target_rule(&rules.rule_set, target_rule)?,
            None => Vec::new(),
        };
        let can_restore = can_write
            && (changed
                || self
                    .backup_path(&installation.backup_key(profile, rules, &target.state))
                    .is_file());
        let (index, label, position, preserved_pattern_count) = match target.inspection.candidate {
            Some(candidate) => (
                Some(candidate.index),
                Some(candidate.label),
                Some(candidate.position),
                candidate.preserved_pattern_count,
            ),
            None => (None, None, None, 0),
        };
        Ok(ProfileSnapshot {
            entries,
            can_restore,
            revision,
            connection: ProfileConnection {
                folder: display_path(&installation.folder),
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
                target_rule: selected,
                target_rule_guard: target.state.binding.and_then(|binding| binding.index_guard),
                target_rule_label: label,
                target_rule_index: index,
                target_rule_position: position,
                needs_target_selection,
                candidates: target.inspection.candidates,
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
    fn discover(folder: &Path) -> Result<Self, ProfileError> {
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

    fn open(&self, flags: OpenFlags) -> Result<Connection, ProfileError> {
        let conn = Connection::open_with_flags(&self.database_path, flags)?;
        conn.busy_timeout(Duration::from_millis(750))?;
        Ok(conn)
    }

    fn select(&self, conn: &Connection) -> Result<SelectedProfile, ProfileError> {
        let mut schema = conn.prepare("PRAGMA table_info(RoutingItem)")?;
        let columns = schema
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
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
        let mut statement = conn.prepare(&format!(
            "SELECT Id, Remarks, COALESCE(RuleSet, '[]'), RuleNum,\
             COALESCE(Enabled = 1, 1), COALESCE(Locked = 1, 0), {active} FROM RoutingItem"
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

    fn legacy_active_id(&self) -> Result<Option<String>, ProfileError> {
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

fn display_path(path: &Path) -> PathBuf {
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

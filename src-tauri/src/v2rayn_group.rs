use crate::group_exchange::{
    GroupCodecError, GroupExportFormat, GroupImportFormat, GroupImportInspection, GroupRuleStats,
    group_export_file_name, group_rule_stats, parse_group_rules, render_routing_group,
};
use crate::store::{StoreError, persist, stage};
use crate::v2rayn_profile::{
    Installation, ProfileError, V2raynProfile, display_path, routing_columns,
};
use crate::v2rayn_rules::contains_legacy_hot_marker;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{
    Connection, MAIN_DB, OpenFlags, Row, TransactionBehavior, params, params_from_iter,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::PathBuf;
use uuid::Uuid;

const BACKUP_DIR: &str = "v2rayn-group-backups";
const REQUIRED_COLUMNS: &[&str] = &["Id", "Remarks", "RuleSet", "RuleNum", "Enabled", "Locked"];
const OPTIONAL_WRITABLE: &[&str] = &["DomainStrategy", "DomainStrategy4Singbox", "Url"];

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingGroupSummary {
    pub id: String,
    pub remarks: String,
    pub rule_count: usize,
    pub active: bool,
    pub locked: bool,
    pub enabled: bool,
    pub hot_reload: bool,
    pub stats: GroupRuleStats,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupList {
    pub groups: Vec<RoutingGroupSummary>,
    pub groups_revision: String,
    pub supports_activation: bool,
    pub can_write: bool,
    pub can_undo: bool,
    pub undo_target: Option<String>,
    pub folder: PathBuf,
    pub database_path: PathBuf,
}

#[derive(Debug)]
pub struct PreparedGroupExport {
    pub file_name: String,
    pub bytes: Vec<u8>,
    pub rule_count: usize,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupImportMode {
    Create,
    Overwrite,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupWriteOptions {
    pub mode: GroupImportMode,
    pub remarks: Option<String>,
    pub target_id: Option<String>,
    pub domain_strategy: Option<String>,
    #[serde(default)]
    pub make_active: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMutation {
    pub changed: bool,
    pub affected_active: bool,
    pub remarks: String,
}

#[derive(Debug, thiserror::Error)]
pub enum GroupError {
    #[error(transparent)]
    Profile(#[from] ProfileError),
    #[error(transparent)]
    Codec(#[from] GroupCodecError),
    #[error("路由组已在 v2rayN 中变化，请重新读取后再试。")]
    Conflict,
    #[error("没有找到选中的路由组。")]
    NotFound,
    #[error("已锁定的路由组不能覆盖或撤销。")]
    Locked,
    #[error("热重载托管中的路由组不能覆盖或撤销，请先切回直写规则。")]
    HotReload,
    #[error("无法读取热重载组的完整个人名单。请在 v2rayN 核对规则集配置后重试。")]
    HotExport,
    #[error("规则含有旧版个人热重载标记，Xray 无法加载。请用名单管理器重新导出完整路由组。")]
    LegacyHotMarker,
    #[error("此数据库无法设置活动路由组。")]
    UnsupportedActivation,
    #[error("停用的路由组无法设为活动方案。")]
    DisabledActivation,
    #[error("请输入分组名称。")]
    InvalidName,
    #[error("请选择有效的域名策略。")]
    InvalidStrategy,
    #[error("路由组的排序值或规则数超出当前版本支持范围。")]
    IntegerRange,
    #[error("没有可撤销的组导入。")]
    NoBackup,
    #[error("无法读取组导入备份。")]
    BackupIo(#[source] io::Error),
    #[error("组导入备份格式无效。")]
    BackupFormat(#[from] serde_json::Error),
    #[error("无法保存组导入备份。")]
    BackupWrite(#[from] StoreError),
}

impl GroupError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Profile(error) => error.code(),
            Self::Codec(_) => "invalid_group",
            Self::Conflict => "conflict",
            Self::NotFound => "group_not_found",
            Self::Locked => "group_locked",
            Self::HotReload | Self::HotExport => "group_hot_reload",
            Self::LegacyHotMarker => "legacy_hot_marker",
            Self::UnsupportedActivation | Self::DisabledActivation => "group_activation",
            Self::InvalidName | Self::InvalidStrategy | Self::IntegerRange => "invalid_group",
            Self::NoBackup => "no_group_backup",
            Self::BackupIo(_) | Self::BackupFormat(_) | Self::BackupWrite(_) => "group_backup",
        }
    }
}

impl From<rusqlite::Error> for GroupError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Profile(error.into())
    }
}

pub struct RoutingGroups {
    folder: PathBuf,
    app_data: PathBuf,
}

struct GroupTable {
    columns: Vec<String>,
    rows: Vec<GroupRow>,
    revision: String,
    effective_active: Option<String>,
}

impl GroupTable {
    fn has(&self, column: &str) -> bool {
        self.columns
            .iter()
            .any(|actual| actual.eq_ignore_ascii_case(column))
    }

    fn row(&self, id: &str) -> Result<&GroupRow, GroupError> {
        self.rows
            .iter()
            .find(|row| row.id == id)
            .ok_or(GroupError::NotFound)
    }

    fn require_revision(&self, expected: &str) -> Result<(), GroupError> {
        if self.revision != expected {
            return Err(GroupError::Conflict);
        }
        Ok(())
    }

    fn activations(&self) -> Vec<(String, Option<i64>)> {
        self.rows
            .iter()
            .map(|row| (row.id.clone(), row.active))
            .collect()
    }
}

struct GroupRow {
    id: String,
    remarks: Option<String>,
    enabled: bool,
    locked: bool,
    sort: Option<i64>,
    active: Option<i64>,
    mapping: Option<String>,
    fields: GroupFields,
    hot: bool,
    hot_inline: Option<String>,
    fingerprint: String,
}

impl GroupRow {
    fn display_name(&self) -> &str {
        self.remarks
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("未命名路由组")
    }

    fn portable_rules(&self) -> Result<Vec<Box<serde_json::value::RawValue>>, GroupError> {
        let raw = if self.hot {
            self.hot_inline.as_deref().ok_or(GroupError::HotExport)?
        } else {
            self.fields.raw_rules()
        };
        let rules = parse_group_rules(raw)?;
        if contains_legacy_hot_marker(raw).map_err(ProfileError::from)? {
            return Err(GroupError::LegacyHotMarker);
        }
        Ok(rules)
    }

    fn editable(&self) -> Result<(), GroupError> {
        if self.locked {
            return Err(GroupError::Locked);
        }
        if self.hot {
            return Err(GroupError::HotReload);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GroupFields {
    rule_set: Option<String>,
    rule_count: Option<i64>,
    domain_strategy: Option<String>,
    domain_strategy4_singbox: Option<String>,
    url: Option<String>,
}

impl GroupFields {
    fn raw_rules(&self) -> &str {
        self.rule_set.as_deref().unwrap_or("[]")
    }

    fn write_fields(&self, table: &GroupTable) -> Vec<(&'static str, SqlValue)> {
        let mut fields = vec![
            ("RuleSet", self.rule_set.clone().into()),
            ("RuleNum", self.rule_count.into()),
        ];
        for (column, value) in OPTIONAL_WRITABLE.iter().zip([
            self.domain_strategy.as_ref(),
            self.domain_strategy4_singbox.as_ref(),
            self.url.as_ref(),
        ]) {
            if table.has(column) {
                fields.push((*column, value.cloned().into()));
            }
        }
        fields
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct GroupBackup {
    target_id: String,
    target_after: String,
    before_fields: Option<GroupFields>,
    activation: Option<ActivationBackup>,
    effective_active_after: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ActivationBackup {
    before: Vec<(String, Option<i64>)>,
    after: Vec<(String, Option<i64>)>,
    effective_active_before: Option<String>,
}

impl ActivationBackup {
    fn changed_flags(&self) -> impl Iterator<Item = (&str, Option<i64>, Option<i64>)> {
        self.before.iter().filter_map(|(id, before)| {
            let index = self
                .after
                .binary_search_by(|(other, _)| other.cmp(id))
                .ok()?;
            let after = self.after[index].1;
            (*before != after).then_some((id.as_str(), *before, after))
        })
    }

    fn can_restore(&self, table: &GroupTable) -> bool {
        let active_before_undo = self
            .after
            .iter()
            .filter_map(|(id, active)| (*active == Some(1)).then_some(id.as_str()));
        let current_active = table
            .rows
            .iter()
            .filter_map(|row| (row.active == Some(1)).then_some(row.id.as_str()));

        active_before_undo.eq(current_active)
            && self
                .effective_active_before
                .as_deref()
                .is_none_or(|id| table.row(id).is_ok())
            && self
                .changed_flags()
                .all(|(id, before, after)| match table.row(id) {
                    Ok(row) => row.active == after,
                    Err(_) => before != Some(1),
                })
    }
}

impl GroupBackup {
    fn restores_legacy_hot_marker(&self) -> bool {
        self.before_fields
            .as_ref()
            .is_some_and(|fields| contains_legacy_hot_marker(fields.raw_rules()).unwrap_or(false))
    }

    fn matches(&self, table: &GroupTable) -> bool {
        let activated_since_creation = self.before_fields.is_none()
            && table.effective_active.as_ref() == Some(&self.target_id)
            && self.effective_active_after.as_ref() != Some(&self.target_id);

        !activated_since_creation
            && table
                .row(&self.target_id)
                .is_ok_and(|row| row.fingerprint == self.target_after && row.editable().is_ok())
            && self
                .activation
                .as_ref()
                .is_none_or(|record| record.can_restore(table))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    committed: Option<GroupBackup>,
    pending: Option<PendingBackup>,
}

#[derive(Serialize, Deserialize)]
struct PendingBackup {
    token: Uuid,
    before_revision: String,
    after_revision: String,
    next: Option<GroupBackup>,
}

impl Journal {
    fn resolved(self, current_revision: &str) -> Option<GroupBackup> {
        match self.pending {
            Some(pending) if pending.after_revision == current_revision => pending.next,
            // External edits may make an interrupted operation's outcome unknowable.
            // A fresh import can safely replace the journal without offering an unsafe undo.
            Some(pending) if pending.before_revision != current_revision => None,
            _ => self.committed,
        }
    }
}

impl RoutingGroups {
    pub fn new(folder: PathBuf, app_data: PathBuf) -> Self {
        Self { folder, app_data }
    }

    pub fn list(&self) -> Result<GroupList, GroupError> {
        let installation = Installation::discover(&self.folder)?;
        let mut conn = installation.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let transaction = conn.transaction()?;
        let table = self.read_table(&installation, &transaction)?;
        let mut groups: Vec<_> = table.rows.iter().collect();
        groups.sort_by(|a, b| {
            a.sort
                .unwrap_or(0)
                .cmp(&b.sort.unwrap_or(0))
                .then_with(|| a.display_name().cmp(b.display_name()))
                .then_with(|| a.id.cmp(&b.id))
        });
        let groups = groups
            .into_iter()
            .map(|row| {
                let stats = row
                    .portable_rules()
                    .and_then(|rules| {
                        group_rule_stats(&rules)
                            .map(|stats| (rules.len(), stats))
                            .map_err(Into::into)
                    })
                    .or_else(|_| {
                        parse_group_rules(row.fields.raw_rules()).and_then(|rules| {
                            group_rule_stats(&rules).map(|stats| (rules.len(), stats))
                        })
                    });
                let (rule_count, stats) = stats.unwrap_or_else(|_| {
                    (
                        row.fields
                            .rule_count
                            .and_then(|count| usize::try_from(count).ok())
                            .unwrap_or_default(),
                        GroupRuleStats::default(),
                    )
                });
                RoutingGroupSummary {
                    id: row.id.clone(),
                    remarks: row.display_name().into(),
                    rule_count,
                    active: row.active == Some(1)
                        || table.effective_active.as_ref() == Some(&row.id),
                    locked: row.locked,
                    enabled: row.enabled,
                    hot_reload: row.hot,
                    stats,
                }
            })
            .collect();
        let undo_target = if installation.read_only {
            None
        } else {
            self.read_journal(&installation)
                .ok()
                .and_then(|journal| journal.resolved(&table.revision))
                .filter(|backup| backup.matches(&table) && !backup.restores_legacy_hot_marker())
                .and_then(|backup| table.row(&backup.target_id).ok())
                .map(|row| row.display_name().to_owned())
        };
        Ok(GroupList {
            groups,
            groups_revision: table.revision.clone(),
            supports_activation: table.has("IsActive"),
            can_write: !installation.read_only,
            can_undo: undo_target.is_some(),
            undo_target,
            folder: display_path(&installation.folder),
            database_path: display_path(&installation.database_path),
        })
    }

    pub fn export(
        &self,
        group_id: &str,
        format: GroupExportFormat,
        expected_revision: &str,
    ) -> Result<PreparedGroupExport, GroupError> {
        let installation = Installation::discover(&self.folder)?;
        let mut conn = installation.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let transaction = conn.transaction()?;
        let table = self.read_table(&installation, &transaction)?;
        table.require_revision(expected_revision)?;
        let row = table.row(group_id)?;
        let rules = row.portable_rules()?;
        let bytes = render_routing_group(
            format,
            row.display_name(),
            row.fields.domain_strategy.as_deref(),
            row.fields.domain_strategy4_singbox.as_deref(),
            row.fields.url.as_deref(),
            &rules,
        )?;
        Ok(PreparedGroupExport {
            file_name: group_export_file_name(row.display_name()),
            bytes,
            rule_count: rules.len(),
        })
    }

    pub fn import(
        &self,
        inspection: &GroupImportInspection,
        options: &GroupWriteOptions,
        expected_revision: &str,
    ) -> Result<GroupMutation, GroupError> {
        let installation = Installation::discover(&self.folder)?;
        let mut conn = open_for_write(&installation)?;
        let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = self.read_table(&installation, &transaction)?;
        before.require_revision(expected_revision)?;
        let committed = self.read_journal(&installation)?.resolved(&before.revision);
        if options.make_active && !before.has("IsActive") {
            return Err(GroupError::UnsupportedActivation);
        }
        let strategy = match inspection.format {
            GroupImportFormat::Native => {
                if let Some(strategy) = options.domain_strategy.as_deref()
                    && !["AsIs", "IPIfNonMatch", "IPOnDemand"].contains(&strategy)
                {
                    return Err(GroupError::InvalidStrategy);
                }
                options.domain_strategy.clone()
            }
            _ => inspection.domain_strategy.clone(),
        };

        let rules = serde_json::to_string(&inspection.rules)?;
        if contains_legacy_hot_marker(&rules).map_err(ProfileError::from)? {
            return Err(GroupError::LegacyHotMarker);
        }
        let count = i32::try_from(inspection.rules.len()).map_err(|_| GroupError::IntegerRange)?;
        let target = match options.mode {
            GroupImportMode::Create => None,
            GroupImportMode::Overwrite => {
                let row = before.row(options.target_id.as_deref().ok_or(GroupError::NotFound)?)?;
                row.editable()?;
                if options.make_active && !row.enabled {
                    return Err(GroupError::DisabledActivation);
                }
                Some(row)
            }
        };
        let previous = target.map(|row| &row.fields);
        let fields = GroupFields {
            rule_set: Some(rules),
            rule_count: Some(i64::from(count)),
            domain_strategy: strategy
                .or_else(|| previous.and_then(|fields| fields.domain_strategy.clone()))
                .or_else(|| target.is_none().then(|| "AsIs".to_string())),
            domain_strategy4_singbox: inspection
                .domain_strategy4_singbox
                .clone()
                .or_else(|| previous.and_then(|fields| fields.domain_strategy4_singbox.clone())),
            url: inspection
                .url
                .clone()
                .or_else(|| previous.and_then(|fields| fields.url.clone())),
        };

        let target_id = if let Some(target) = target {
            update_fields(&transaction, &target.id, fields.write_fields(&before))?;
            target.id.clone()
        } else {
            let remarks = options
                .remarks
                .as_deref()
                .or(inspection.remarks.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or(GroupError::InvalidName)?;
            insert_group(&transaction, &before, remarks, &fields)?
        };
        if options.make_active {
            transaction.execute(
                "UPDATE RoutingItem SET IsActive = 0 WHERE Id <> ?1 AND IsActive IS NOT 0",
                [&target_id],
            )?;
            transaction.execute(
                "UPDATE RoutingItem SET IsActive = 1 WHERE Id = ?1",
                [&target_id],
            )?;
        }

        let after = self.read_table(&installation, &transaction)?;
        let edited = after.row(&target_id)?;
        let affected_active = options.make_active
            || edited.active == Some(1)
            || before.effective_active.as_ref() == Some(&target_id)
            || after.effective_active.as_ref() == Some(&target_id);
        let changed = before.revision != after.revision;
        let result = GroupMutation {
            remarks: edited.display_name().to_owned(),
            changed,
            affected_active: changed && affected_active,
        };
        if !changed {
            transaction.rollback()?;
            return Ok(result);
        }
        let backup = GroupBackup {
            target_id,
            target_after: edited.fingerprint.clone(),
            before_fields: previous.cloned(),
            activation: options.make_active.then(|| ActivationBackup {
                before: before.activations(),
                after: after.activations(),
                effective_active_before: before.effective_active.clone(),
            }),
            effective_active_after: after.effective_active.clone(),
        };
        let token = self.stage_journal(&installation, committed, Some(backup), &before, &after)?;
        let outcome = transaction.commit();
        self.settle(&installation, &mut conn, token, outcome.is_ok());
        outcome?;
        Ok(result)
    }

    pub fn undo(&self, expected_revision: &str) -> Result<GroupMutation, GroupError> {
        let installation = Installation::discover(&self.folder)?;
        let mut conn = open_for_write(&installation)?;
        let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = self.read_table(&installation, &transaction)?;
        before.require_revision(expected_revision)?;
        let backup = self
            .read_journal(&installation)?
            .resolved(&before.revision)
            .ok_or(GroupError::NoBackup)?;
        let target = before
            .row(&backup.target_id)
            .map_err(|_| GroupError::Conflict)?;
        target.editable()?;
        if !backup.matches(&before) {
            return Err(GroupError::Conflict);
        }
        if backup.restores_legacy_hot_marker() {
            return Err(GroupError::LegacyHotMarker);
        }
        let remarks = target.display_name().to_owned();
        let affected_active = backup.activation.is_some()
            || target.active == Some(1)
            || before.effective_active.as_ref() == Some(&target.id);
        if let Some(fields) = &backup.before_fields {
            update_fields(&transaction, &target.id, fields.write_fields(&before))?;
        } else if transaction.execute("DELETE FROM RoutingItem WHERE Id = ?1", [&target.id])? != 1 {
            return Err(GroupError::Conflict);
        }
        if let Some(activation) = &backup.activation {
            for (id, active, _) in activation.changed_flags() {
                if transaction.execute(
                    "UPDATE RoutingItem SET IsActive = ?1 WHERE Id = ?2 AND IsActive IS NOT ?1",
                    params![active, id],
                )? > 1
                {
                    return Err(GroupError::Conflict);
                }
            }
        }
        let after = self.read_table(&installation, &transaction)?;
        let token = self.stage_journal(&installation, Some(backup), None, &before, &after)?;
        let outcome = transaction.commit();
        self.settle(&installation, &mut conn, token, outcome.is_ok());
        outcome?;
        Ok(GroupMutation {
            remarks,
            changed: true,
            affected_active,
        })
    }

    fn read_table(
        &self,
        installation: &Installation,
        conn: &Connection,
    ) -> Result<GroupTable, GroupError> {
        let columns = routing_columns(conn)?;
        let column = |name: &str| {
            columns
                .iter()
                .position(|actual| actual.eq_ignore_ascii_case(name))
        };
        if REQUIRED_COLUMNS.iter().any(|name| column(name).is_none()) {
            return Err(ProfileError::UnsupportedDatabase.into());
        }
        let mut stmt = conn.prepare("SELECT * FROM RoutingItem ORDER BY Id COLLATE BINARY")?;
        let rows = stmt.query_map([], |row| {
            Ok(GroupRow {
                id: row.get(column("Id").expect("required column"))?,
                remarks: optional(row, column("Remarks"))?,
                enabled: optional::<i64>(row, column("Enabled"))?.is_none_or(|item| item == 1),
                locked: optional::<i64>(row, column("Locked"))? == Some(1),
                sort: optional(row, column("Sort"))?,
                active: optional(row, column("IsActive"))?,
                mapping: optional(row, column("CustomRulesetPath4Singbox"))?,
                fields: GroupFields {
                    rule_set: optional(row, column("RuleSet"))?,
                    rule_count: optional(row, column("RuleNum"))?,
                    domain_strategy: optional(row, column("DomainStrategy"))?,
                    domain_strategy4_singbox: optional(row, column("DomainStrategy4Singbox"))?,
                    url: optional(row, column("Url"))?,
                },
                fingerprint: row_fingerprint(row, columns.len())?,
                hot: false,
                hot_inline: None,
            })
        })?;
        let profile = V2raynProfile::new(self.folder.clone(), self.app_data.clone());
        let mut rows = rows.collect::<Result<Vec<_>, _>>()?;
        for row in &mut rows {
            row.hot = profile.group_hot_managed(installation, &row.id, row.mapping.as_deref())?;
            if row.hot {
                row.hot_inline = profile
                    .inline_group_hot_rules(
                        installation,
                        &row.id,
                        row.fields.raw_rules(),
                        row.mapping.as_deref(),
                    )
                    .ok();
            }
        }
        let marked = rows.iter().filter(|row| row.active == Some(1));
        let effective_active = if marked.clone().count() > 1 {
            None
        } else if let Some(row) = marked.clone().next() {
            Some(row.id.clone())
        } else {
            // Older builds may keep the active group only in the separate GUI settings file.
            installation
                .legacy_active_id()
                .ok()
                .flatten()
                .filter(|id| rows.iter().any(|row| row.id == *id))
        };
        let mut digest = Sha256::new();
        hash_field(
            &mut digest,
            installation.database_path.as_os_str().as_encoded_bytes(),
        );
        for name in &columns {
            hash_field(&mut digest, name.as_bytes());
        }
        hash_field(
            &mut digest,
            effective_active.as_deref().unwrap_or_default().as_bytes(),
        );
        for row in &rows {
            hash_field(&mut digest, row.fingerprint.as_bytes());
            digest.update([u8::from(row.hot)]);
            hash_field(
                &mut digest,
                row.hot_inline.as_deref().unwrap_or_default().as_bytes(),
            );
        }
        let revision = format!("{:x}", digest.finalize());
        Ok(GroupTable {
            columns,
            rows,
            revision,
            effective_active,
        })
    }

    fn backup_path(&self, installation: &Installation) -> PathBuf {
        let path_digest = Sha256::digest(installation.database_path.as_os_str().as_encoded_bytes());
        self.app_data
            .join(BACKUP_DIR)
            .join(format!("{path_digest:x}.json"))
    }

    fn read_journal(&self, installation: &Installation) -> Result<Journal, GroupError> {
        match fs::read(self.backup_path(installation)) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Journal::default()),
            Err(error) => Err(GroupError::BackupIo(error)),
        }
    }

    fn write_journal(
        &self,
        installation: &Installation,
        journal: &Journal,
    ) -> Result<(), GroupError> {
        let path = self.backup_path(installation);
        let bytes = serde_json::to_vec(journal)?;
        persist(stage(&path, &bytes)?, &path, true)?;
        Ok(())
    }

    fn stage_journal(
        &self,
        installation: &Installation,
        committed: Option<GroupBackup>,
        next: Option<GroupBackup>,
        before: &GroupTable,
        after: &GroupTable,
    ) -> Result<Uuid, GroupError> {
        let token = Uuid::new_v4();
        // Write both outcomes before committing SQLite, so interruption or a failed
        // write cannot leave a live rule change without the corresponding rollback copy.
        self.write_journal(
            installation,
            &Journal {
                committed,
                pending: Some(PendingBackup {
                    token,
                    before_revision: before.revision.clone(),
                    after_revision: after.revision.clone(),
                    next,
                }),
            },
        )?;
        Ok(token)
    }

    fn settle(
        &self,
        installation: &Installation,
        conn: &mut Connection,
        token: Uuid,
        committed: bool,
    ) {
        // Serialize settlement with another import transaction. A pending record still
        // protects a successful import when this optional compaction cannot run.
        let Ok(_transaction) = conn.transaction_with_behavior(TransactionBehavior::Immediate)
        else {
            return;
        };
        if let Ok(Journal {
            pending: Some(pending),
            committed: previous,
        }) = self.read_journal(installation)
            && pending.token == token
        {
            let _ = self.write_journal(
                installation,
                &Journal {
                    committed: if committed { pending.next } else { previous },
                    pending: None,
                },
            );
        }
    }
}

fn open_for_write(installation: &Installation) -> Result<Connection, GroupError> {
    if installation.read_only {
        return Err(ProfileError::ReadOnly.into());
    }
    let conn = installation.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    if conn.is_readonly(MAIN_DB)? {
        return Err(ProfileError::ReadOnly.into());
    }
    Ok(conn)
}

fn optional<T: rusqlite::types::FromSql>(
    row: &Row<'_>,
    index: Option<usize>,
) -> rusqlite::Result<Option<T>> {
    index
        .map(|index| row.get(index))
        .transpose()
        .map(Option::flatten)
}

fn hash_field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

fn row_fingerprint(row: &Row<'_>, length: usize) -> rusqlite::Result<String> {
    let mut digest = Sha256::new();
    for index in 0..length {
        match row.get_ref(index)? {
            ValueRef::Null => digest.update([0]),
            ValueRef::Integer(value) => {
                digest.update([1]);
                digest.update(value.to_le_bytes());
            }
            ValueRef::Real(value) => {
                digest.update([2]);
                digest.update(value.to_bits().to_le_bytes());
            }
            ValueRef::Text(value) => {
                digest.update([3]);
                hash_field(&mut digest, value);
            }
            ValueRef::Blob(value) => {
                digest.update([4]);
                hash_field(&mut digest, value);
            }
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn insert_group(
    conn: &Connection,
    table: &GroupTable,
    remarks: &str,
    fields: &GroupFields,
) -> Result<String, GroupError> {
    let id = Uuid::new_v4().simple().to_string();
    let mut values = fields.write_fields(table);
    values.extend([
        ("Id", id.clone().into()),
        ("Remarks", remarks.to_owned().into()),
        ("Enabled", 1i64.into()),
        ("Locked", 0i64.into()),
    ]);
    if table.has("Sort") {
        let maximum = table
            .rows
            .iter()
            .filter_map(|row| row.sort)
            .max()
            .unwrap_or(-1);
        let sort = maximum
            .checked_add(1)
            .and_then(|next| i32::try_from(next).ok())
            .ok_or(GroupError::IntegerRange)?;
        values.push(("Sort", i64::from(sort).into()));
    }
    if table.has("IsActive") {
        values.push(("IsActive", 0i64.into()));
    }
    let names = values
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = vec!["?"; values.len()].join(", ");
    let changed = conn.execute(
        &format!("INSERT INTO RoutingItem ({names}) VALUES ({placeholders})"),
        params_from_iter(values.iter().map(|(_, value)| value)),
    )?;
    if changed != 1 {
        return Err(GroupError::Conflict);
    }
    Ok(id)
}

fn update_fields(
    conn: &Connection,
    id: &str,
    values: Vec<(&'static str, SqlValue)>,
) -> Result<(), GroupError> {
    let clauses = values
        .iter()
        .map(|(name, _)| format!("{name} = ?"))
        .collect::<Vec<_>>()
        .join(", ");
    let id = SqlValue::Text(id.to_owned());
    let count = conn.execute(
        &format!("UPDATE RoutingItem SET {clauses} WHERE Id = ?"),
        params_from_iter(
            values
                .iter()
                .map(|(_, value)| value)
                .chain(std::iter::once(&id)),
        ),
    )?;
    if count != 1 {
        return Err(GroupError::Conflict);
    }
    Ok(())
}

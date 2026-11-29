use gfw_list_manager::group_exchange::{GroupExportFormat, inspect_routing_group_bytes};
use gfw_list_manager::v2rayn_group::{
    GroupError, GroupImportMode, GroupWriteOptions, RoutingGroups,
};
use gfw_list_manager::v2rayn_rules::{TargetRuleRef, target_index_guard};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const GFW: &str = r#"[
    {"Id":"personal","Enabled":true,"OutboundTag":"proxy","Domain":["domain:personal.test"]},
    {"Id":"gfw","Enabled":true,"OutboundTag":"proxy","Domain":["geosite:gfw"]},
    {"Id":"block","Enabled":false,"OutboundTag":"block","Network":"tcp,udp","Port":"443"}
]"#;
const WHITELIST: &str = r#"[
    {"Id":"direct","Enabled":true,"OutboundTag":"direct","Ip":["geoip:cn"],"CustomField":{"flag":true}},
    {"Id":"proxy","Enabled":true,"OutboundTag":"proxy","Domain":["regexp:test"],"Process":["browser.exe"]}
]"#;
const NATIVE: &[u8] =
    br#"[{"OutboundTag":"block","Enabled":true,"Domain":["full:import.test"],"RuleType":0}]"#;

struct Fixture {
    root: TempDir,
    app_data: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::from_schema(
            "CREATE TABLE RoutingItem (
                Id TEXT PRIMARY KEY, Remarks TEXT, Url TEXT, RuleSet TEXT, RuleNum INTEGER,
                Enabled INTEGER, Locked INTEGER, CustomIcon TEXT, CustomRulesetPath4Singbox TEXT,
                DomainStrategy TEXT, DomainStrategy4Singbox TEXT, Sort INTEGER, IsActive INTEGER
            );",
        )
    }

    fn from_schema(schema: &str) -> Self {
        let root = tempdir().unwrap();
        fs::create_dir_all(root.path().join("guiConfigs")).unwrap();
        let app_data = root.path().join("app");
        fs::create_dir_all(&app_data).unwrap();
        let fixture = Self { root, app_data };
        fixture.connection().execute_batch(schema).unwrap();
        fixture
    }

    fn folder(&self) -> &Path {
        self.root.path()
    }

    fn connection(&self) -> Connection {
        Connection::open(self.folder().join("guiConfigs/guiNDB.db")).unwrap()
    }

    fn groups(&self) -> RoutingGroups {
        RoutingGroups::new(self.folder().to_owned(), self.app_data.clone())
    }

    fn add(&self, id: &str, name: &str, rules: &str, sort: i32, active: Option<i32>) {
        let count = serde_json::from_str::<Vec<Value>>(rules)
            .map_or(19, |rules| i32::try_from(rules.len()).unwrap());
        self.connection().execute(
            "INSERT INTO RoutingItem VALUES (?1,?2,?3,?4,?5,1,0,?6,?7,'IPOnDemand','prefer_ipv4',?8,?9)",
            params![id, name, r"C:\private\refresh.json", rules, count, r"C:\private\icon.png", r"C:\private\mapping.json", sort, active],
        ).unwrap();
    }

    fn snapshot(&self) -> Vec<Vec<rusqlite::types::Value>> {
        let conn = self.connection();
        let mut stmt = conn
            .prepare("SELECT * FROM RoutingItem ORDER BY Id")
            .unwrap();
        let len = stmt.column_count();
        stmt.query_map([], |row| (0..len).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    fn seed_legacy_hot(
        &self,
        id: &str,
        rules: &str,
        target: TargetRuleRef,
        layout: Option<Value>,
    ) -> PathBuf {
        let generation = uuid::Uuid::new_v4();
        let directory = self
            .app_data
            .join("v2rayn-hot-reload")
            .join(generation.simple().to_string());
        fs::create_dir_all(&directory).unwrap();
        let source = directory.join("personal-proxy.json");
        let mapping = directory.join("v2rayn-rulesets.json");
        fs::write(
            &mapping,
            json!([{
                "tag": "geosite-personal-proxy", "type": "local",
                "format": "source", "path": source
            }])
            .to_string(),
        )
        .unwrap();
        let guard = target_index_guard(rules, &target).unwrap();
        let count = serde_json::from_str::<Vec<Value>>(rules).unwrap().len();
        self.connection()
            .execute(
                "UPDATE RoutingItem SET RuleSet=?1, RuleNum=?2, CustomRulesetPath4Singbox=?3 WHERE Id=?4",
                params![rules, i64::try_from(count).unwrap(), mapping.to_str().unwrap(), id],
            )
            .unwrap();
        fs::write(
            self.app_data.join("v2rayn-folder.json"),
            json!({
                "folder": self.folder(),
                "targets": [{
                    "folder": self.folder(), "profile_id": id, "target_rule": target,
                    "index_guard": guard,
                    "hot_reload": {"generation": generation, "previous_mapping": null, "layout": layout}
                }]
            })
            .to_string(),
        )
        .unwrap();
        write_legacy_domains(&source, "original.example");
        source
    }
}

fn write_legacy_domains(path: &Path, host: &str) {
    fs::write(
        path,
        json!({"version":3,"rules":[{"domain":[host]}]}).to_string(),
    )
    .unwrap();
}

fn create(name: &str, make_active: bool) -> GroupWriteOptions {
    GroupWriteOptions {
        mode: GroupImportMode::Create,
        remarks: Some(name.into()),
        target_id: None,
        domain_strategy: None,
        make_active,
    }
}

fn overwrite(id: &str) -> GroupWriteOptions {
    GroupWriteOptions {
        mode: GroupImportMode::Overwrite,
        remarks: None,
        target_id: Some(id.into()),
        domain_strategy: None,
        make_active: false,
    }
}

#[test]
fn importing_shared_legacy_hot_marker_leaves_routes_untouched() {
    let fixture = Fixture::new();
    fixture.add("gfw", "GFW", GFW, 0, Some(1));
    let groups = fixture.groups();
    let before = fixture.snapshot();
    let revision = groups.list().unwrap().groups_revision;
    let inspection = inspect_routing_group_bytes(
        br#"[{"OutboundTag":"proxy","Domain":["geosite:PERSONAL-PROXY"]}]"#,
    )
    .unwrap();
    for options in [create("Legacy hot", true), overwrite("gfw")] {
        let error = groups.import(&inspection, &options, &revision).unwrap_err();
        assert_eq!(error.code(), "legacy_hot_marker");
        assert_eq!(fixture.snapshot(), before);
    }
}

#[test]
fn undo_cannot_reinstall_a_shared_legacy_hot_marker() {
    let fixture = Fixture::new();
    let old = r#"[{"OutboundTag":"proxy","Domain":["geosite:personal-proxy"]}]"#;
    fixture.add("legacy", "Legacy hot", old, 0, Some(1));
    let groups = fixture.groups();
    let current = groups.list().unwrap();
    let replacement = inspect_routing_group_bytes(NATIVE).unwrap();
    groups
        .import(&replacement, &overwrite("legacy"), &current.groups_revision)
        .unwrap();
    let fixed = fixture.snapshot();
    let current = groups.list().unwrap();
    assert!(!current.can_undo);
    let error = groups.undo(&current.groups_revision).unwrap_err();
    assert_eq!(error.code(), "legacy_hot_marker");
    assert_eq!(fixture.snapshot(), fixed);
}

#[test]
fn all_groups_are_listed_and_both_formats_keep_rule_fields() {
    let fixture = Fixture::new();
    fixture.add("gfw", "GFW名单代理", GFW, 2, Some(1));
    fixture.add("white", "A/B:C*", WHITELIST, 1, Some(0));
    fixture.add("bad", "破损规则", "{bad", 3, Some(0));
    fixture
        .connection()
        .execute(
            "UPDATE RoutingItem SET Enabled = 0, Locked = 1 WHERE Id = 'white'",
            [],
        )
        .unwrap();
    let original = fixture.snapshot();
    let manager = fixture.groups();
    let listed = manager.list().unwrap();
    assert_eq!(
        listed
            .groups
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["white", "gfw", "bad"]
    );
    let whitelist = &listed.groups[0];
    assert_eq!(whitelist.rule_count, 2);
    assert!(whitelist.locked);
    assert!(!whitelist.enabled);
    assert_eq!(whitelist.stats.direct, 1);
    assert_eq!(whitelist.stats.proxy, 1);
    assert_eq!(listed.groups[1].stats.disabled, 1);
    assert!(listed.groups[1].active);
    assert_eq!(listed.groups[2].rule_count, 19);
    assert!(
        manager
            .export("bad", GroupExportFormat::Native, &listed.groups_revision)
            .is_err()
    );

    let native = manager
        .export("white", GroupExportFormat::Native, &listed.groups_revision)
        .unwrap();
    assert!(native.file_name.ends_with(".json"));
    assert!(!native.file_name.contains(['/', ':', '*']));
    let rules: Value = serde_json::from_str(WHITELIST).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&native.bytes).unwrap(),
        rules
    );

    let package = manager
        .export("white", GroupExportFormat::Package, &listed.groups_revision)
        .unwrap();
    let text = String::from_utf8(package.bytes).unwrap();
    assert!(!text.contains("private"));
    assert!(!text.contains("CustomIcon"));
    assert!(!text.contains("CustomRulesetPath4Singbox"));
    let group = &serde_json::from_str::<Value>(&text).unwrap()["group"];
    assert_eq!(group["rules"], rules);
    assert_eq!(group["domainStrategy"], "IPOnDemand");
    assert_eq!(group["domainStrategy4Singbox"], "prefer_ipv4");
    assert!(group.get("id").is_none());
    assert!(group.get("enabled").is_none());
    assert_eq!(fixture.snapshot(), original);
}

#[test]
fn creating_and_undoing_restores_prior_active_flags_exactly() {
    let fixture = Fixture::new();
    fixture.add("gfw", "原活动组", GFW, 4, Some(1));
    fixture.add("white", "无活动标记", WHITELIST, 9, None);
    let original = fixture.snapshot();
    let manager = fixture.groups();
    let listed = manager.list().unwrap();
    let incoming = inspect_routing_group_bytes(NATIVE).unwrap();
    let result = manager
        .import(
            &incoming,
            &create("测试导入", true),
            &listed.groups_revision,
        )
        .unwrap();
    assert!(result.affected_active);
    assert_eq!(result.remarks, "测试导入");
    let conn = fixture.connection();
    let (id, sort, rule_count, enabled, locked, strategy): (String, i32, i32, i32, i32, String) = conn.query_row(
        "SELECT Id, Sort, RuleNum, Enabled, Locked, DomainStrategy FROM RoutingItem WHERE IsActive=1",
        [],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    ).unwrap();
    assert!(id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(
        (sort, rule_count, enabled, locked, strategy.as_str()),
        (10, 1, 1, 0, "AsIs")
    );
    let after = manager.list().unwrap();
    assert!(after.can_undo);
    assert!(
        manager
            .undo(&after.groups_revision)
            .unwrap()
            .affected_active
    );
    assert_eq!(fixture.snapshot(), original);
    assert!(!manager.list().unwrap().can_undo);
}

#[test]
fn overwriting_restores_exact_fields_on_undo_and_keeps_other_rows() {
    let fixture = Fixture::new();
    fixture.add("gfw", "原活动组", GFW, 4, Some(1));
    fixture.add("white", "未锁定白名单", WHITELIST, 9, Some(0));
    let original = fixture.snapshot();
    let manager = fixture.groups();
    let listed = manager.list().unwrap();
    let incoming = inspect_routing_group_bytes(&serde_json::to_vec(&json!({
        "format":"gfw-list-manager-routing-group", "schemaVersion":1, "group":{
            "remarks":"新名称","rules":[{"OutboundTag":"block","Domain":["geosite:ads"]}],
            "domainStrategy":"AsIs","domainStrategy4Singbox":"ipv4_only","url":"https://example.org/rules.json"
        }
    })).unwrap()).unwrap();
    let result = manager
        .import(&incoming, &overwrite("white"), &listed.groups_revision)
        .unwrap();
    assert!(!result.affected_active);
    assert_eq!(result.remarks, "未锁定白名单");
    let changed = fixture.snapshot();
    assert_eq!(changed[0], original[0]);
    for field in [0, 1, 5, 6, 7, 8, 11, 12] {
        assert_eq!(changed[1][field], original[1][field]);
    }
    assert_eq!(
        changed[1][2],
        rusqlite::types::Value::Text("https://example.org/rules.json".into())
    );
    let after = manager.list().unwrap();
    assert!(after.can_undo);
    manager.undo(&after.groups_revision).unwrap();
    assert_eq!(fixture.snapshot(), original);
}

#[test]
fn list_and_export_inlines_inactive_hot_group_and_protects_overwrites() {
    let fixture = Fixture::new();
    fixture.add("gfw", "热重载", GFW, 0, Some(1));
    fixture.add("white", "锁定", WHITELIST, 2, Some(0));
    fixture
        .connection()
        .execute("UPDATE RoutingItem SET Locked = 1 WHERE Id = 'white'", [])
        .unwrap();
    let source = fixture.seed_legacy_hot(
        "gfw",
        &GFW.replace("domain:personal.test", "geosite:personal-proxy"),
        TargetRuleRef::ById("personal".into()),
        None,
    );
    let manager = fixture.groups();
    let first_catalog = manager.list().unwrap();
    write_legacy_domains(&source, "portable.example");
    assert!(matches!(
        manager.export(
            "gfw",
            GroupExportFormat::Package,
            &first_catalog.groups_revision
        ),
        Err(GroupError::Conflict)
    ));
    fixture
        .connection()
        .execute("UPDATE RoutingItem SET IsActive = (Id = 'white')", [])
        .unwrap();
    let original = fixture.snapshot();
    let listed = manager.list().unwrap();
    assert!(listed.groups[0].hot_reload);
    assert!(!listed.groups[0].active);
    assert_eq!(listed.groups[0].rule_count, 3);
    assert_eq!(listed.groups[0].stats.proxy, 2);
    let ready = manager
        .export("gfw", GroupExportFormat::Package, &listed.groups_revision)
        .unwrap();
    let text = String::from_utf8(ready.bytes).unwrap();
    assert!(text.contains("full:portable.example"));
    assert!(!text.contains("geosite:personal-proxy"));
    assert!(!text.contains("v2rayn-hot-reload"));
    let incoming = inspect_routing_group_bytes(NATIVE).unwrap();
    assert!(matches!(
        manager.import(&incoming, &overwrite("gfw"), &listed.groups_revision),
        Err(GroupError::HotReload)
    ));
    assert!(matches!(
        manager.import(&incoming, &overwrite("white"), &listed.groups_revision),
        Err(GroupError::Locked)
    ));
    assert_eq!(fixture.snapshot(), original);
}

#[test]
fn stale_and_cross_installation_revisions_and_externally_touched_targets_are_rejected() {
    let fixture = Fixture::new();
    let other = Fixture::new();
    for db in [&fixture, &other] {
        db.add("gfw", "当前", GFW, 1, Some(1));
    }
    let manager = fixture.groups();
    let listed = manager.list().unwrap();
    let incoming = inspect_routing_group_bytes(NATIVE).unwrap();
    assert!(matches!(
        other
            .groups()
            .import(&incoming, &create("新增", false), &listed.groups_revision),
        Err(GroupError::Conflict)
    ));
    fixture
        .connection()
        .execute(
            "UPDATE RoutingItem SET CustomIcon = 'changed' WHERE Id = 'gfw'",
            [],
        )
        .unwrap();
    assert!(matches!(
        manager.import(&incoming, &overwrite("gfw"), &listed.groups_revision),
        Err(GroupError::Conflict)
    ));
    let fresh = manager.list().unwrap();
    manager
        .import(&incoming, &overwrite("gfw"), &fresh.groups_revision)
        .unwrap();
    fixture
        .connection()
        .execute(
            "UPDATE RoutingItem SET Remarks = '用户改名' WHERE Id = 'gfw'",
            [],
        )
        .unwrap();
    let after = manager.list().unwrap();
    assert!(!after.can_undo);
    assert!(matches!(
        manager.undo(&after.groups_revision),
        Err(GroupError::Conflict)
    ));
}

#[test]
fn legacy_database_with_no_optional_columns_supports_create_export_and_undo() {
    let fixture = Fixture::from_schema(
        "CREATE TABLE RoutingItem(
            Id TEXT PRIMARY KEY, Remarks TEXT, RuleSet TEXT, RuleNum INTEGER, Enabled INTEGER, Locked INTEGER
        )",
    );
    let manager = fixture.groups();
    let listed = manager.list().unwrap();
    assert!(!listed.supports_activation);
    let incoming = inspect_routing_group_bytes(NATIVE).unwrap();
    assert!(matches!(
        manager.import(&incoming, &create("新增", true), &listed.groups_revision),
        Err(GroupError::UnsupportedActivation)
    ));
    manager
        .import(&incoming, &create("新增", false), &listed.groups_revision)
        .unwrap();
    let after = manager.list().unwrap();
    assert_eq!(after.groups.len(), 1);
    assert!(!after.groups[0].active);
    assert!(
        !manager
            .export(
                &after.groups[0].id,
                GroupExportFormat::Native,
                &after.groups_revision
            )
            .unwrap()
            .bytes
            .is_empty()
    );
    manager.undo(&after.groups_revision).unwrap();
    assert!(manager.list().unwrap().groups.is_empty());
}

#[test]
fn a_backup_write_failure_rolls_back_all_group_changes() {
    let fixture = Fixture::new();
    fixture.add("gfw", "当前", GFW, 1, Some(1));
    let before = fixture.snapshot();
    fs::write(fixture.app_data.join("v2rayn-group-backups"), b"obstructed").unwrap();
    let manager = fixture.groups();
    let listed = manager.list().unwrap();
    let incoming = inspect_routing_group_bytes(NATIVE).unwrap();
    assert!(
        manager
            .import(
                &incoming,
                &create("不能保存", true),
                &listed.groups_revision
            )
            .is_err()
    );
    assert_eq!(fixture.snapshot(), before);
}

#[test]
fn idless_hot_target_exports_reproducibly_without_synthesizing_rule_ids() {
    let fixture = Fixture::new();
    fixture.add(
        "gfw",
        "热重载",
        r#"[{"OutboundTag":"proxy","Domain":["regexp:legacy"]},{"Id":"anchor","OutboundTag":"proxy","Domain":["geosite:gfw"]}]"#,
        0,
        Some(1),
    );
    let source = fixture.seed_legacy_hot(
        "gfw",
        r#"[
            {"OutboundTag":"proxy","Domain":["regexp:legacy"]},
            {"Id":"marker","Enabled":true,"Type":"field","OutboundTag":"proxy","Domain":["geosite:personal-proxy"]},
            {"Id":"anchor","OutboundTag":"proxy","Domain":["geosite:gfw"]}
        ]"#,
        TargetRuleRef::ByIndex(0),
        Some(json!({"marker_id":"marker","domain_index":1})),
    );
    write_legacy_domains(&source, "portable.example");
    let groups = fixture.groups();
    let listed = groups.list().unwrap();
    let first = groups
        .export("gfw", GroupExportFormat::Native, &listed.groups_revision)
        .unwrap();
    let second = groups
        .export("gfw", GroupExportFormat::Native, &listed.groups_revision)
        .unwrap();
    assert_eq!(first.bytes, second.bytes);
    let rules: Value = serde_json::from_slice(&first.bytes).unwrap();
    assert!(rules[0].get("Id").is_none());
    assert_eq!(
        rules[0]["Domain"],
        json!(["regexp:legacy", "full:portable.example"])
    );
}

#[test]
fn failed_sqlite_commit_keeps_prior_undo_after_unrelated_edit() {
    let fixture = Fixture::new();
    fixture.add("gfw", "原活动组", GFW, 1, Some(1));
    let manager = fixture.groups();
    let incoming = inspect_routing_group_bytes(NATIVE).unwrap();
    let before = manager.list().unwrap();
    manager
        .import(
            &incoming,
            &create("第一次备份", false),
            &before.groups_revision,
        )
        .unwrap();
    let once = manager.list().unwrap();
    let reader = fixture.connection();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader
        .query_row("SELECT count(*) FROM RoutingItem", [], |row| row.get(0))
        .unwrap();
    let result = manager.import(&incoming, &create("写入失败", true), &once.groups_revision);
    assert!(result.is_err());
    reader.execute_batch("ROLLBACK").unwrap();
    fixture
        .connection()
        .execute(
            "UPDATE RoutingItem SET CustomIcon='outside change' WHERE Id='gfw'",
            [],
        )
        .unwrap();
    let latest = manager.list().unwrap();
    assert!(latest.can_undo);
    manager.undo(&latest.groups_revision).unwrap();
    assert_eq!(manager.list().unwrap().groups.len(), 1);
    let local_icon: String = fixture
        .connection()
        .query_row(
            "SELECT CustomIcon FROM RoutingItem WHERE Id='gfw'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(local_icon, "outside change");
}

#[test]
fn a_fresh_import_recovers_from_an_unidentified_interrupted_journal() {
    let fixture = Fixture::new();
    fixture.add("gfw", "原活动组", GFW, 1, Some(1));
    let manager = fixture.groups();
    let incoming = inspect_routing_group_bytes(NATIVE).unwrap();
    let before = manager.list().unwrap();
    manager
        .import(
            &incoming,
            &create("第一次备份", false),
            &before.groups_revision,
        )
        .unwrap();
    let path = fs::read_dir(fixture.app_data.join("v2rayn-group-backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut journal: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    journal["pending"] = json!({
        "token": uuid::Uuid::new_v4(),
        "before_revision": "unknown-before",
        "after_revision": "unknown-after",
        "next": null
    });
    fs::write(path, serde_json::to_vec(&journal).unwrap()).unwrap();

    let latest = manager.list().unwrap();
    assert!(!latest.can_undo);
    assert!(matches!(
        manager.undo(&latest.groups_revision),
        Err(GroupError::NoBackup)
    ));
    manager
        .import(
            &incoming,
            &create("可撤销的新导入", false),
            &latest.groups_revision,
        )
        .unwrap();
    let next = manager.list().unwrap();
    assert!(next.can_undo);
    assert_eq!(
        manager.undo(&next.groups_revision).unwrap().remarks,
        "可撤销的新导入"
    );
}

#[test]
fn activation_undo_keeps_external_changes_to_unrelated_inactive_groups() {
    let fixture = Fixture::new();
    fixture.add("gfw", "原活动组", GFW, 4, Some(1));
    fixture.add(
        "built-in",
        "随后被 v2rayN 清理的内置组",
        WHITELIST,
        9,
        Some(0),
    );
    let manager = fixture.groups();
    let before = manager.list().unwrap();
    let incoming = inspect_routing_group_bytes(NATIVE).unwrap();
    manager
        .import(
            &incoming,
            &create("测试导入", true),
            &before.groups_revision,
        )
        .unwrap();
    fixture
        .connection()
        .execute("DELETE FROM RoutingItem WHERE Id='built-in'", [])
        .unwrap();
    fixture.add("separate", "稍后增加的组", WHITELIST, 11, Some(0));
    let after = manager.list().unwrap();
    assert!(after.can_undo);
    manager.undo(&after.groups_revision).unwrap();

    let current = manager.list().unwrap();
    assert_eq!(
        current
            .groups
            .iter()
            .map(|g| (&*g.id, g.active))
            .collect::<Vec<_>>(),
        [("gfw", true), ("separate", false)]
    );
}

#[test]
fn identical_overwrite_reports_no_change_and_keeps_the_actual_undo_target() {
    let fixture = Fixture::new();
    fixture.add(
        "existing",
        "Already there",
        std::str::from_utf8(NATIVE).unwrap(),
        1,
        Some(1),
    );
    let original = fixture.snapshot();
    let groups = fixture.groups();
    let native = inspect_routing_group_bytes(NATIVE).unwrap();
    let first = groups.list().unwrap();
    let created = groups
        .import(
            &native,
            &create("First real import", false),
            &first.groups_revision,
        )
        .unwrap();
    assert!(created.changed);

    let current = groups.list().unwrap();
    let identical = groups
        .import(&native, &overwrite("existing"), &current.groups_revision)
        .unwrap();
    assert!(!identical.changed);
    assert!(!identical.affected_active);
    let after = groups.list().unwrap();
    assert_eq!(after.groups_revision, current.groups_revision);
    assert_eq!(after.undo_target.as_deref(), Some("First real import"));
    groups.undo(&after.groups_revision).unwrap();
    assert_eq!(fixture.snapshot(), original);
}

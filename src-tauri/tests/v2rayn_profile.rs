use gfw_list_manager::domain::{Entry, MatchKind, PreviewOptions, preview_inputs};
use gfw_list_manager::exchange::{ExportFormat, inspect_import_bytes, render_export};
use gfw_list_manager::v2rayn_profile::{ProfileError, RuntimeStatus, SyncMode, V2raynProfile};
use gfw_list_manager::v2rayn_rules::{GfwPosition, TargetRuleRef};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use tempfile::{TempDir, tempdir};

const ORIGINAL: &str = r#"[{"Id":"personal","OutboundTag":"proxy","Domain":["full:old.example"]},{"Id":"builtin","OutboundTag":"proxy","Domain":["geosite:gfw"]},{"OutboundTag":"direct","Port":"0-65535"}]"#;
const OTHER: &str = r#"[{"OutboundTag":"direct","Port":"0-65535"}]"#;
const MULTIPLE: &str = r#"[{"Id":"first","OutboundTag":"proxy","Remarks":"First","Domain":["full:one.example","regexp:^first"]},{"Id":"builtin","OutboundTag":"proxy","Domain":["geosite:gfw"]},{"Id":"second","OutboundTag":"proxy","Remarks":"Second","Domain":["domain:two.example"]}]"#;
const IDLESS: &str = r#"[{"OutboundTag":"proxy","Domain":["full:old.example"]},{"OutboundTag":"proxy","Domain":["geosite:gfw"]},{"OutboundTag":"proxy","Domain":["domain:two.example"]}]"#;
const UNIQUE_IDLESS: &str = r#"[{"OutboundTag":"proxy","Domain":["full:old.example"]},{"OutboundTag":"proxy","Domain":["geosite:gfw"]}]"#;
const ANCHOR_ONLY: &str = r#"[{"Id":"builtin","OutboundTag":"proxy","Domain":["geosite:gfw"]}]"#;

struct Installation {
    temp: TempDir,
    connection: Connection,
}

impl Installation {
    fn new() -> Self {
        let temp = tempdir().unwrap();
        let configs = temp.path().join("guiConfigs");
        fs::create_dir(&configs).unwrap();
        let connection = Connection::open(configs.join("guiNDB.db")).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE RoutingItem (
                    Id TEXT PRIMARY KEY, Remarks TEXT, RuleSet TEXT, RuleNum INTEGER,
                    Enabled INTEGER, Locked INTEGER, Sort INTEGER, IsActive INTEGER,
                    CustomRulesetPath4Singbox TEXT, DomainStrategy TEXT
                );
                CREATE TABLE Unrelated (data TEXT);
                INSERT INTO Unrelated VALUES ('independent setting');",
            )
            .unwrap();
        Self { temp, connection }
    }

    fn insert(&self, id: &str, rules: &str, active: bool, locked: bool) {
        let rows: Vec<Value> = serde_json::from_str(rules).unwrap();
        let count = i64::try_from(rows.len()).unwrap();
        self.connection
            .execute(
                "INSERT INTO RoutingItem VALUES (?1, ?1, ?2, ?3, 1, ?4, 0, ?5, '', 'AsIs')",
                params![id, rules, count, locked, active],
            )
            .unwrap();
    }

    fn manager(&self) -> V2raynProfile {
        V2raynProfile::new(
            self.temp.path().to_owned(),
            self.temp.path().join("app-data"),
        )
    }

    fn database(&self) -> PathBuf {
        self.temp.path().join("guiConfigs/guiNDB.db")
    }

    fn stored_rules(&self, id: &str) -> (String, i64) {
        self.connection
            .query_row(
                "SELECT RuleSet, RuleNum FROM RoutingItem WHERE Id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }

    fn replace_rules(&self, id: &str, rules: &[Value]) {
        self.connection
            .execute(
                "UPDATE RoutingItem SET RuleSet = ?1, RuleNum = ?2 WHERE Id = ?3",
                params![
                    serde_json::to_string(rules).unwrap(),
                    i64::try_from(rules.len()).unwrap(),
                    id
                ],
            )
            .unwrap();
    }
}

fn entry(host: &str) -> Entry {
    Entry {
        host: host.to_owned(),
        match_kind: MatchKind::Exact,
    }
}

#[test]
fn active_gfw_is_preferred_to_an_inactive_gfw_and_legacy_setting() {
    let installation = Installation::new();
    installation.insert("inactive", ORIGINAL, false, false);
    installation.insert("active", ORIGINAL, true, false);
    fs::write(
        installation.temp.path().join("guiConfigs/guiNConfig.json"),
        r#"{"RoutingBasicItem":{"RoutingIndexId":"inactive"}}"#,
    )
    .unwrap();

    let snapshot = installation.manager().load().unwrap();
    assert_eq!(snapshot.connection.profile_id, "active");
    assert_eq!(snapshot.entries, vec![entry("old.example")]);
    assert_eq!(
        snapshot.connection.runtime_status,
        RuntimeStatus::Unverified
    );
    assert!(snapshot.connection.can_write);
}

#[test]
fn no_active_flag_uses_legacy_selection() {
    let installation = Installation::new();
    installation.insert("first", ORIGINAL, false, false);
    installation.insert("legacy", ORIGINAL, false, false);
    fs::write(
        installation.temp.path().join("guiConfigs/guiNConfig.json"),
        "\u{feff}{\"routingBasicItem\":{\"routingIndexId\":\"legacy\"}}",
    )
    .unwrap();

    let snapshot = installation.manager().load().unwrap();
    assert_eq!(snapshot.connection.profile_id, "legacy");
    assert!(snapshot.connection.active);
}

#[test]
fn inactive_gfw_requires_a_unique_candidate() {
    let installation = Installation::new();
    installation.insert("active-other", OTHER, true, false);
    installation.insert("first-gfw", ORIGINAL, false, false);
    let manager = installation.manager();
    let snapshot = manager.load().unwrap();
    assert_eq!(snapshot.connection.profile_id, "first-gfw");
    assert!(!snapshot.connection.active);
    assert_eq!(snapshot.connection.runtime_status, RuntimeStatus::Inactive);

    installation.insert("second-gfw", ORIGINAL, false, false);
    assert_eq!(manager.load().unwrap_err().code(), "ambiguous_profile");
}

#[test]
fn ambiguous_activity_and_missing_database_are_rejected() {
    let installation = Installation::new();
    installation.insert("active-other", OTHER, true, false);
    installation.insert("active-gfw", ORIGINAL, true, false);
    assert_eq!(
        installation.manager().load().unwrap_err().code(),
        "ambiguous_profile"
    );

    let empty = tempdir().unwrap();
    fs::create_dir(empty.path().join("guiConfigs")).unwrap();
    let missing_manager = V2raynProfile::new(empty.path().to_owned(), empty.path().join("app"));
    assert_eq!(missing_manager.load().unwrap_err().code(), "needs_v2rayn");
    assert_eq!(
        missing_manager.apply(&[], "missing").unwrap_err().code(),
        "needs_v2rayn"
    );
    assert!(!empty.path().join("guiConfigs/guiNDB.db").exists());
}

#[test]
fn apply_and_restore_update_only_the_matching_profiles_rule_columns() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    installation.insert("other", OTHER, false, false);
    fs::create_dir(installation.temp.path().join("binConfigs")).unwrap();
    let generated = installation.temp.path().join("binConfigs/config.json");
    fs::write(&generated, "runtime sentinel").unwrap();
    let manager = installation.manager();
    let before = manager.load().unwrap();
    assert!(!before.can_restore);
    let desired = vec![entry("new.example")];

    let saved = manager.apply(&desired, &before.revision).unwrap();
    assert_eq!(saved.entries, desired);
    assert_eq!(saved.connection.runtime_status, RuntimeStatus::Unverified);
    assert!(saved.can_restore);
    let reopened = installation.manager().load().unwrap();
    assert_eq!(reopened.revision, saved.revision);
    assert_eq!(reopened.entries, desired);
    assert_eq!(
        reopened.connection.runtime_status,
        RuntimeStatus::Unverified
    );
    let (raw, count) = installation.stored_rules("active");
    let rules: Vec<Value> = serde_json::from_str(&raw).unwrap();
    let original: Vec<Value> = serde_json::from_str(ORIGINAL).unwrap();
    assert_eq!(count, 3);
    assert_eq!(rules[0]["Id"], "personal");
    assert_eq!(rules[0]["Domain"], json!(["full:new.example"]));
    assert_eq!(rules[1..], original[1..]);

    installation
        .connection
        .execute(
            "UPDATE RoutingItem SET DomainStrategy = 'IPOnDemand' WHERE Id = 'active'",
            [],
        )
        .unwrap();
    installation
        .connection
        .execute("UPDATE Unrelated SET data = 'external update'", [])
        .unwrap();
    let restored = installation.manager().restore(&saved.revision).unwrap();
    assert_eq!(restored.entries, before.entries);
    assert_eq!(
        restored.connection.runtime_status,
        RuntimeStatus::Unverified
    );
    assert_eq!(
        installation.stored_rules("active"),
        (ORIGINAL.to_owned(), 3)
    );
    assert_eq!(installation.stored_rules("other"), (OTHER.to_owned(), 1));
    assert_eq!(
        installation
            .connection
            .query_row(
                "SELECT DomainStrategy FROM RoutingItem WHERE Id = 'active'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "IPOnDemand"
    );
    assert_eq!(
        installation
            .connection
            .query_row("SELECT data FROM Unrelated", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "external update"
    );
    assert_eq!(fs::read_to_string(generated).unwrap(), "runtime sentinel");
}

#[test]
fn external_edits_and_cross_installation_revisions_cannot_be_overwritten() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    let manager = installation.manager();
    let version = manager.load().unwrap().revision;
    let second = Installation::new();
    second.insert("active", ORIGINAL, true, false);
    assert_eq!(
        second.manager().apply(&[], &version).unwrap_err().code(),
        "conflict"
    );
    assert_eq!(second.stored_rules("active"), (ORIGINAL.to_owned(), 3));

    installation
        .connection
        .execute(
            "UPDATE RoutingItem SET RuleNum = 12 WHERE Id = 'active'",
            [],
        )
        .unwrap();
    assert_eq!(manager.apply(&[], &version).unwrap_err().code(), "conflict");
    let current = manager.load().unwrap();
    let saved = manager.apply(&[], &current.revision).unwrap();
    installation
        .connection
        .execute(
            "UPDATE RoutingItem SET RuleSet = ?1 WHERE Id = 'active'",
            [ORIGINAL],
        )
        .unwrap();
    assert_eq!(
        manager.restore(&saved.revision).unwrap_err().code(),
        "conflict"
    );
}

#[test]
fn locked_profile_and_busy_database_preserve_the_initial_rules() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, true);
    let manager = installation.manager();
    let locked = manager.load().unwrap();
    assert!(!locked.connection.can_write);
    assert_eq!(
        manager.apply(&[], &locked.revision).unwrap_err().code(),
        "readonly"
    );

    installation
        .connection
        .execute("UPDATE RoutingItem SET Locked = 0", [])
        .unwrap();
    let unlocked = manager.load().unwrap();
    assert_ne!(unlocked.revision, locked.revision);
    let second_handle = Connection::open(installation.database()).unwrap();
    second_handle.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(
        manager.apply(&[], &unlocked.revision).unwrap_err().code(),
        "busy"
    );
    second_handle.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        installation.stored_rules("active"),
        (ORIGINAL.to_owned(), 3)
    );
}

#[test]
fn a_backup_write_failure_rolls_back_the_database_update() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    let manager = installation.manager();
    let original = manager.load().unwrap();
    let app_data = installation.temp.path().join("app-data");
    fs::create_dir_all(&app_data).unwrap();
    fs::write(app_data.join("v2rayn-profile-backups"), "blocked").unwrap();

    assert_eq!(
        manager.apply(&[], &original.revision).unwrap_err().code(),
        "io"
    );
    assert_eq!(
        installation.stored_rules("active"),
        (ORIGINAL.to_owned(), 3)
    );
    assert_eq!(manager.load().unwrap().revision, original.revision);
}

#[test]
fn multiple_personal_rules_require_selection_before_writing() {
    let installation = Installation::new();
    installation.insert("active", MULTIPLE, true, false);
    let manager = installation.manager();
    let snapshot = manager.load().unwrap();

    assert!(snapshot.entries.is_empty());
    assert!(!snapshot.connection.can_write);
    assert!(snapshot.connection.needs_target_selection);
    assert!(snapshot.connection.target_rule.is_none());
    assert_eq!(snapshot.connection.candidates.len(), 3);
    assert_eq!(
        manager
            .apply(&[entry("new.example")], &snapshot.revision)
            .unwrap_err()
            .code(),
        "needs_target_selection"
    );
    assert_eq!(installation.stored_rules("active"), (MULTIPLE.into(), 3));
}

#[test]
fn selection_persists_and_invalidates_revisions_for_other_targets() {
    let installation = Installation::new();
    installation.insert("active", MULTIPLE, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();

    let first = manager
        .select_target(&TargetRuleRef::ById("first".into()), &initial.revision)
        .unwrap();
    assert_eq!(first.entries, vec![entry("one.example")]);
    assert_eq!(first.connection.target_rule_index, Some(0));
    assert_eq!(first.connection.target_rule_label.as_deref(), Some("First"));
    assert_eq!(
        first.connection.target_rule_position,
        Some(GfwPosition::Before)
    );
    assert!(first.connection.can_write);
    assert_eq!(first.connection.preserved_pattern_count, 1);

    let second = manager
        .select_target(&TargetRuleRef::ById("second".into()), &first.revision)
        .unwrap();
    assert_eq!(second.connection.target_rule_index, Some(2));
    assert_eq!(
        second.connection.target_rule_position,
        Some(GfwPosition::After)
    );
    assert_ne!(first.revision, second.revision);
    assert_eq!(
        installation.manager().load().unwrap().revision,
        second.revision
    );
    assert_eq!(
        manager
            .apply(&first.entries, &first.revision)
            .unwrap_err()
            .code(),
        "conflict"
    );
    assert_eq!(
        manager
            .list_other_imports(&first.revision)
            .unwrap_err()
            .code(),
        "conflict"
    );
    assert_eq!(installation.stored_rules("active"), (MULTIPLE.into(), 3));
}

#[test]
fn an_automatically_selected_rule_stays_bound_after_another_is_added() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    let manager = installation.manager();
    let selected = manager.load().unwrap();
    assert_eq!(installation.stored_rules("active"), (ORIGINAL.into(), 3));
    let mut rows: Vec<Value> = serde_json::from_str(ORIGINAL).unwrap();
    rows.push(json!({"Id": "second", "OutboundTag": "proxy", "Domain": ["full:two.example"]}));
    installation.replace_rules("active", &rows);

    let reloaded = installation.manager().load().unwrap();
    assert_eq!(
        reloaded.connection.target_rule,
        selected.connection.target_rule
    );
    assert_eq!(reloaded.entries, vec![entry("old.example")]);
    assert!(!reloaded.connection.needs_target_selection);
    assert_ne!(reloaded.revision, selected.revision);
}

#[test]
fn copy_import_keeps_source_and_changes_only_selected_domains() {
    let installation = Installation::new();
    installation.insert("active", MULTIPLE, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    let selected = manager
        .select_target(&TargetRuleRef::ById("first".into()), &initial.revision)
        .unwrap();
    assert_eq!(selected.connection.other_importable_count, 1);
    let imports = manager.list_other_imports(&selected.revision).unwrap();
    assert_eq!(imports.len(), 1);
    assert_eq!(imports[0].index, 2);
    let mut desired = imports[0].entries.clone();
    desired.push(Entry {
        host: "one.example".into(),
        match_kind: MatchKind::Suffix,
    });

    let applied = manager.apply(&desired, &selected.revision).unwrap();
    let (raw, count) = installation.stored_rules("active");
    let rows: Vec<Value> = serde_json::from_str(&raw).unwrap();
    let mut expected: Vec<Value> = serde_json::from_str(MULTIPLE).unwrap();
    expected[0]["Domain"] = json!(["domain:one.example", "regexp:^first", "domain:two.example"]);
    assert_eq!(count, 3);
    assert_eq!(rows, expected);
    assert_eq!(applied.connection.other_importable_count, 1);
    assert!(applied.can_restore);

    let switched = manager
        .select_target(&TargetRuleRef::ById("second".into()), &applied.revision)
        .unwrap();
    assert!(!switched.can_restore);
    assert_eq!(
        manager.restore(&switched.revision).unwrap_err().code(),
        "no_backup"
    );
}

#[test]
fn deleted_binding_is_cleared_and_old_draft_conflicts() {
    let installation = Installation::new();
    installation.insert("active", MULTIPLE, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    let selected = manager
        .select_target(&TargetRuleRef::ById("first".into()), &initial.revision)
        .unwrap();
    let mut rows: Vec<Value> = serde_json::from_str(MULTIPLE).unwrap();
    rows[0]["Id"] = json!("replacement");
    installation.replace_rules("active", &rows);

    assert_eq!(
        manager.apply(&[], &selected.revision).unwrap_err().code(),
        "conflict"
    );
    let pending = manager.load().unwrap();
    assert!(pending.connection.needs_target_selection);
    rows[0]["Id"] = json!("first");
    installation.replace_rules("active", &rows);
    assert!(manager.load().unwrap().connection.needs_target_selection);
}

#[test]
fn a_cleared_user_rule_is_reenabled_in_place() {
    let installation = Installation::new();
    installation.insert("active", MULTIPLE, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    let target = TargetRuleRef::ById("second".into());
    let selected = manager.select_target(&target, &initial.revision).unwrap();
    let cleared = manager.apply(&[], &selected.revision).unwrap();
    let (raw, count) = installation.stored_rules("active");
    let rows: Vec<Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(count, 3);
    assert_eq!(rows[2]["Domain"], json!([]));
    assert_eq!(rows[2]["Enabled"], false);

    let reopened = installation.manager().load().unwrap();
    assert_eq!(reopened.revision, cleared.revision);
    assert_eq!(reopened.connection.target_rule, Some(target.clone()));
    let switched = manager
        .select_target(&TargetRuleRef::ById("first".into()), &reopened.revision)
        .unwrap();
    assert!(
        switched
            .connection
            .candidates
            .iter()
            .any(|candidate| { candidate.target_rule == target && !candidate.enabled })
    );
    let reopened = manager.select_target(&target, &switched.revision).unwrap();
    let reenabled = manager
        .apply(&[entry("new.example")], &reopened.revision)
        .unwrap();
    assert_eq!(reenabled.connection.target_rule_index, Some(2));
    let (raw, count) = installation.stored_rules("active");
    let rows: Vec<Value> = serde_json::from_str(&raw).unwrap();
    let mut expected: Vec<Value> = serde_json::from_str(MULTIPLE).unwrap();
    expected[2]["Enabled"] = json!(true);
    expected[2]["Domain"] = json!(["full:new.example"]);
    assert_eq!(count, 3);
    assert_eq!(rows, expected);
}

#[test]
fn restoring_an_upgraded_index_target_restores_its_original_binding() {
    let installation = Installation::new();
    installation.insert("active", IDLESS, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    let selected = manager
        .select_target(&TargetRuleRef::ByIndex(0), &initial.revision)
        .unwrap();
    assert_eq!(installation.stored_rules("active"), (IDLESS.into(), 3));

    let applied = manager
        .apply(&[entry("new.example")], &selected.revision)
        .unwrap();
    let Some(TargetRuleRef::ById(id)) = applied.connection.target_rule else {
        panic!("expected a persistent rule ID after writing")
    };
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|character| character.is_ascii_hexdigit()));
    assert_eq!(
        installation.manager().load().unwrap().revision,
        applied.revision
    );

    let restored = manager.restore(&applied.revision).unwrap();
    assert_eq!(
        restored.connection.target_rule,
        Some(TargetRuleRef::ByIndex(0))
    );
    assert_eq!(installation.stored_rules("active"), (IDLESS.into(), 3));
    assert_eq!(
        installation.manager().load().unwrap().revision,
        restored.revision
    );
}

#[test]
fn reordered_idless_rows_do_not_reuse_the_saved_index_binding() {
    let installation = Installation::new();
    installation.insert("active", IDLESS, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    let selected = manager
        .select_target(&TargetRuleRef::ByIndex(0), &initial.revision)
        .unwrap();
    let mut rows: Vec<Value> = serde_json::from_str(IDLESS).unwrap();
    rows.swap(0, 2);
    installation.replace_rules("active", &rows);

    assert_eq!(
        manager.apply(&[], &selected.revision).unwrap_err().code(),
        "conflict"
    );
    assert!(manager.load().unwrap().connection.needs_target_selection);
}

#[test]
fn replacing_an_idless_rule_at_the_same_index_changes_its_guard() {
    let installation = Installation::new();
    installation.insert("active", UNIQUE_IDLESS, true, false);
    let manager = installation.manager();
    let original = manager.load().unwrap();
    let original_connection = serde_json::to_value(&original.connection).unwrap();
    let original_guard = original_connection["targetRuleGuard"].as_str().unwrap();
    let mut rows: Vec<Value> = serde_json::from_str(UNIQUE_IDLESS).unwrap();
    rows[0]["Domain"] = json!(["full:replacement.example"]);
    installation.replace_rules("active", &rows);
    let before = installation.stored_rules("active");

    assert_eq!(
        manager
            .apply(&original.entries, &original.revision)
            .unwrap_err()
            .code(),
        "conflict"
    );
    let replacement = manager.load().unwrap();
    assert_eq!(
        replacement.connection.target_rule,
        Some(TargetRuleRef::ByIndex(0))
    );
    assert_eq!(
        replacement.connection.target_rule,
        original.connection.target_rule
    );
    assert_eq!(replacement.entries, vec![entry("replacement.example")]);
    let replacement_connection = serde_json::to_value(&replacement.connection).unwrap();
    let replacement_guard = replacement_connection["targetRuleGuard"].as_str().unwrap();
    assert_ne!(original_guard, replacement_guard);
    assert_eq!(installation.stored_rules("active"), before);
}

#[test]
fn restoring_a_managed_creation_recovers_the_virtual_target() {
    let installation = Installation::new();
    installation.insert("active", ANCHOR_ONLY, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    assert_eq!(
        initial.connection.target_rule,
        Some(TargetRuleRef::CreateManaged)
    );
    let no_op = manager.apply(&[], &initial.revision).unwrap();
    assert_eq!(initial.revision, no_op.revision);

    let created = manager
        .apply(&[entry("new.example")], &no_op.revision)
        .unwrap();
    let (raw, count) = installation.stored_rules("active");
    let rows: Vec<Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(count, 2);
    assert_eq!(rows[0]["Remarks"], "GFW 名单管理器");
    assert_eq!(rows[1]["Id"], "builtin");
    let restored = manager.restore(&created.revision).unwrap();
    assert_eq!(
        restored.connection.target_rule,
        Some(TargetRuleRef::CreateManaged)
    );
    assert_eq!(installation.stored_rules("active"), (ANCHOR_ONLY.into(), 1));
    assert_eq!(
        installation.manager().load().unwrap().revision,
        restored.revision
    );
}

#[test]
fn a_user_rule_with_the_managed_remarks_is_disabled_in_place() {
    let installation = Installation::new();
    let rules = r#"[{"Id":"b7e3bacc24334659b8da7dfbcc0cc22e","Remarks":"GFW 名单管理器","Type":"field","RuleType":0,"Enabled":true,"OutboundTag":"proxy","Domain":["full:one.example"]},{"Id":"anchor","OutboundTag":"proxy","Domain":["geosite:gfw"]}]"#;
    installation.insert("active", rules, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    assert_eq!(initial.entries, vec![entry("one.example")]);

    let cleared = manager.apply(&[], &initial.revision).unwrap();
    let (raw, count) = installation.stored_rules("active");
    let rows: Vec<Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(count, 2);
    assert_eq!(rows[0]["Enabled"], false);
    assert_eq!(rows[0]["Domain"], json!([]));
    assert_eq!(
        cleared.connection.target_rule,
        initial.connection.target_rule
    );
}

#[test]
fn restoring_a_removed_managed_rule_also_restores_its_ownership() {
    let installation = Installation::new();
    installation.insert("active", ANCHOR_ONLY, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    let created = manager
        .apply(&[entry("new.example")], &initial.revision)
        .unwrap();
    let removed = manager.apply(&[], &created.revision).unwrap();
    assert_eq!(
        removed.connection.target_rule,
        Some(TargetRuleRef::CreateManaged)
    );
    let restored = manager.restore(&removed.revision).unwrap();
    assert_eq!(
        restored.connection.target_rule,
        created.connection.target_rule
    );

    let reopened = installation.manager().load().unwrap();
    assert_eq!(reopened.revision, restored.revision);
    let removed_again = manager.apply(&[], &reopened.revision).unwrap();
    assert_eq!(
        removed_again.connection.target_rule,
        Some(TargetRuleRef::CreateManaged)
    );
    assert_eq!(installation.stored_rules("active"), (ANCHOR_ONLY.into(), 1));
}

#[test]
fn failed_database_commit_preserves_the_preexisting_target_binding() {
    let installation = Installation::new();
    installation.insert("active", IDLESS, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    let selected = manager
        .select_target(&TargetRuleRef::ByIndex(0), &initial.revision)
        .unwrap();
    let reader = Connection::open(installation.database()).unwrap();
    reader
        .execute_batch("BEGIN; SELECT Id FROM RoutingItem;")
        .unwrap();

    let error = manager
        .apply(&[entry("new.example")], &selected.revision)
        .unwrap_err();
    assert_eq!(error.code(), "busy");
    reader.execute_batch("ROLLBACK").unwrap();
    assert_eq!(installation.stored_rules("active"), (IDLESS.into(), 3));
    let reopened = installation.manager().load().unwrap();
    assert_eq!(reopened.revision, selected.revision);
    assert_eq!(
        reopened.connection.target_rule,
        Some(TargetRuleRef::ByIndex(0))
    );
}

#[cfg(windows)]
#[test]
fn a_settings_write_failure_rolls_back_rule_changes() {
    use std::os::windows::fs::OpenOptionsExt;

    let installation = Installation::new();
    installation.insert("active", IDLESS, true, false);
    let manager = installation.manager();
    let initial = manager.load().unwrap();
    let selected = manager
        .select_target(&TargetRuleRef::ByIndex(0), &initial.revision)
        .unwrap();
    let settings = installation.temp.path().join("app-data/v2rayn-folder.json");
    // Permit a read of the existing settings, but deny sharing for atomic replacement.
    let read_only_share = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(settings)
        .unwrap();

    let error = manager
        .apply(&[entry("new.example")], &selected.revision)
        .unwrap_err();
    assert_eq!(error.code(), "io");
    drop(read_only_share);
    assert_eq!(installation.stored_rules("active"), (IDLESS.into(), 3));
    assert_eq!(
        installation.manager().load().unwrap().revision,
        selected.revision
    );
}

#[test]
fn a_no_op_preserves_the_raw_rules_and_existing_rule_count() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    installation
        .connection
        .execute("UPDATE RoutingItem SET RuleNum = 12", [])
        .unwrap();
    let manager = installation.manager();
    let snapshot = manager.load().unwrap();

    let saved = manager
        .apply(&snapshot.entries, &snapshot.revision)
        .unwrap();
    assert_eq!(saved.revision, snapshot.revision);
    assert!(!saved.can_restore);
    assert_eq!(installation.stored_rules("active"), (ORIGINAL.into(), 12));
}

#[test]
fn activating_a_synced_gfw_profile_keeps_its_backup_available() {
    let installation = Installation::new();
    installation.insert("other", OTHER, true, false);
    installation.insert("gfw", ORIGINAL, false, false);
    let manager = installation.manager();
    let original = manager.load().unwrap();
    let saved = manager.apply(&[], &original.revision).unwrap();
    assert!(!saved.connection.active);
    assert!(saved.can_restore);
    installation
        .connection
        .execute("UPDATE RoutingItem SET IsActive = (Id = 'gfw')", [])
        .unwrap();

    assert_eq!(
        manager.restore(&saved.revision).unwrap_err().code(),
        "conflict"
    );
    let activated = manager.load().unwrap();
    assert!(activated.connection.active);
    assert!(activated.can_restore);
    let restored = manager.restore(&activated.revision).unwrap();
    assert_eq!(restored.entries, original.entries);
    assert_eq!(
        restored.connection.runtime_status,
        RuntimeStatus::Unverified
    );
}

fn generated_config(installation: &Installation, config: &Value) -> PathBuf {
    let bin = installation.temp.path().join("binConfigs");
    fs::create_dir_all(&bin).unwrap();
    let path = bin.join("config.json");
    fs::write(&path, serde_json::to_vec(config).unwrap()).unwrap();
    path
}

fn set_mapping(installation: &Installation, id: &str, mapping: Option<&str>) {
    installation
        .connection
        .execute(
            "UPDATE RoutingItem SET CustomRulesetPath4Singbox = ?1 WHERE Id = ?2",
            params![mapping, id],
        )
        .unwrap();
}

fn stored_mapping(installation: &Installation, id: &str) -> Option<String> {
    installation
        .connection
        .query_row(
            "SELECT CustomRulesetPath4Singbox FROM RoutingItem WHERE Id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
}

fn legacy_settings(installation: &Installation) -> PathBuf {
    installation.temp.path().join("app-data/v2rayn-folder.json")
}

fn seed_legacy_hot(
    installation: &Installation,
    id: &str,
    target_id: &str,
    entries: &[Entry],
    companion_id: Option<&str>,
) -> (PathBuf, PathBuf) {
    let (raw, _) = installation.stored_rules(id);
    let mut rows: Vec<Value> = serde_json::from_str(&raw).unwrap();
    let index = rows
        .iter()
        .position(|rule| rule["Id"] == target_id)
        .unwrap();
    let layout = match companion_id {
        Some(marker_id) => {
            rows[index]["Domain"] = json!(["regexp:^protected"]);
            rows.insert(
                index + 1,
                json!({
                    "Id": marker_id, "Type": "field", "OutboundTag": "proxy",
                    "Domain": ["geosite:personal-proxy"], "Enabled": true,
                    "Remarks": "GFW 名单管理器（热重载）", "RuleType": 0
                }),
            );
            Some(json!({"marker_id": marker_id, "domain_index":0}))
        }
        None => {
            rows[index]["Domain"] = json!(["geosite:personal-proxy"]);
            None
        }
    };
    installation.replace_rules(id, &rows);

    let generation = uuid::Uuid::new_v4();
    let folder = installation.temp.path();
    let directory = folder
        .join("app-data/v2rayn-hot-reload")
        .join(generation.simple().to_string());
    fs::create_dir_all(&directory).unwrap();
    let mapping = directory.join("v2rayn-rulesets.json");
    let source = directory.join("personal-proxy.json");
    fs::write(
        &source,
        render_export(entries, ExportFormat::SingBox).unwrap(),
    )
    .unwrap();
    fs::write(
        &mapping,
        serde_json::to_vec(&json!([{
            "tag":"geosite-personal-proxy", "type":"local", "format":"source", "path":source
        }]))
        .unwrap(),
    )
    .unwrap();
    let previous_mapping = stored_mapping(installation, id);
    set_mapping(installation, id, mapping.to_str());
    let settings_file = legacy_settings(installation);
    let mut settings = if settings_file.exists() {
        serde_json::from_slice::<Value>(&fs::read(&settings_file).unwrap()).unwrap()
    } else {
        json!({"targets":[]})
    };
    let targets = settings["targets"].as_array_mut().unwrap();
    targets.retain(|item| item["profile_id"] != id);
    targets.push(json!({
        "folder": folder,
        "profile_id": id,
        "target_rule": {"kind":"byId","value":target_id},
        "hot_reload": {"generation":generation,"previous_mapping":previous_mapping,"layout":layout}
    }));
    fs::write(settings_file, serde_json::to_vec(&settings).unwrap()).unwrap();
    (source, mapping)
}

#[test]
fn suffix_preview_supplies_the_expected_domains_to_v2rayn_sync() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    let manager = installation.manager();
    let current = manager.load().unwrap();
    let preview = preview_inputs(
        "https://www.asmr.one/works\nwww.co.uk",
        PreviewOptions {
            match_kind: MatchKind::Suffix,
            strip_www: true,
        },
    );
    assert_eq!(preview.adjustments.len(), 1);
    assert!(preview.errors.is_empty());
    let saved = manager.apply(&preview.entries, &current.revision).unwrap();
    assert_eq!(saved.entries, preview.entries);
    let rows: Vec<Value> = serde_json::from_str(&installation.stored_rules("active").0).unwrap();
    assert_eq!(
        rows[0]["Domain"],
        json!(["domain:asmr.one", "domain:www.co.uk"])
    );
}

#[test]
fn legacy_hot_binding_is_migrated_before_a_later_xray_switch() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    let manager = installation.manager();
    let before = manager.load().unwrap();
    let latest = vec![
        entry("latest.example"),
        Entry {
            host: "suffix.example".into(),
            match_kind: MatchKind::Suffix,
        },
    ];
    let (source, mapping) = seed_legacy_hot(&installation, "active", "personal", &latest, None);
    let sing_box = generated_config(
        &installation,
        &json!({"route":{"rules":[{"rule_set":["geosite-personal-proxy"],"outbound":"proxy"}]}}),
    );
    let before_bytes = fs::read(&sing_box).unwrap();

    let upgraded = manager.load().unwrap();
    assert_eq!(upgraded.connection.sync_mode, SyncMode::Inline);
    assert_eq!(upgraded.entries, latest);
    assert!(!upgraded.connection.can_enable_hot_reload);
    assert!(upgraded.connection.runtime_notice.is_some());
    assert!(source.is_file());
    assert!(mapping.is_file());
    assert_eq!(fs::read(&sing_box).unwrap(), before_bytes);
    assert!(
        !installation
            .stored_rules("active")
            .0
            .contains("geosite:personal-proxy")
    );
    assert_eq!(stored_mapping(&installation, "active").as_deref(), Some(""));
    assert_eq!(
        manager.apply(&[], &before.revision).unwrap_err().code(),
        "conflict"
    );

    generated_config(&installation, &json!({"routing":{"rules":[]}}));
    let reopened = manager.load().unwrap();
    assert_eq!(reopened.revision, upgraded.revision);
    assert!(reopened.connection.runtime_notice.is_none());
    assert_eq!(reopened.entries, latest);
    let synced = manager
        .apply(&[entry("online.example")], &reopened.revision)
        .unwrap();
    assert_eq!(synced.entries, vec![entry("online.example")]);
    assert!(
        !installation
            .stored_rules("active")
            .0
            .contains("geosite:personal-proxy")
    );
    assert_eq!(manager.restore(&synced.revision).unwrap().entries, latest);
}

#[test]
#[ignore = "set GFW_TEST_XRAY to an installed v2rayN Xray executable"]
fn installed_xray_loads_migrated_database_rules() {
    let xray = PathBuf::from(std::env::var_os("GFW_TEST_XRAY").unwrap());
    let assets = xray.parent().and_then(std::path::Path::parent).unwrap();
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    seed_legacy_hot(
        &installation,
        "active",
        "personal",
        &[entry("latest.example")],
        None,
    );

    let check = || {
        let stored: Vec<Value> =
            serde_json::from_str(&installation.stored_rules("active").0).unwrap();
        let rules: Vec<Value> = stored
            .iter()
            .filter(|rule| rule.get("Domain").is_some())
            .map(|rule| {
                json!({"type":"field","outboundTag":rule["OutboundTag"],"domain":rule["Domain"]})
            })
            .collect();
        let path = installation.temp.path().join("xray-test.json");
        let config = json!({
            "outbounds":[{"protocol":"freedom","tag":"proxy"}],
            "routing":{"domainStrategy":"AsIs","rules":rules}
        });
        fs::write(&path, config.to_string()).unwrap();
        std::process::Command::new(&xray)
            .args(["run", "-test", "-config"])
            .arg(path)
            .env("XRAY_LOCATION_ASSET", assets)
            .current_dir(installation.temp.path())
            .output()
            .unwrap()
    };

    let before = check();
    assert!(!before.status.success());
    let failure = String::from_utf8_lossy(&before.stdout);
    assert!(failure.contains("PERSONAL-PROXY") && failure.contains("geosite.dat"));
    installation.manager().load().unwrap();
    let after = check();
    assert!(
        after.status.success(),
        "{}{}",
        String::from_utf8_lossy(&after.stdout),
        String::from_utf8_lossy(&after.stderr)
    );
}

#[test]
fn migrates_inactive_disabled_group_and_preserves_prior_mapping_and_protected_patterns() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    installation.insert("inactive", MULTIPLE, false, false);
    installation
        .connection
        .execute(
            "UPDATE RoutingItem SET Enabled = 0 WHERE Id = 'inactive'",
            [],
        )
        .unwrap();
    let prior = installation.temp.path().join("user-rulesets.json");
    fs::write(&prior, "[{\"tag\":\"user-owned\"}]").unwrap();
    set_mapping(&installation, "inactive", prior.to_str());
    let (_, mapping) = seed_legacy_hot(
        &installation,
        "inactive",
        "first",
        &[],
        Some("hot-companion"),
    );
    fs::remove_file(mapping).unwrap();
    seed_legacy_hot(
        &installation,
        "active",
        "personal",
        &[entry("active.example")],
        None,
    );
    generated_config(&installation, &json!({"routing":{"rules":[]}}));

    let snapshot = installation.manager().load().unwrap();
    assert_eq!(snapshot.entries, vec![entry("active.example")]);
    assert!(
        snapshot
            .connection
            .runtime_notice
            .as_deref()
            .unwrap()
            .contains("2")
    );
    assert_eq!(
        stored_mapping(&installation, "inactive").as_deref(),
        prior.to_str()
    );
    assert_eq!(
        fs::read_to_string(&prior).unwrap(),
        "[{\"tag\":\"user-owned\"}]"
    );
    let (raw, count) = installation.stored_rules("inactive");
    let migrated: Vec<Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(count, 3);
    assert_eq!(migrated[0]["Domain"], json!(["regexp:^protected"]));
    assert_eq!(migrated[1]["Domain"], json!(["geosite:gfw"]));
    assert_eq!(migrated[2]["Domain"], json!(["domain:two.example"]));
    assert!(!raw.contains("geosite:personal-proxy"));
    let flags: (i64, i64) = installation
        .connection
        .query_row(
            "SELECT Enabled, IsActive FROM RoutingItem WHERE Id = 'inactive'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(flags, (0, 0));
}

#[test]
fn changed_binding_or_missing_hot_source_does_not_discard_saved_entries() {
    for source_missing in [false, true] {
        let installation = Installation::new();
        installation.insert("active", ORIGINAL, true, false);
        let (source, _) = seed_legacy_hot(
            &installation,
            "active",
            "personal",
            &[entry("latest.example")],
            None,
        );
        if source_missing {
            fs::remove_file(source).unwrap();
        } else {
            set_mapping(&installation, "active", Some("unrelated.json"));
        }
        let settings = fs::read(legacy_settings(&installation)).unwrap();
        let rules = installation.stored_rules("active");
        let mapping = stored_mapping(&installation, "active");
        let error = installation.manager().load().unwrap_err();
        assert_eq!(error.code(), "legacy_hot_migration");
        assert!(error.to_string().contains("旧版热重载"));
        assert_eq!(fs::read(legacy_settings(&installation)).unwrap(), settings);
        assert_eq!(installation.stored_rules("active"), rules);
        assert_eq!(stored_mapping(&installation, "active"), mapping);
    }
}

#[test]
fn an_unowned_active_legacy_marker_is_left_intact_and_blocks_profile_load() {
    let installation = Installation::new();
    let rules = ORIGINAL.replace("full:old.example", "geosite:personal-proxy");
    installation.insert("active", &rules, true, false);
    let error = installation.manager().load().unwrap_err();
    assert_eq!(error.code(), "legacy_hot_migration");
    assert_eq!(installation.stored_rules("active").0, rules);
    assert!(!legacy_settings(&installation).exists());
}

#[test]
fn failed_migration_commit_keeps_old_rules_and_can_be_retried() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    seed_legacy_hot(
        &installation,
        "active",
        "personal",
        &[entry("latest.example")],
        None,
    );
    let before = installation.stored_rules("active");
    let mapping_before = stored_mapping(&installation, "active");
    let manager = installation.manager();

    let reader = Connection::open(installation.database()).unwrap();
    reader
        .execute_batch("BEGIN; SELECT Id FROM RoutingItem;")
        .unwrap();
    let error = manager.load().unwrap_err();
    assert!(matches!(
        error,
        ProfileError::LegacyHotMigration { source }
            if matches!(*source, ProfileError::Busy)
    ));
    reader.execute_batch("ROLLBACK").unwrap();
    assert_eq!(installation.stored_rules("active"), before);
    assert_eq!(stored_mapping(&installation, "active"), mapping_before);
    let upgraded = manager.load().unwrap();
    assert_eq!(upgraded.entries, vec![entry("latest.example")]);
    assert_eq!(upgraded.connection.sync_mode, SyncMode::Inline);
}

#[test]
fn automatic_restart_is_opt_in_and_scoped_to_the_folder() {
    let installation = Installation::new();
    installation.insert("active", ORIGINAL, true, false);
    let other = Installation::new();
    other.insert("active", ORIGINAL, true, false);
    let app_data = installation.temp.path().join("app-data");
    let first = installation.manager();
    let second = V2raynProfile::new(other.temp.path().to_owned(), app_data);
    let before = first.load().unwrap();
    assert!(!before.connection.auto_restart);
    let enabled = first.set_auto_restart(true, &before.revision).unwrap();
    assert!(first.load().unwrap().connection.auto_restart);
    assert!(!second.load().unwrap().connection.auto_restart);
    assert_eq!(before.revision, enabled.revision);
    assert!(
        !first
            .set_auto_restart(false, &enabled.revision)
            .unwrap()
            .connection
            .auto_restart
    );
}

#[test]
#[ignore = "set GFW_TEST_V2RAYN_FOLDER to inspect an existing installation read-only"]
fn inspect_installed_v2rayn_read_only() {
    let folder = PathBuf::from(
        std::env::var_os("GFW_TEST_V2RAYN_FOLDER").expect("set GFW_TEST_V2RAYN_FOLDER"),
    );
    let database = folder.join("guiConfigs/guiNDB.db");
    let original_hash = Sha256::digest(fs::read(&database).unwrap());
    let app_data = tempdir().unwrap();
    let snapshot = V2raynProfile::new(folder, app_data.path().to_owned())
        .load()
        .unwrap();
    assert!(snapshot.connection.active);
    assert_ne!(snapshot.connection.runtime_status, RuntimeStatus::Inactive);
    assert!(snapshot.connection.database_path.is_file());
    assert_eq!(Sha256::digest(fs::read(database).unwrap()), original_hash);
    assert!(!app_data.path().join("v2rayn-profile-backups").exists());
    println!(
        "Active GFW profile identified ({} rule candidates, {} selected editable entries)",
        snapshot.connection.candidates.len(),
        snapshot.entries.len()
    );
}

#[test]
fn file_backups_work_for_initial_and_migrated_database_rules() {
    let opts = PreviewOptions {
        match_kind: MatchKind::Exact,
        strip_www: true,
    };
    let formats = [
        ExportFormat::StandardJson,
        ExportFormat::PlainText,
        ExportFormat::SingBox,
        ExportFormat::V2rayn,
    ];
    for hot_reload in [false, true] {
        let installation = Installation::new();
        installation.insert("active", ORIGINAL, true, false);
        generated_config(&installation, &json!({"route":{"rules":[]}}));
        if hot_reload {
            seed_legacy_hot(
                &installation,
                "active",
                "personal",
                &[entry("old.example")],
                None,
            );
        }
        let manager = installation.manager();
        let initial = manager.load().unwrap();
        let original = initial.entries.clone();
        let mut working = initial;
        for format in formats {
            let backup = render_export(&original, format).unwrap();
            let inspected = inspect_import_bytes(&backup, opts).unwrap();
            let incoming = if matches!(format, ExportFormat::V2rayn) {
                inspected
                    .rules
                    .into_iter()
                    .flat_map(|rule| rule.entries)
                    .collect()
            } else {
                inspected.entries
            };
            assert_eq!(incoming, original);
            let scratch = manager
                .apply(&[entry("new.example")], &working.revision)
                .unwrap();
            assert_eq!(manager.load().unwrap().entries, scratch.entries);

            let merged: Vec<_> = scratch
                .entries
                .iter()
                .chain(incoming.iter())
                .cloned()
                .collect();
            let saved = manager.apply(&merged, &scratch.revision).unwrap();
            assert!(saved.entries.contains(&entry("new.example")));
            assert!(saved.entries.contains(&entry("old.example")));
            let restored = manager.restore(&saved.revision).unwrap();
            assert_eq!(restored.entries, scratch.entries);

            let replaced = manager.apply(&incoming, &restored.revision).unwrap();
            assert_eq!(replaced.entries, original);
            let restored = manager.restore(&replaced.revision).unwrap();
            assert_eq!(restored.entries, scratch.entries);
            working = restored;
        }
    }
}

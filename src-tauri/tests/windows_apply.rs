#![cfg(windows)]

use gfw_list_manager::domain::{Entry, MatchKind, PreviewOptions};
use gfw_list_manager::exchange::{ExportFormat, inspect_import_bytes, render_export};
use gfw_list_manager::ruleset::render_ruleset;
use gfw_list_manager::store::RulesStore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::tempdir;
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

fn exact(host: &str) -> Entry {
    Entry {
        host: host.to_owned(),
        match_kind: MatchKind::Exact,
    }
}

fn suffix(host: &str) -> Entry {
    Entry {
        host: host.to_owned(),
        match_kind: MatchKind::Suffix,
    }
}

#[test]
fn rule_source_is_sorted_deduplicated_and_omits_empty_fields() {
    let entries = [
        exact("docs.mozilla.org"),
        exact("daringfireball.net"),
        exact("docs.mozilla.org"),
    ];
    let current = render_ruleset(&entries).unwrap();
    let shuffled = render_ruleset(&[entries[1].clone(), entries[0].clone()]).unwrap();
    assert_eq!(current, shuffled);
    assert_eq!(
        serde_json::from_slice::<Value>(&current).unwrap(),
        json!({"version": 3, "rules": [{"domain": ["daringfireball.net", "docs.mozilla.org"]}]})
    );
}

#[test]
fn initialization_provisions_and_preserves_fixed_files() {
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().join("data"));
    let initial = store.load_list().unwrap();
    assert!(initial.entries.is_empty());
    assert!(!initial.can_restore);

    let binding = store.initialize_binding().unwrap();
    assert_eq!(
        binding.mapping_path,
        binding.data_dir.join("v2rayn-rulesets.json")
    );
    assert_eq!(
        binding.rules_path,
        binding.data_dir.join("personal-proxy.json")
    );
    let source = fs::read(&binding.rules_path).unwrap();
    assert_eq!(initial.revision, format!("{:x}", Sha256::digest(&source)));
    assert_eq!(
        serde_json::from_slice::<Value>(&source).unwrap(),
        json!({"version": 3, "rules": []})
    );
    let mapping: Value = serde_json::from_slice(&fs::read(&binding.mapping_path).unwrap()).unwrap();
    assert_eq!(
        mapping,
        json!([{
            "tag": "geosite-personal-proxy", "type": "local", "format": "source",
            "path": binding.rules_path,
        }])
    );

    let applied = store
        .apply_list(&[exact("docs.mozilla.org")], &initial.revision)
        .unwrap();
    let mut custom_mapping = serde_json::to_vec_pretty(&json!([
        {"tag": "existing-mapping", "type": "remote", "format": "binary", "url": "https://example.com/rules.srs"},
        mapping[0],
    ]))
    .unwrap();
    custom_mapping.extend_from_slice(b"\r\n");
    fs::write(&binding.mapping_path, &custom_mapping).unwrap();
    store.initialize_binding().unwrap();
    assert_eq!(fs::read(binding.mapping_path).unwrap(), custom_mapping);
    assert_eq!(store.load_list().unwrap().revision, applied.revision);
}

#[test]
fn initialization_rejects_mappings_that_do_not_reference_the_managed_source() {
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().to_owned());
    let paths = store.initialize_binding().unwrap();
    let wrong_mappings = [
        json!([{"tag": "unrelated"}]),
        json!([{"tag": "geosite-personal-proxy", "type": "local", "format": "source",
            "path": dir.path().join("other-source.json")}]),
        json!([{"tag": "geosite-personal-proxy", "type": "remote", "format": "source",
            "path": paths.rules_path}]),
    ];
    for mapping in wrong_mappings {
        let original = serde_json::to_vec_pretty(&mapping).unwrap();
        fs::write(&paths.mapping_path, &original).unwrap();
        assert!(store.initialize_binding().is_err());
        assert_eq!(fs::read(&paths.mapping_path).unwrap(), original);
    }
}

#[test]
fn initialization_reports_directories_at_fixed_file_paths() {
    for file in ["personal-proxy.json", "v2rayn-rulesets.json"] {
        let dir = tempdir().unwrap();
        let store = RulesStore::new(dir.path().to_owned());
        let occupied = dir.path().join(file);
        fs::create_dir(&occupied).unwrap();
        assert!(store.initialize_binding().is_err());
        assert!(occupied.is_dir());
    }
}

#[test]
fn clearing_does_not_leave_an_empty_rule_and_restore_preserves_the_last_bytes() {
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().to_owned());
    let paths = store.initialize_binding().unwrap();
    let initial = store.load_list().unwrap();
    let added = store
        .apply_list(&[exact("docs.mozilla.org")], &initial.revision)
        .unwrap();
    let original = b"{\"version\":3, \"rules\": [ { \"domain\": [\"docs.mozilla.org\"] } ]}\r\n";
    fs::write(&paths.rules_path, original).unwrap();
    let adjusted = store.load_list().unwrap();
    assert_ne!(adjusted.revision, added.revision);

    let cleared = store.apply_list(&[], &adjusted.revision).unwrap();
    assert!(cleared.entries.is_empty());
    assert!(cleared.can_restore);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&paths.rules_path).unwrap()).unwrap(),
        json!({"version": 3, "rules": []})
    );
    let restored = store.restore_previous(&cleared.revision).unwrap();
    assert_eq!(restored.entries, vec![exact("docs.mozilla.org")]);
    assert_eq!(restored.revision, adjusted.revision);
    assert_eq!(fs::read(&paths.rules_path).unwrap(), original);
}

#[test]
fn a_stale_revision_cannot_publish_or_restore() {
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().to_owned());
    let initial = store.load_list().unwrap();
    let saved = store
        .apply_list(&[suffix("mozilla.org")], &initial.revision)
        .unwrap();

    let stale_save = store.apply_list(&[exact("rust-lang.org")], &initial.revision);
    assert_eq!(stale_save.unwrap_err().code(), "conflict");
    let stale_restore = store.restore_previous(&initial.revision);
    assert_eq!(stale_restore.unwrap_err().code(), "conflict");
    assert_eq!(store.load_list().unwrap().revision, saved.revision);
}

#[test]
fn concurrent_saves_from_the_same_revision_allow_one_winner() {
    let dir = tempdir().unwrap();
    let root = dir.path().to_owned();
    let store = RulesStore::new(root.clone());
    let initial = store.load_list().unwrap();
    let barrier = Arc::new(Barrier::new(3));
    let workers: Vec<_> = ["docs.mozilla.org", "rust-lang.org"]
        .into_iter()
        .map(|host| {
            let barrier = Arc::clone(&barrier);
            let root = root.clone();
            let expected_revision = initial.revision.clone();
            thread::spawn(move || {
                let store = RulesStore::new(root);
                barrier.wait();
                store.apply_list(&[exact(host)], &expected_revision)
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    let saved = results
        .iter()
        .find_map(|result| result.as_ref().ok())
        .unwrap();
    let failed = results
        .iter()
        .find_map(|result| result.as_ref().err())
        .unwrap();
    assert_eq!(failed.code(), "conflict");
    assert_eq!(store.load_list().unwrap().revision, saved.revision);
    assert!(
        store
            .restore_previous(&saved.revision)
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn a_sharing_violation_leaves_current_bytes_and_previous_revision_usable() {
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().to_owned());
    let paths = store.initialize_binding().unwrap();
    let initial = store.load_list().unwrap();
    let first = store
        .apply_list(&[exact("docs.mozilla.org")], &initial.revision)
        .unwrap();
    let second = store
        .apply_list(&[exact("rust-lang.org")], &first.revision)
        .unwrap();
    let second_bytes = fs::read(&paths.rules_path).unwrap();

    let lock = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&paths.rules_path)
        .unwrap();
    let failed = store.apply_list(&[exact("support.mozilla.org")], &second.revision);
    assert_eq!(failed.unwrap_err().code(), "io");
    assert_eq!(
        store.restore_previous(&second.revision).unwrap_err().code(),
        "io"
    );
    assert_eq!(fs::read(&paths.rules_path).unwrap(), second_bytes);
    drop(lock);

    let restored = store.restore_previous(&second.revision).unwrap();
    assert_eq!(restored.revision, first.revision);
    assert_eq!(restored.entries, vec![exact("docs.mozilla.org")]);
}

#[test]
fn a_failed_backup_leaves_the_source_and_previous_version_unchanged() {
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().to_owned());
    let paths = store.initialize_binding().unwrap();
    let initial = store.load_list().unwrap();
    let first = store
        .apply_list(&[exact("docs.mozilla.org")], &initial.revision)
        .unwrap();
    let first_bytes = fs::read(&paths.rules_path).unwrap();
    let unavailable_backup = dir.path().join(".backups");
    let saved_backup = dir.path().join("saved-backup");
    fs::rename(&unavailable_backup, &saved_backup).unwrap();
    fs::write(&unavailable_backup, b"directory unavailable").unwrap();

    let failed = store.apply_list(&[exact("rust-lang.org")], &first.revision);
    assert_eq!(failed.unwrap_err().code(), "io");
    assert_eq!(fs::read(&paths.rules_path).unwrap(), first_bytes);

    fs::remove_file(&unavailable_backup).unwrap();
    fs::rename(saved_backup, unavailable_backup).unwrap();
    assert!(
        store
            .restore_previous(&first.revision)
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn invalid_candidate_keeps_the_live_source_and_backup() {
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().to_owned());
    let paths = store.initialize_binding().unwrap();
    let initial = store.load_list().unwrap();
    let saved = store
        .apply_list(&[exact("docs.mozilla.org")], &initial.revision)
        .unwrap();
    let saved_bytes = fs::read(&paths.rules_path).unwrap();

    let failed = store.apply_list(&[suffix("*.mozilla.org")], &saved.revision);
    assert_eq!(failed.unwrap_err().code(), "invalid_rules");
    assert_eq!(fs::read(&paths.rules_path).unwrap(), saved_bytes);
    assert!(
        store
            .restore_previous(&saved.revision)
            .unwrap()
            .entries
            .is_empty()
    );
}

// Supply the installed kernel explicitly so ordinary tests never look for or touch a live profile.
fn sing_box_executable() -> Option<PathBuf> {
    std::env::var_os("GFW_TEST_SING_BOX").map(PathBuf::from)
}

#[test]
fn installed_sing_box_matches_domain_labels_and_exact_host() {
    let Some(sing_box) = sing_box_executable() else {
        eprintln!("GFW_TEST_SING_BOX is unset; skipped native rule matching");
        return;
    };
    let dir = tempdir().unwrap();
    let source = dir.path().join("candidate.json");
    fs::write(
        &source,
        render_ruleset(&[exact("docs.mozilla.org"), suffix("rust-lang.org")]).unwrap(),
    )
    .unwrap();

    for (host, should_match) in [
        ("docs.mozilla.org", true),
        ("mozilla.org", false),
        ("sub.docs.mozilla.org", false),
        ("rust-lang.org", true),
        ("sub.rust-lang.org", true),
        ("notrust-lang.org", false),
    ] {
        let output = Command::new(&sing_box)
            .args(["--disable-color", "rule-set", "match"])
            .arg(&source)
            .arg(host)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{host}: {stdout}{stderr}");
        let reported = stdout
            .lines()
            .chain(stderr.lines())
            .any(|line| line.starts_with("match rules."));
        assert_eq!(reported, should_match, "{host}: {stdout}{stderr}");
    }
}

struct RunningKernel(Child);

impl Drop for RunningKernel {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_kernel(executable: &Path, root: &Path, config: &Value) -> RunningKernel {
    let config_path = root.join("isolated-config.json");
    fs::write(&config_path, serde_json::to_vec(config).unwrap()).unwrap();
    let log = fs::File::create(root.join("sing-box.log")).unwrap();
    RunningKernel(
        Command::new(executable)
            .current_dir(root)
            .args(["run", "-c"])
            .arg(config_path)
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap(),
    )
}

fn socks5_connect(proxy: SocketAddr, host: &str) -> io::Result<TcpStream> {
    let mut client = TcpStream::connect_timeout(&proxy, Duration::from_millis(250))?;
    client.set_read_timeout(Some(Duration::from_secs(1)))?;
    client.write_all(&[5, 1, 0])?;
    let mut method = [0; 2];
    client.read_exact(&mut method)?;
    assert_eq!(method, [5, 0]);
    let mut request = vec![5, 1, 0, 3, host.len().try_into().unwrap()];
    request.extend_from_slice(host.as_bytes());
    request.extend_from_slice(&443_u16.to_be_bytes());
    client.write_all(&request)?;
    let mut header = [0; 4];
    client.read_exact(&mut header)?;
    if header[0..3] != [5, 0, 0] {
        return Err(io::Error::other(format!(
            "SOCKS5 connect failed: {header:?}"
        )));
    }
    let address_len = match header[3] {
        1 => 4,
        3 => {
            let mut len = [0];
            client.read_exact(&mut len)?;
            len[0].into()
        }
        4 => 16,
        other => {
            return Err(io::Error::other(format!(
                "unknown SOCKS5 address type {other}"
            )));
        }
    };
    client.read_exact(&mut vec![0; address_len + 2])?;
    Ok(client)
}

fn selected_port(proxy: SocketAddr, host: &str, endpoints: &[TcpListener; 2]) -> io::Result<u8> {
    let mut client = socks5_connect(proxy, host)?;
    for (marker, endpoint) in endpoints.iter().enumerate() {
        match endpoint.accept() {
            Ok((mut stream, _)) => stream.write_all(&[marker.try_into().unwrap()])?,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error),
        }
        let mut reply = [0];
        client.read_exact(&mut reply)?;
        return Ok(reply[0]);
    }
    Err(io::Error::other(
        "neither local endpoint received the routed connection",
    ))
}

fn assert_selected_port(
    expected: u8,
    proxy: SocketAddr,
    host: &str,
    endpoints: &[TcpListener; 2],
    kernel: &mut RunningKernel,
    root: &Path,
) {
    let deadline = Instant::now() + Duration::from_secs(7);
    loop {
        let selection = selected_port(proxy, host, endpoints);
        if matches!(&selection, Ok(actual) if *actual == expected) {
            return;
        }
        let status = kernel.0.try_wait().unwrap();
        if status.is_some() || Instant::now() >= deadline {
            let log = fs::read_to_string(root.join("sing-box.log")).unwrap_or_default();
            panic!(
                "expected endpoint {expected}, received {selection:?}, kernel status {status:?}\n{log}"
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn installed_sing_box_reloads_the_atomically_changed_rule_set_in_place() {
    let Some(sing_box) = sing_box_executable() else {
        eprintln!("GFW_TEST_SING_BOX is unset; skipped isolated native runtime");
        return;
    };
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().to_owned());
    let paths = store.initialize_binding().unwrap();
    let initial = store.load_list().unwrap();

    let endpoints = [
        TcpListener::bind("127.0.0.1:0").unwrap(),
        TcpListener::bind("127.0.0.1:0").unwrap(),
    ];
    for endpoint in &endpoints {
        endpoint.set_nonblocking(true).unwrap();
    }
    let proxy_reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = proxy_reservation.local_addr().unwrap();
    let config = json!({
        "log": {"level": "debug", "disabled": false},
        "inbounds": [{"type": "socks", "listen": "127.0.0.1", "listen_port": proxy.port()}],
        "outbounds": [
            {"type": "direct", "tag": "fallback"},
            {"type": "direct", "tag": "personal"},
        ],
        "route": {
            "rules": [
                {"rule_set": "geosite-personal-proxy", "action": "route", "outbound": "personal",
                    "override_address": "127.0.0.1", "override_port": endpoints[1].local_addr().unwrap().port()},
                {"action": "route-options", "override_address": "127.0.0.1",
                    "override_port": endpoints[0].local_addr().unwrap().port()},
            ],
            "final": "fallback",
            "rule_set": [{"type": "local", "format": "source", "tag": "geosite-personal-proxy",
                "path": paths.rules_path}],
        },
    });
    drop(proxy_reservation);
    let mut kernel = start_kernel(&sing_box, dir.path(), &config);
    let host = "docs.mozilla.org";
    assert_selected_port(0, proxy, host, &endpoints, &mut kernel, dir.path());

    let added = store.apply_list(&[exact(host)], &initial.revision).unwrap();
    assert_selected_port(1, proxy, host, &endpoints, &mut kernel, dir.path());

    store.apply_list(&[], &added.revision).unwrap();
    assert_selected_port(0, proxy, host, &endpoints, &mut kernel, dir.path());
}

#[test]
fn exporting_and_importing_an_offline_list_preserves_sync_and_rollback() {
    let dir = tempdir().unwrap();
    let store = RulesStore::new(dir.path().join("offline"));
    let initial = store.load_list().unwrap();
    let saved = store
        .apply_list(
            &[exact("docs.example.com"), suffix("example.org")],
            &initial.revision,
        )
        .unwrap();
    let backup = render_export(&saved.entries, ExportFormat::StandardJson).unwrap();
    let foreign = exact("changed.example.com");
    let changed = store
        .apply_list(&[foreign.clone()], &saved.revision)
        .unwrap();
    let import = inspect_import_bytes(
        &backup,
        PreviewOptions {
            match_kind: MatchKind::Suffix,
            strip_www: true,
        },
    )
    .unwrap();
    assert_eq!(store.load_list().unwrap().entries, changed.entries);
    let replaced = store
        .apply_list(&import.entries, &changed.revision)
        .unwrap();
    assert_eq!(replaced.entries, saved.entries);
    assert_eq!(
        store.restore_previous(&replaced.revision).unwrap().entries,
        [foreign]
    );
}

#[test]
fn installed_sing_box_matches_the_exported_source() {
    let Some(executable) = sing_box_executable() else {
        eprintln!("GFW_TEST_SING_BOX is unset; skipped matching an exported rule source");
        return;
    };
    let dir = tempdir().unwrap();
    let file = dir.path().join("exported list.json");
    fs::write(
        &file,
        render_export(
            &[exact("docs.example.net"), suffix("example.org")],
            ExportFormat::SingBox,
        )
        .unwrap(),
    )
    .unwrap();
    for (host, matches) in [
        ("docs.example.net", true),
        ("sub.docs.example.net", false),
        ("example.org", true),
        ("api.example.org", true),
        ("otherexample.org", false),
    ] {
        let output = Command::new(&executable)
            .args(["--disable-color", "rule-set", "match", "--format", "source"])
            .arg(&file)
            .arg(host)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let messages = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            messages.contains("match rules."),
            matches,
            "{host}: {messages}"
        );
    }
}

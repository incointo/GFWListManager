use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::ruleset::PERSONAL_TAG;
use crate::v2rayn_rules::{TargetRuleRef, read_target_rule};

#[cfg(test)]
const GFW_TAG: &str = "geosite-gfw";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeStatus {
    Current,
    Pending,
    Inactive,
    Unverified,
}

pub enum RuntimeTarget<'a> {
    Direct {
        rule_set: &'a str,
        target: Option<&'a TargetRuleRef>,
    },
    #[cfg(test)]
    Hot { path: &'a Path },
}

pub fn check(folder: &Path, active: bool, target: RuntimeTarget<'_>) -> RuntimeStatus {
    if !active {
        return RuntimeStatus::Inactive;
    }
    let Some(config) = sing_box_config(folder) else {
        return RuntimeStatus::Unverified;
    };
    let route = &config["route"];
    let rules = route["rules"]
        .as_array()
        .expect("recognized sing-box route");
    let matches_config = match target {
        RuntimeTarget::Direct { rule_set, target } => {
            let Some(target) = target else {
                return RuntimeStatus::Unverified;
            };
            let Some(expected) = expected_proxy_rules(rule_set, target) else {
                return RuntimeStatus::Unverified;
            };
            let expects_hot_marker = expected.iter().any(|rule| {
                rule.get("rule_set")
                    .is_some_and(|tags| tags.contains(PERSONAL_TAG))
            });
            let has_stale_mount = !expects_hot_marker
                && (route["rule_set"].as_array().is_some_and(|sets| {
                    sets.iter()
                        .any(|set| set["tag"].as_str() == Some(PERSONAL_TAG))
                }) || config["dns"]["rules"].as_array().is_some_and(|rules| {
                    rules.iter().any(|rule| references_tag(rule, PERSONAL_TAG))
                }));
            !has_stale_mount && rules.iter().filter_map(runtime_proxy_rule).eq(expected)
        }
        #[cfg(test)]
        RuntimeTarget::Hot { path } => hot_ruleset_mounted(folder, &config, rules, path),
    };
    if matches_config {
        RuntimeStatus::Current
    } else {
        RuntimeStatus::Pending
    }
}

#[cfg(test)]
fn supports_hot_reload(folder: &Path) -> bool {
    sing_box_config(folder).is_some()
}

fn sing_box_config(folder: &Path) -> Option<Value> {
    // CoreTypeItem in v2rayN 7.25.6 stores protocol defaults. The generated
    // route (sing-box) or routing (Xray) is authoritative when the GUI has no
    // explicit core selection in this file.
    if let Some(gui) = read_json(&folder.join("guiConfigs/guiNConfig.json"))
        && let Some(core) = property(&gui, "CoreType").filter(|core| !core.is_null())
        && core.as_u64() != Some(24)
        && !core.as_str().is_some_and(|core| {
            core.eq_ignore_ascii_case("sing_box") || core.eq_ignore_ascii_case("sing-box")
        })
    {
        return None;
    }
    let config = read_json(&folder.join("binConfigs/config.json"))?;
    config["route"]["rules"]
        .as_array()?
        .iter()
        .all(Value::is_object)
        .then_some(config)
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes)).ok()
}

fn property<'a>(object: &'a Value, key: &str) -> Option<&'a Value> {
    object
        .as_object()?
        .iter()
        .find_map(|(name, value)| name.eq_ignore_ascii_case(key).then_some(value))
}

type RuleFields = BTreeMap<String, BTreeSet<String>>;

fn expected_proxy_rules(rule_set: &str, target: &TargetRuleRef) -> Option<Vec<RuleFields>> {
    read_target_rule(rule_set, target).ok()?;
    let rows = serde_json::from_str::<Vec<Value>>(rule_set.trim_start_matches('\u{feff}')).ok()?;
    let mut expected = Vec::new();
    // Comparing the ordered proxy domain rows also detects stale entries after
    // the last personal domain is removed and its managed row no longer exists.
    for row in rows {
        if property(&row, "Enabled").and_then(Value::as_bool) == Some(false)
            || property(&row, "RuleType").is_some_and(|kind| {
                kind.as_u64() == Some(2)
                    || kind
                        .as_str()
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("DNS"))
            })
            || !property(&row, "OutboundTag")
                .and_then(Value::as_str)
                .is_none_or(|tag| tag == "proxy")
        {
            continue;
        }
        let Some(domains) = property(&row, "Domain").and_then(Value::as_array) else {
            continue;
        };
        let mut fields = RuleFields::new();
        for domain in domains {
            let domain = domain.as_str()?;
            if domain.starts_with('#')
                || domain.starts_with("ext:")
                || domain.starts_with("ext-domain:")
            {
                continue;
            }
            let (kind, content) = domain.split_once(':').unwrap_or(("", domain));
            let (field, value) = match kind {
                "full" => ("domain", content.to_owned()),
                "domain" => ("domain_suffix", content.to_owned()),
                "geosite" => ("rule_set", format!("geosite-{content}")),
                "regexp" => ("domain_regex", content.replace("<COMMA>", ",")),
                "keyword" | "dotless" => ("domain_keyword", content.to_owned()),
                _ => ("domain_keyword", domain.to_owned()),
            };
            fields.entry(field.to_owned()).or_default().insert(value);
        }
        if fields.is_empty() {
            continue;
        }
        for (input, output) in [("InboundTag", "inbound"), ("Protocol", "protocol")] {
            if let Some(values) = property(&row, input) {
                insert_values(&mut fields, output, values);
            }
        }
        if let Some(network) = property(&row, "Network").and_then(Value::as_str) {
            let values = network
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty());
            insert_fields(&mut fields, "network", values.map(str::to_owned));
        }
        if let Some(ports) = property(&row, "Port")
            .and_then(Value::as_str)
            .filter(|ports| !ports.is_empty())
        {
            for port in ports.split(',') {
                let (key, value) = if port.contains('-') {
                    ("port_range", port.replace('-', ":"))
                } else {
                    ("port", port.trim().parse::<i32>().ok()?.to_string())
                };
                fields.entry(key.to_owned()).or_default().insert(value);
            }
        }
        expected.push(fields);
    }
    Some(expected)
}

fn routes_to_proxy(rule: &Value) -> bool {
    rule["outbound"].as_str() == Some("proxy")
        && (rule["action"].is_null() || rule["action"].as_str() == Some("route"))
}

fn runtime_proxy_rule(rule: &Value) -> Option<RuleFields> {
    if !routes_to_proxy(rule) {
        return None;
    }
    let mut fields = RuleFields::new();
    for key in ["domain", "domain_suffix", "domain_keyword", "domain_regex"] {
        insert_values(&mut fields, key, &rule[key]);
    }
    // IP-based rule sets are emitted separately from each row's domain branch.
    insert_fields(
        &mut fields,
        "rule_set",
        individual_values(&rule["rule_set"])
            .filter_map(Value::as_str)
            .filter(|value| value.starts_with("geosite-"))
            .map(str::to_owned),
    );
    if fields.is_empty() {
        return None;
    }
    for (key, value) in rule.as_object()? {
        if matches!(
            key.as_str(),
            "outbound" | "action" | "domain" | "domain_suffix" | "domain_keyword" | "domain_regex"
        ) || key == "type" && value.as_str() == Some("default")
            || key == "invert" && value.as_bool() == Some(false)
        {
            continue;
        }
        if key == "rule_set" {
            insert_fields(
                &mut fields,
                "other_rule_set",
                individual_values(value)
                    .filter_map(Value::as_str)
                    .filter(|value| !value.starts_with("geosite-"))
                    .map(str::to_owned),
            );
        } else {
            insert_values(&mut fields, key, value);
        }
    }
    Some(fields)
}

fn individual_values(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(value))
        .iter()
}

fn insert_values(fields: &mut RuleFields, key: &str, value: &Value) {
    insert_fields(
        fields,
        key,
        individual_values(value)
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned)
            }),
    );
}

fn insert_fields(fields: &mut RuleFields, key: &str, values: impl Iterator<Item = String>) {
    let entries = values.collect::<BTreeSet<_>>();
    if !entries.is_empty() {
        fields.insert(key.to_owned(), entries);
    }
}

fn references_tag(rule: &Value, tag: &str) -> bool {
    individual_values(&rule["rule_set"]).any(|value| value.as_str() == Some(tag))
        || rule["rules"]
            .as_array()
            .is_some_and(|rules| rules.iter().any(|rule| references_tag(rule, tag)))
}

#[cfg(test)]
fn hot_ruleset_mounted(folder: &Path, config: &Value, route_rules: &[Value], path: &Path) -> bool {
    let Some(rule_sets) = config["route"]["rule_set"].as_array() else {
        return false;
    };
    let mut matching = rule_sets
        .iter()
        .filter(|rule| rule["tag"].as_str() == Some(PERSONAL_TAG));
    let Some(local) = matching.next() else {
        return false;
    };
    let Some(config_path) = local["path"].as_str() else {
        return false;
    };
    if matching.next().is_some()
        || local["type"].as_str() != Some("local")
        || local["format"].as_str() != Some("source")
        || !same_file_path(path, &folder.join("binConfigs").join(config_path))
    {
        return false;
    }
    let hot_is_routed = route_rules.iter().any(|rule| {
        runtime_proxy_rule(rule).is_some_and(|fields| {
            fields
                .get("rule_set")
                .is_some_and(|tags| tags.contains(PERSONAL_TAG))
                && fields.keys().all(|key| {
                    matches!(
                        key.as_str(),
                        "rule_set" | "domain" | "domain_suffix" | "domain_keyword" | "domain_regex"
                    )
                })
        })
    });
    if !hot_is_routed {
        return false;
    }
    // The default DNS generator imports enabled routing rows. Custom DNS is
    // copied from a separate configuration and can omit both managed references.
    let dns = &config["dns"];
    let rules = dns["rules"].as_array().map_or(&[][..], Vec::as_slice);
    let generated_dns = matches!(dns["final"].as_str(), Some("direct-dns-1" | "remote-dns-1"))
        && dns["servers"].as_array().is_some_and(|servers| {
            servers.iter().any(|server| {
                server["tag"].as_str() == Some("hosts-dns")
                    && server["type"].as_str() == Some("hosts")
            })
        });
    !(generated_dns || rules.iter().any(|rule| references_tag(rule, GFW_TAG)))
        || rules.iter().any(|rule| references_tag(rule, PERSONAL_TAG))
}

#[cfg(test)]
fn same_file_path(expected: &Path, actual: &Path) -> bool {
    fs::canonicalize(expected)
        .is_ok_and(|expected| fs::canonicalize(actual).is_ok_and(|actual| actual == expected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;

    const RULE_SET: &str = r#"[
        {"Id":"personal","OutboundTag":"proxy","Domain":["full:a.example","domain:b.example"]},
        {"OutboundTag":"proxy","Domain":["geosite:gfw"]}
    ]"#;

    fn fixture(config: Value) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("guiConfigs")).unwrap();
        fs::write(root.path().join("guiConfigs/guiNConfig.json"), b"{}").unwrap();
        fs::create_dir(root.path().join("binConfigs")).unwrap();
        fs::write(
            root.path().join("binConfigs/config.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        root
    }

    fn direct(folder: &Path, active: bool) -> RuntimeStatus {
        check(
            folder,
            active,
            RuntimeTarget::Direct {
                rule_set: RULE_SET,
                target: Some(&TargetRuleRef::ById("personal".to_owned())),
            },
        )
    }

    #[test]
    fn matching_sing_box_config_is_current() {
        let folder = fixture(json!({ "route": { "rules": [
            {"clash_mode":"Global","outbound":"proxy"},
            {"domain":["a.example"],"domain_suffix":["b.example"],"outbound":"proxy"},
            {"rule_set":["geosite-gfw"],"outbound":"proxy"}
        ] }}));
        assert_eq!(direct(folder.path(), true), RuntimeStatus::Current);
        assert_eq!(direct(folder.path(), false), RuntimeStatus::Inactive);
        assert!(supports_hot_reload(folder.path()));
    }

    #[test]
    fn stale_config_is_pending_when_managed_rule_was_removed() {
        let folder = fixture(json!({ "route": { "rules": [
            {"domain":["a.example"],"outbound":"proxy"},
            {"rule_set":["geosite-gfw"],"outbound":"proxy"}
        ] }}));
        let state = check(
            folder.path(),
            true,
            RuntimeTarget::Direct {
                rule_set: r#"[{"OutboundTag":"proxy","Domain":["geosite:gfw"]}]"#,
                target: Some(&TargetRuleRef::CreateManaged),
            },
        );
        assert_eq!(state, RuntimeStatus::Pending);
    }

    #[test]
    fn inline_rules_are_pending_if_the_old_hot_mount_remains() {
        let folder = fixture(json!({ "route": {
            "rules": [
                {"domain":["a.example"],"domain_suffix":["b.example"],"outbound":"proxy"},
                {"rule_set":["geosite-gfw"],"outbound":"proxy"}
            ],
            "rule_set": [{"tag":"geosite-personal-proxy"}]
        }}));
        assert_eq!(direct(folder.path(), true), RuntimeStatus::Pending);
    }

    #[test]
    fn direct_verification_checks_order_and_domain_match_type() {
        let wrong_order = fixture(json!({ "route": { "rules": [
            {"rule_set":["geosite-gfw"],"outbound":"proxy"},
            {"domain":["a.example"],"domain_suffix":["b.example"],"outbound":"proxy"}
        ] }}));
        assert_eq!(direct(wrong_order.path(), true), RuntimeStatus::Pending);
        let wrong_match = fixture(json!({ "route": { "rules": [
            {"domain":["a.example","b.example"],"outbound":"proxy"},
            {"rule_set":["geosite-gfw"],"outbound":"proxy"}
        ] }}));
        assert_eq!(direct(wrong_match.path(), true), RuntimeStatus::Pending);
    }

    #[test]
    fn current_requires_enabled_proxy_rule_without_unexpected_constraints() {
        let folder = fixture(json!({ "route": { "rules": [
            {"domain":["a.example"],"domain_suffix":["b.example"],"outbound":"proxy","inbound":["other"]},
            {"rule_set":["geosite-gfw"],"outbound":"proxy"}
        ] }}));
        assert_eq!(direct(folder.path(), true), RuntimeStatus::Pending);
    }

    #[test]
    fn xray_malformed_and_missing_config_are_unverified() {
        let folder = fixture(json!({ "routing": {"rules": []} }));
        assert_eq!(direct(folder.path(), true), RuntimeStatus::Unverified);
        assert!(!supports_hot_reload(folder.path()));
        let path = folder.path().join("binConfigs/config.json");
        fs::write(&path, b"{").unwrap();
        assert_eq!(direct(folder.path(), true), RuntimeStatus::Unverified);
        fs::remove_file(path).unwrap();
        assert_eq!(direct(folder.path(), true), RuntimeStatus::Unverified);
    }

    #[test]
    fn hot_mode_requires_correct_source_and_proxy_reference() {
        let folder = fixture(json!({ "route": { "rules": [] } }));
        let file = folder.path().join("personal-proxy.json");
        fs::write(&file, b"{}").unwrap();
        let check_hot = || check(folder.path(), true, RuntimeTarget::Hot { path: &file });
        assert_eq!(check_hot(), RuntimeStatus::Pending);

        let config = folder.path().join("binConfigs/config.json");
        let generated = |route_rules: Value, dns_rules: Value, path: &Path| {
            json!({
                "route": {
                    "rule_set": [
                        {"tag":"geosite-personal-proxy", "type":"local", "format":"source", "path":path}
                    ],
                    "rules": route_rules,
                },
                "dns": {"rules": dns_rules}
            })
        };
        let route = json!([
            {"domain":["other.example"],"outbound":"proxy"},
            {"rule_set":["geosite-gfw"],"outbound":"proxy"},
            {"rule_set":"geosite-personal-proxy","outbound":"proxy"}
        ]);
        let dns = json!([
            {"rule_set":["geosite-gfw"],"server":"remote"},
            {"rule_set":["geosite-personal-proxy"],"server":"remote"}
        ]);
        fs::write(
            &config,
            generated(json!([]), dns.clone(), &file).to_string(),
        )
        .unwrap();
        assert_eq!(check_hot(), RuntimeStatus::Pending);
        fs::write(
            &config,
            generated(
                route.clone(),
                dns.clone(),
                &folder.path().join("other.json"),
            )
            .to_string(),
        )
        .unwrap();
        assert_eq!(check_hot(), RuntimeStatus::Pending);
        let missing_dns_ref = json!([{"rule_set":"geosite-gfw","server":"remote"}]);
        fs::write(
            &config,
            generated(route.clone(), missing_dns_ref, &file).to_string(),
        )
        .unwrap();
        assert_eq!(check_hot(), RuntimeStatus::Pending);
        let mut generated_dns = generated(route.clone(), json!([]), &file);
        generated_dns["dns"]["final"] = json!("remote-dns-1");
        generated_dns["dns"]["servers"] = json!([{"tag":"hosts-dns","type":"hosts"}]);
        fs::write(&config, generated_dns.to_string()).unwrap();
        assert_eq!(check_hot(), RuntimeStatus::Pending);
        fs::write(&config, generated(route, dns, &file).to_string()).unwrap();
        assert_eq!(check_hot(), RuntimeStatus::Current);
    }
}

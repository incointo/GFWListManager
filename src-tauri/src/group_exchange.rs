use crate::domain::{ImportRule, candidate_domains, preview_rule};
use crate::exchange::{MAX_IMPORT_BYTES, STANDARD_MARKER};
use serde::{Deserialize, Serialize, de};
use serde_json::{Map, Value, value::RawValue};
use std::{collections::HashSet, fmt};
use url::Url;

pub(crate) const ROUTING_GROUP_MARKER: &str = "gfw-list-manager-routing-group";
const SCHEMA_VERSION: u64 = 1;
const MAX_GROUP_RULES: usize = 50_000;
const MAX_FILE_STEM_UTF16: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupExportFormat {
    Package,
    Native,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupImportFormat {
    Package,
    Native,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRuleStats {
    pub total: usize,
    pub proxy: usize,
    pub direct: usize,
    pub block: usize,
    pub other: usize,
    pub disabled: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupImportInspection {
    pub format: GroupImportFormat,
    pub remarks: Option<String>,
    pub domain_strategy: Option<String>,
    pub domain_strategy4_singbox: Option<String>,
    #[serde(skip_serializing)]
    pub url: Option<String>,
    #[serde(skip_serializing)]
    pub rules: Vec<Box<RawValue>>,
    pub stats: GroupRuleStats,
}

#[derive(Debug, thiserror::Error)]
pub enum GroupCodecError {
    #[error("路由组文件必须使用 UTF-8 编码。")]
    InvalidEncoding,
    #[error("路由组文件不能超过 4 MB。")]
    TooLarge,
    #[error("路由组 JSON 格式无效，请检查文件内容。")]
    InvalidJson,
    #[error("无法识别该文件。请选择路由组完整包或 v2rayN 原生规则数组。")]
    UnknownFormat,
    #[error("这是个人名单文件。请在顶栏点「导入」并导入到个人名单。")]
    PersonalList,
    #[error("此路由组文件的版本不受支持。")]
    UnsupportedVersion,
    #[error("路由组文件中缺少有效的分组名称。")]
    InvalidRemarks,
    #[error("每个路由组最多支持 {MAX_GROUP_RULES} 条规则。")]
    TooManyRules,
    #[error("第 {index} 条路由规则不是有效的 v2rayN 规则对象。")]
    InvalidRule { index: usize },
    #[error("无法生成路由组文件。")]
    Render(#[source] serde_json::Error),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Package<F, G> {
    format: F,
    schema_version: u64,
    group: G,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupSettings<S, R> {
    remarks: S,
    #[serde(skip_serializing_if = "Option::is_none")]
    domain_strategy: Option<S>,
    #[serde(skip_serializing_if = "Option::is_none")]
    domain_strategy4_singbox: Option<S>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<S>,
    rules: R,
}

pub fn inspect_routing_group_bytes(bytes: &[u8]) -> Result<GroupImportInspection, GroupCodecError> {
    check_size(bytes.len())?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| GroupCodecError::InvalidEncoding)?;
    match text.trim_start().as_bytes().first() {
        Some(b'[') => {
            let rules = parse_group_rules(text)?;
            let stats = group_rule_stats(&rules)?;
            Ok(native_group_inspection(rules, stats))
        }
        Some(b'{') => inspect_group_package(text),
        _ => Err(GroupCodecError::UnknownFormat),
    }
}

pub(crate) fn inspect_group_package(text: &str) -> Result<GroupImportInspection, GroupCodecError> {
    let package: Package<String, Option<Box<RawValue>>> =
        serde_json::from_str(text).map_err(|_| GroupCodecError::InvalidJson)?;
    match package.format.as_str() {
        ROUTING_GROUP_MARKER => {}
        STANDARD_MARKER => return Err(GroupCodecError::PersonalList),
        _ => return Err(GroupCodecError::UnknownFormat),
    }
    if package.schema_version != SCHEMA_VERSION {
        return Err(GroupCodecError::UnsupportedVersion);
    }
    let raw_group = package.group.ok_or(GroupCodecError::InvalidJson)?;
    let group: GroupSettings<String, Box<RawValue>> =
        serde_json::from_str(raw_group.get()).map_err(|_| GroupCodecError::InvalidJson)?;
    if group.remarks.trim().is_empty() {
        return Err(GroupCodecError::InvalidRemarks);
    }
    let rules = parse_group_rules(group.rules.get())?;
    Ok(GroupImportInspection {
        format: GroupImportFormat::Package,
        remarks: Some(group.remarks),
        domain_strategy: group.domain_strategy,
        domain_strategy4_singbox: group.domain_strategy4_singbox,
        url: portable_url(group.url.as_deref()).map(str::to_owned),
        stats: group_rule_stats(&rules)?,
        rules,
    })
}

fn native_group_inspection(
    rules: Vec<Box<RawValue>>,
    stats: GroupRuleStats,
) -> GroupImportInspection {
    GroupImportInspection {
        format: GroupImportFormat::Native,
        remarks: None,
        domain_strategy: None,
        domain_strategy4_singbox: None,
        url: None,
        rules,
        stats,
    }
}

pub(crate) struct NativeDualInspection {
    pub personal_rules: Vec<ImportRule>,
    pub group: Result<GroupImportInspection, GroupCodecError>,
    pub prefer_personal: bool,
}

pub(crate) fn inspect_native_dual(input: &str) -> Result<NativeDualInspection, GroupCodecError> {
    let rules = parse_group_rules(input)?;
    let mut personal_rules = Vec::with_capacity(rules.len());
    let mut stats = GroupRuleStats {
        total: rules.len(),
        ..GroupRuleStats::default()
    };
    let mut first_error = None;
    let mut prefer_personal = false;
    for (index, raw) in rules.iter().enumerate() {
        let parsed = serde_json::from_str::<ParsedRule>(raw.get()).ok();
        let row = parsed.as_ref().map_or(&Value::Null, |value| &value.row);
        let personal_rule = preview_rule(index, row);
        if rules.len() == 1 && !personal_rule.entries.is_empty() {
            prefer_personal = candidate_domains(row).is_ok_and(|domains| {
                domains
                    .iter()
                    .filter_map(Value::as_str)
                    .all(|domain| !domain.trim().eq_ignore_ascii_case("geosite:gfw"))
            });
        }
        personal_rules.push(personal_rule);
        if let Some(metadata) = parsed.and_then(|value| value.metadata) {
            accumulate_stats(&mut stats, metadata);
        } else {
            first_error.get_or_insert(GroupCodecError::InvalidRule { index: index + 1 });
        }
    }
    let group = match first_error {
        Some(error) => Err(error),
        None => Ok(native_group_inspection(rules, stats)),
    };
    Ok(NativeDualInspection {
        personal_rules,
        group,
        prefer_personal,
    })
}

pub fn parse_group_rules(input: &str) -> Result<Vec<Box<RawValue>>, GroupCodecError> {
    check_size(input.len())?;
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let rules: Vec<Box<RawValue>> =
        serde_json::from_str(input).map_err(|_| GroupCodecError::InvalidJson)?;
    if rules.len() > MAX_GROUP_RULES {
        return Err(GroupCodecError::TooManyRules);
    }
    Ok(rules)
}

pub fn group_rule_stats(rules: &[Box<RawValue>]) -> Result<GroupRuleStats, GroupCodecError> {
    if rules.len() > MAX_GROUP_RULES {
        return Err(GroupCodecError::TooManyRules);
    }
    let mut stats = GroupRuleStats {
        total: rules.len(),
        ..GroupRuleStats::default()
    };
    for (index, rule) in rules.iter().enumerate() {
        let metadata = serde_json::from_str::<ParsedRule>(rule.get())
            .ok()
            .and_then(|value| value.metadata)
            .ok_or(GroupCodecError::InvalidRule { index: index + 1 })?;
        accumulate_stats(&mut stats, metadata);
    }
    Ok(stats)
}

fn accumulate_stats(stats: &mut GroupRuleStats, metadata: RuleMetadata) {
    if !metadata.enabled {
        stats.disabled += 1;
        return;
    }
    match metadata.outbound.as_deref() {
        Some("proxy") => stats.proxy += 1,
        Some("direct") => stats.direct += 1,
        Some("block") => stats.block += 1,
        _ => stats.other += 1,
    }
}

struct RuleMetadata {
    enabled: bool,
    outbound: Option<String>,
}

struct ParsedRule {
    row: Value,
    metadata: Option<RuleMetadata>,
}

impl<'de> Deserialize<'de> for ParsedRule {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RuleVisitor;

        impl<'de> de::Visitor<'de> for RuleVisitor {
            type Value = ParsedRule;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a v2rayN rule object")
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut fields: A,
            ) -> Result<Self::Value, A::Error> {
                let mut row = Map::new();
                let mut metadata = RuleMetadata {
                    enabled: true,
                    outbound: None,
                };
                let mut known = HashSet::new();
                let mut valid = true;
                while let Some(name) = fields.next_key::<String>()? {
                    let lower = name.to_ascii_lowercase();
                    let recognized = matches!(
                        lower.as_str(),
                        "enabled"
                            | "outboundtag"
                            | "ruletype"
                            | "id"
                            | "type"
                            | "port"
                            | "network"
                            | "remarks"
                            | "inboundtag"
                            | "ip"
                            | "domain"
                            | "protocol"
                            | "process"
                    );
                    if !recognized {
                        fields.next_value::<de::IgnoredAny>()?;
                        // The personal preview still rejects a row with unknown constraints.
                        row.insert(name, Value::Null);
                        continue;
                    }
                    let value: Value = fields.next_value()?;
                    let field_valid = match lower.as_str() {
                        "enabled" => {
                            metadata.enabled = value.as_bool().unwrap_or(true);
                            value.is_boolean()
                        }
                        "outboundtag" => {
                            metadata.outbound = value.as_str().map(str::to_owned);
                            value.is_null() || value.is_string()
                        }
                        "ruletype" => {
                            value.is_null()
                                || value
                                    .as_i64()
                                    .is_some_and(|value| i32::try_from(value).is_ok())
                        }
                        "inboundtag" | "ip" | "domain" | "protocol" | "process" => {
                            value.is_null()
                                || value
                                    .as_array()
                                    .is_some_and(|items| items.iter().all(Value::is_string))
                        }
                        _ => value.is_null() || value.is_string(),
                    };
                    valid &= known.insert(lower) && field_valid;
                    row.insert(name, value);
                }
                Ok(ParsedRule {
                    row: Value::Object(row),
                    metadata: valid.then_some(metadata),
                })
            }
        }

        deserializer.deserialize_map(RuleVisitor)
    }
}

pub fn render_routing_group(
    format: GroupExportFormat,
    remarks: &str,
    domain_strategy: Option<&str>,
    domain_strategy4_singbox: Option<&str>,
    url: Option<&str>,
    rules: &[Box<RawValue>],
) -> Result<Vec<u8>, GroupCodecError> {
    group_rule_stats(rules)?;
    let bytes = match format {
        GroupExportFormat::Package => {
            let remarks = if remarks.trim().is_empty() {
                "未命名方案"
            } else {
                remarks
            };
            serde_json::to_vec_pretty(&Package {
                format: ROUTING_GROUP_MARKER,
                schema_version: SCHEMA_VERSION,
                group: GroupSettings {
                    remarks,
                    domain_strategy,
                    domain_strategy4_singbox,
                    url: portable_url(url),
                    rules,
                },
            })
        }
        GroupExportFormat::Native => serde_json::to_vec_pretty(rules),
    }
    .map_err(GroupCodecError::Render)?;
    check_size(bytes.len())?;
    Ok(bytes)
}

fn portable_url(value: Option<&str>) -> Option<&str> {
    let value = value?.trim();
    if value.is_empty() {
        return Some("");
    }
    let (scheme, _) = value.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let url = Url::parse(value).ok()?;
    url.has_host().then_some(value)
}

fn check_size(size: usize) -> Result<(), GroupCodecError> {
    if size > MAX_IMPORT_BYTES {
        return Err(GroupCodecError::TooLarge);
    }
    Ok(())
}

pub fn group_export_file_name(remarks: &str) -> String {
    let mut stem = String::new();
    let mut units = 0;
    for ch in remarks.trim_start().chars() {
        let safe = if ch.is_control()
            || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        {
            '_'
        } else {
            ch
        };
        units += safe.len_utf16();
        if units > MAX_FILE_STEM_UTF16 {
            break;
        }
        stem.push(safe);
    }

    let stem = stem.trim_end_matches([' ', '.']);
    if stem.is_empty() {
        return "v2rayN-routing.json".into();
    }
    if is_windows_device_name(stem) {
        return format!("_{stem}.json");
    }
    format!("{stem}.json")
}

fn is_windows_device_name(stem: &str) -> bool {
    let prefix = stem
        .split('.')
        .next()
        .unwrap_or(stem)
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        prefix.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|device| {
        prefix.strip_prefix(device).is_some_and(|number| {
            matches!(
                number,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NATIVE: &str = r#"[
      {"Id":"one","OutboundTag":"proxy","Domain":["regexp:^abc","geosite:gfw"],"Custom":{"opaque":true}},
      {"outboundTag":"direct","Port":"80,443","Enabled":true},
      {"OutboundTag":"block","Ip":["geoip:private"]},
      {"OutboundTag":"dns","Process":["C:\\Tools\\Client.exe"],"RuleType":2},
      {"OutboundTag":"proxy","Enabled":false,"Type":null}
    ]"#;

    #[test]
    fn round_trips_original_rules_in_both_formats() {
        let native = inspect_routing_group_bytes(NATIVE.as_bytes()).unwrap();
        assert_eq!(native.format, GroupImportFormat::Native);
        assert_eq!(
            native.stats,
            GroupRuleStats {
                total: 5,
                proxy: 1,
                direct: 1,
                block: 1,
                other: 1,
                disabled: 1
            },
        );
        for format in [GroupExportFormat::Package, GroupExportFormat::Native] {
            let bytes = render_routing_group(
                format,
                "规则组",
                Some("AsIs"),
                Some("prefer_ipv4"),
                Some("https://example.com/routing.json"),
                &native.rules,
            )
            .unwrap();
            let mut bom = b"\xef\xbb\xbf".to_vec();
            bom.extend(bytes);
            let imported = inspect_routing_group_bytes(&bom).unwrap();
            assert_eq!(imported.stats, native.stats);
            assert!(
                native
                    .rules
                    .iter()
                    .zip(&imported.rules)
                    .all(|(left, right)| left.get() == right.get())
            );
            if matches!(format, GroupExportFormat::Package) {
                assert_eq!(imported.remarks.as_deref(), Some("规则组"));
                assert_eq!(imported.domain_strategy.as_deref(), Some("AsIs"));
                assert_eq!(
                    imported.domain_strategy4_singbox.as_deref(),
                    Some("prefer_ipv4")
                );
                assert_eq!(
                    imported.url.as_deref(),
                    Some("https://example.com/routing.json")
                );
            }
            let preview = serde_json::to_string(&imported).unwrap();
            assert!(!preview.contains("example.com"));
            assert!(!preview.contains("Client.exe"));
            assert!(!preview.contains("opaque"));
        }
    }

    #[test]
    fn validates_native_types_and_does_not_treat_other_objects_as_group_packages() {
        for input in [
            b"null".as_slice(),
            b"{}",
            br#"{"format":"gfw-list-manager","schemaVersion":1,"entries":[]}"#,
            br#"{"format":"gfw-list-manager-routing-group","schemaVersion":2,"group":{"remarks":"test","rules":[]}}"#,
            br#"{"format":"gfw-list-manager-routing-group","schemaVersion":1,"group":{"remarks":"  ","rules":[]}}"#,
            br#"{"format":"gfw-list-manager-routing-group","schemaVersion":1,"group":{"remarks":"test","rules":{}}}"#,
            br#"[null]"#,
            br#"[[1]]"#,
            br#"[{"Domain":["example.org",42]}]"#,
            br#"[{"Enabled":null}]"#,
            br#"[{"Enabled":"no","Enabled":true}]"#,
            br#"[{"OutboundTag":"proxy","outboundTag":"direct"}]"#,
            br#"[{"RuleType":"Routing"}]"#,
            &[0xff],
        ] {
            assert!(inspect_routing_group_bytes(input).is_err(), "{input:?}");
        }
        assert!(
            inspect_routing_group_bytes(
                br#"[{"domain":null,"RuleType":null,"Extension":{"Type":1}}]"#
            )
            .is_ok()
        );
        assert!(inspect_routing_group_bytes(b"[]").unwrap().rules.is_empty());
    }

    #[test]
    fn enforces_input_size_and_rule_count() {
        assert!(matches!(
            inspect_routing_group_bytes(&vec![b' '; MAX_IMPORT_BYTES + 1]),
            Err(GroupCodecError::TooLarge)
        ));
        let rows = format!("[{}{{}}]", "{},".repeat(MAX_GROUP_RULES));
        assert!(matches!(
            parse_group_rules(&rows),
            Err(GroupCodecError::TooManyRules)
        ));
    }

    #[test]
    fn keeps_only_portable_policy_and_ignores_db_metadata() {
        let input = br#"{
          "format":"gfw-list-manager-routing-group","schemaVersion":1,
          "group":{"remarks":"route","domainStrategy":"AsIs","url":"C:\\Users\\private\\rules.json",
            "id":"current","customIcon":"C:\\Users\\private\\icon.ico","locked":true,
            "customRulesetPath4Singbox":"private.json","rules":[{"OutboundTag":"direct"}]}}"#;
        let inspected = inspect_routing_group_bytes(input).unwrap();
        assert!(inspected.url.is_none());
        let bytes = render_routing_group(
            GroupExportFormat::Package,
            "route",
            inspected.domain_strategy.as_deref(),
            None,
            Some("file:///C:/private/other.json"),
            &inspected.rules,
        )
        .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let group = body["group"].as_object().unwrap();
        assert_eq!(group.len(), 3);
        assert!(!group.contains_key("url"));
    }

    #[test]
    fn constructs_windows_safe_names() {
        assert_eq!(group_export_file_name("A/B:C* "), "A_B_C_.json");
        assert_eq!(group_export_file_name(" .. ."), "v2rayN-routing.json");
        assert_eq!(group_export_file_name("CON.txt"), "_CON.txt.json");
        assert_eq!(group_export_file_name("lpt²"), "_lpt².json");
        assert_eq!(group_export_file_name("我的方案"), "我的方案.json");
        assert!(
            group_export_file_name(&"💾".repeat(200))
                .encode_utf16()
                .count()
                <= 200
        );
    }
}

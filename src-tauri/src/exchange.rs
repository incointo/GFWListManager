use crate::domain::{
    BatchPreview, DomainAdjustment, Entry, ImportRule, LineError, MatchKind, PreviewOptions,
    RootSuggestion, list_v2rayn_rules, normalize_rule_host, preview_input_line,
};
use crate::group_exchange::{
    GroupCodecError, GroupImportInspection, ROUTING_GROUP_MARKER, inspect_group_package,
    inspect_native_dual,
};
use crate::ruleset::{canonical_entries, parse_ruleset, render_ruleset};
use crate::store::{StoreError, persist, stage};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::json;
use std::collections::HashSet;
use std::net::Ipv6Addr;
use std::path::Path;

pub const MAX_IMPORT_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const STANDARD_MARKER: &str = "gfw-list-manager";
const STANDARD_VERSION: u64 = 1;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportFormat {
    StandardJson,
    PlainText,
    SingBox,
    V2rayn,
}

impl ExportFormat {
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::StandardJson => "gfw-list.json",
            Self::PlainText => "gfw-list.txt",
            Self::SingBox => "personal-proxy.json",
            Self::V2rayn => "gfw-v2rayn-routing.json",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::PlainText => "txt",
            _ => "json",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportFormat {
    StandardJson,
    PlainText,
    SingBox,
    V2rayn,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportInspection {
    pub format: ImportFormat,
    pub entries: Vec<Entry>,
    pub errors: Vec<LineError>,
    pub adjustments: Vec<DomainAdjustment>,
    pub suggestions: Vec<RootSuggestion>,
    pub rules: Vec<ImportRule>,
    pub has_unprefixed_lines: bool,
}

impl ImportInspection {
    fn empty(format: ImportFormat) -> Self {
        Self {
            format,
            entries: Vec::new(),
            errors: Vec::new(),
            adjustments: Vec::new(),
            suggestions: Vec::new(),
            rules: Vec::new(),
            has_unprefixed_lines: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ExchangeError {
    #[error("规则文件必须使用 UTF-8 编码。")]
    InvalidEncoding,
    #[error("导入或导出的规则文件不能超过 4 MB。")]
    TooLarge,
    #[error("JSON 格式无效，请检查文件内容。")]
    InvalidJson,
    #[error("无法识别此 JSON。请选择标准名单、sing-box 规则集或 v2rayN 路由规则。")]
    UnknownJsonFormat,
    #[error("这是路由组完整包。请在顶栏点「导入」并导入路由组。")]
    RoutingGroupPackage,
    #[error("此文件的标准名单版本不受支持。")]
    UnsupportedStandardVersion,
    #[error("标准名单 JSON 的条目或字段无效。")]
    InvalidStandardList,
    #[error("名单包含无效或未规范化的域名。")]
    InvalidDomain,
    #[error("sing-box 规则集必须使用版本 3，并仅包含精确域名或域名后缀。")]
    InvalidRuleSet,
    #[error("无法生成导出文件。")]
    Render(#[source] serde_json::Error),
    #[error("请选择有效的保存文件名。")]
    InvalidDestination,
    #[error("无法保存导出文件。请确认文件未被占用且保存目录可写。")]
    Write(#[from] StoreError),
}

#[derive(Deserialize)]
struct JsonHeader {
    format: Option<String>,
    version: Option<IgnoredAny>,
    rules: Option<IgnoredAny>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StandardList<F, E> {
    format: F,
    schema_version: u64,
    entries: E,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StandardEntry {
    host: String,
    match_kind: MatchKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UnifiedImportKind {
    PersonalOnly,
    GroupOnly,
    DualV2rayn,
}

#[derive(Debug)]
pub struct UnifiedImportInspection {
    pub kind: UnifiedImportKind,
    pub personal: Option<ImportInspection>,
    pub group: Option<GroupImportInspection>,
    pub prefer_personal: bool,
    pub group_error: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum UnifiedImportError {
    #[error(transparent)]
    Personal(#[from] ExchangeError),
    #[error(transparent)]
    Group(#[from] GroupCodecError),
}

enum ImportDocument<'a> {
    Native(&'a str),
    Json(&'a str, JsonHeader),
    Text(&'a str),
}

fn detect_import_document(bytes: &[u8]) -> Result<ImportDocument<'_>, ExchangeError> {
    check_size(bytes)?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let input = std::str::from_utf8(bytes).map_err(|_| ExchangeError::InvalidEncoding)?;
    let prefix = input.trim_start();
    if prefix.starts_with('[') && !starts_with_ipv6(prefix) {
        return Ok(ImportDocument::Native(input));
    }
    if prefix.starts_with('{') {
        let header = serde_json::from_str(input).map_err(|_| ExchangeError::InvalidJson)?;
        return Ok(ImportDocument::Json(input, header));
    }
    if prefix.starts_with('"') {
        return Err(ExchangeError::UnknownJsonFormat);
    }
    Ok(ImportDocument::Text(input))
}

pub fn inspect_import_bytes(
    bytes: &[u8],
    options: PreviewOptions,
) -> Result<ImportInspection, ExchangeError> {
    match detect_import_document(bytes)? {
        ImportDocument::Native(input) => {
            let rules = list_v2rayn_rules(input).map_err(|_| ExchangeError::InvalidJson)?;
            Ok(ImportInspection {
                rules,
                ..ImportInspection::empty(ImportFormat::V2rayn)
            })
        }
        ImportDocument::Json(input, header) => inspect_json_object(input, header),
        ImportDocument::Text(input) => Ok(inspect_text(input, options)),
    }
}

pub fn inspect_unified_import_bytes(
    bytes: &[u8],
    options: PreviewOptions,
) -> Result<UnifiedImportInspection, UnifiedImportError> {
    let personal = match detect_import_document(bytes)? {
        ImportDocument::Native(input) => {
            let native = inspect_native_dual(input)?;
            let (group, group_error) = match native.group {
                Ok(group) => (Some(group), None),
                Err(error)
                    if native
                        .personal_rules
                        .iter()
                        .any(|rule| !rule.entries.is_empty()) =>
                {
                    (None, Some(error.to_string()))
                }
                Err(error) => return Err(error.into()),
            };
            return Ok(UnifiedImportInspection {
                kind: UnifiedImportKind::DualV2rayn,
                personal: Some(ImportInspection {
                    rules: native.personal_rules,
                    ..ImportInspection::empty(ImportFormat::V2rayn)
                }),
                group,
                prefer_personal: native.prefer_personal,
                group_error,
            });
        }
        ImportDocument::Json(input, header)
            if header.format.as_deref() == Some(ROUTING_GROUP_MARKER) =>
        {
            return Ok(UnifiedImportInspection {
                kind: UnifiedImportKind::GroupOnly,
                personal: None,
                group: Some(inspect_group_package(input)?),
                prefer_personal: false,
                group_error: None,
            });
        }
        ImportDocument::Json(input, header) => inspect_json_object(input, header)?,
        ImportDocument::Text(input) => inspect_text(input, options),
    };
    Ok(UnifiedImportInspection {
        kind: UnifiedImportKind::PersonalOnly,
        personal: Some(personal),
        group: None,
        prefer_personal: true,
        group_error: None,
    })
}

fn starts_with_ipv6(input: &str) -> bool {
    input
        .strip_prefix('[')
        .and_then(|input| input.split_once(']'))
        .is_some_and(|(host, _)| host.parse::<Ipv6Addr>().is_ok())
}

fn inspect_json_object(input: &str, header: JsonHeader) -> Result<ImportInspection, ExchangeError> {
    let (format, entries) = match header.format.as_deref() {
        Some(ROUTING_GROUP_MARKER) => return Err(ExchangeError::RoutingGroupPackage),
        Some(STANDARD_MARKER) => {
            let list: StandardList<String, Vec<StandardEntry>> =
                serde_json::from_str(input).map_err(|_| ExchangeError::InvalidStandardList)?;
            if list.schema_version != STANDARD_VERSION {
                return Err(ExchangeError::UnsupportedStandardVersion);
            }
            let entries = list
                .entries
                .into_iter()
                .map(|entry| Entry {
                    host: entry.host,
                    match_kind: entry.match_kind,
                })
                .collect();
            let entries = canonical_entries(entries).map_err(|_| ExchangeError::InvalidDomain)?;
            (ImportFormat::StandardJson, entries)
        }
        None if header.version.is_some() && header.rules.is_some() => {
            let entries =
                parse_ruleset(input.as_bytes()).map_err(|_| ExchangeError::InvalidRuleSet)?;
            (ImportFormat::SingBox, entries)
        }
        _ => return Err(ExchangeError::UnknownJsonFormat),
    };
    Ok(ImportInspection {
        entries,
        ..ImportInspection::empty(format)
    })
}

fn inspect_text(input: &str, options: PreviewOptions) -> ImportInspection {
    let mut batch = BatchPreview::default();
    let mut seen = HashSet::new();
    let mut has_unprefixed_lines = false;
    for (index, value) in input.lines().enumerate() {
        let value = value.trim();
        if value.is_empty() || value.starts_with('#') || value.starts_with("//") {
            continue;
        }
        let line = index + 1;
        let prefixed = value
            .split_once(':')
            .and_then(|(prefix, host)| match prefix {
                "full" => Some((MatchKind::Exact, host)),
                "domain" => Some((MatchKind::Suffix, host)),
                _ => None,
            });
        let entry = match prefixed {
            Some((match_kind, host)) => {
                normalize_rule_host(host).map(|host| Entry { host, match_kind })
            }
            None => {
                has_unprefixed_lines = true;
                preview_input_line(value, line, options, &mut batch)
            }
        };
        match entry {
            Ok(entry) if seen.insert(entry.clone()) => batch.entries.push(entry),
            Ok(_) => {}
            Err(error) => batch.errors.push(LineError {
                line,
                message: error.to_string(),
            }),
        }
    }
    ImportInspection {
        format: ImportFormat::PlainText,
        entries: batch.entries,
        errors: batch.errors,
        adjustments: batch.adjustments,
        suggestions: batch.suggestions,
        rules: Vec::new(),
        has_unprefixed_lines,
    }
}

pub fn render_export(entries: &[Entry], format: ExportFormat) -> Result<Vec<u8>, ExchangeError> {
    let canonical =
        || canonical_entries(entries.to_vec()).map_err(|_| ExchangeError::InvalidDomain);
    let bytes = match format {
        ExportFormat::StandardJson => serde_json::to_vec_pretty(&StandardList {
            format: STANDARD_MARKER,
            schema_version: STANDARD_VERSION,
            entries: canonical()?,
        })
        .map_err(ExchangeError::Render)?,
        ExportFormat::PlainText => {
            let mut output =
                String::from("# GFW 名单管理器\n# full 为精确匹配，domain 为包含子域\n");
            for entry in canonical()? {
                output.push_str(pattern_prefix(entry.match_kind));
                output.push_str(&entry.host);
                output.push('\n');
            }
            output.into_bytes()
        }
        ExportFormat::SingBox => {
            render_ruleset(entries).map_err(|_| ExchangeError::InvalidDomain)?
        }
        ExportFormat::V2rayn => {
            let entries = canonical()?;
            if entries.is_empty() {
                return Ok(b"[]".to_vec());
            }
            let patterns = entries
                .into_iter()
                .map(|entry| format!("{}{}", pattern_prefix(entry.match_kind), entry.host))
                .collect::<Vec<_>>();
            serde_json::to_vec_pretty(&[json!({
                "Type": "field",
                "OutboundTag": "proxy",
                "Domain": patterns,
                "Enabled": true,
                "Remarks": "GFW 名单管理器",
                "RuleType": 0,
            })])
            .map_err(ExchangeError::Render)?
        }
    };
    check_size(&bytes)?;
    Ok(bytes)
}

fn pattern_prefix(kind: MatchKind) -> &'static str {
    match kind {
        MatchKind::Exact => "full:",
        MatchKind::Suffix => "domain:",
    }
}

fn check_size(bytes: &[u8]) -> Result<(), ExchangeError> {
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err(ExchangeError::TooLarge);
    }
    Ok(())
}

pub fn write_export_file(path: &Path, bytes: &[u8]) -> Result<(), ExchangeError> {
    check_size(bytes)?;
    if path.file_name().is_none() || path.parent().is_none() {
        return Err(ExchangeError::InvalidDestination);
    }
    // The native save dialog owns target and overwrite confirmation. Replace in one rename.
    Ok(persist(stage(path, bytes)?, path, true)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Entry, MatchKind, PreviewOptions};
    use std::fs;

    const OPTIONS: PreviewOptions = PreviewOptions {
        match_kind: MatchKind::Suffix,
        strip_www: true,
    };

    fn entry(host: &str, match_kind: MatchKind) -> Entry {
        Entry {
            host: host.into(),
            match_kind,
        }
    }

    #[test]
    fn route_group_packages_redirect_to_the_group_import() {
        let input = br#"{"format":"gfw-list-manager-routing-group","schemaVersion":1,"group":{"remarks":"Group","rules":[]}}"#;
        let error = inspect_import_bytes(input, OPTIONS).unwrap_err();
        assert!(error.to_string().contains("导入路由组"));
    }

    #[test]
    fn unified_import_detects_all_formats_and_produces_two_native_views() {
        let rows = br#"[{"oUtBoUnDtAg":"proxy","dOmAiN":["full:first.example","domain:second.example"],"Id":null}]"#;
        let inspection = inspect_unified_import_bytes(rows, OPTIONS).unwrap();
        assert_eq!(inspection.kind, UnifiedImportKind::DualV2rayn);
        assert!(inspection.prefer_personal);
        assert!(inspection.group_error.is_none());
        assert_eq!(
            inspection.personal.unwrap().rules[0].entries,
            [
                entry("first.example", MatchKind::Exact),
                entry("second.example", MatchKind::Suffix),
            ]
        );
        let group = inspection.group.unwrap();
        assert_eq!(group.stats.proxy, 1);
        assert_eq!(
            group.rules[0].get(),
            std::str::from_utf8(&rows[1..rows.len() - 1]).unwrap(),
        );

        for (source, format) in [
            (
                b"\xef\xbb\xbfwww.example.com\n".as_slice(),
                ImportFormat::PlainText,
            ),
            (
                br#"{"format":"gfw-list-manager","schemaVersion":1,"entries":[]}"#,
                ImportFormat::StandardJson,
            ),
            (br#"{"version":3,"rules":[]}"#, ImportFormat::SingBox),
        ] {
            let inspection = inspect_unified_import_bytes(source, OPTIONS).unwrap();
            assert_eq!(inspection.kind, UnifiedImportKind::PersonalOnly);
            assert_eq!(inspection.personal.unwrap().format, format);
            assert!(inspection.group.is_none());
        }

        let package = br#"{"format":"gfw-list-manager-routing-group","schemaVersion":1,"group":{"remarks":"Group","rules":[]}}"#;
        let inspection = inspect_unified_import_bytes(package, OPTIONS).unwrap();
        assert_eq!(inspection.kind, UnifiedImportKind::GroupOnly);
        assert_eq!(inspection.group.unwrap().remarks.as_deref(), Some("Group"));
        assert!(inspection.personal.is_none());
    }

    #[test]
    fn unified_import_defaults_to_group_for_nonpersonal_native_rules() {
        for input in [
            "[]",
            r#"[{"OutboundTag":"proxy","Domain":["full:one.example"]},{"OutboundTag":"proxy","Domain":["full:two.example"]}]"#,
            r#"[{"OutboundTag":"proxy","Domain":["geosite:gfw","full:one.example"]}]"#,
            r#"[{"OutboundTag":"proxy","Domain":["GEOSITE:GFW","full:one.example"]}]"#,
            r#"[{"OutboundTag":"proxy","Domain":["geosite:gfw"]}]"#,
            r#"[{"OutboundTag":"direct","Domain":["domain:one.example"]}]"#,
            r#"[{"OutboundTag":"block","Domain":["domain:one.example"]}]"#,
            r#"[{"OutboundTag":"proxy","Domain":["domain:one.example"],"Port":"443"}]"#,
            r#"[{"OutboundTag":"proxy","Domain":["domain:one.example"],"Ip":["geoip:gfw"]}]"#,
            r#"[{"OutboundTag":"proxy","Domain":["domain:one.example"],"Process":["curl.exe"]}]"#,
            r#"[{"OutboundTag":"proxy","Domain":["domain:one.example"],"RuleType":2}]"#,
            r#"[{"OutboundTag":"proxy","Domain":["domain:one.example"],"Enabled":false}]"#,
        ] {
            let inspection = inspect_unified_import_bytes(input.as_bytes(), OPTIONS).unwrap();
            assert_eq!(inspection.kind, UnifiedImportKind::DualV2rayn);
            assert_eq!(inspection.personal.unwrap().format, ImportFormat::V2rayn);
            assert!(inspection.group.is_some());
            assert!(!inspection.prefer_personal, "{input}");
        }
    }

    #[test]
    fn unified_import_keeps_legacy_selection_when_only_group_validation_fails() {
        let input = br#"[{"OutboundTag":"proxy","Domain":["full:one.example"],"RuleType":"ALL"}]"#;
        let inspection = inspect_unified_import_bytes(input, OPTIONS).unwrap();
        assert_eq!(inspection.kind, UnifiedImportKind::DualV2rayn);
        assert!(inspection.prefer_personal);
        assert!(inspection.group.is_none());
        assert!(inspection.group_error.unwrap().contains("第 1 条"));
        assert_eq!(
            inspection.personal.unwrap().rules[0].entries,
            [entry("one.example", MatchKind::Exact)]
        );

        let mixed = br#"[null,{"OutboundTag":"proxy","Domain":["full:one.example"]}]"#;
        let inspection = inspect_unified_import_bytes(mixed, OPTIONS).unwrap();
        assert!(inspection.group.is_none());
        let personal = inspection.personal.unwrap();
        assert!(personal.rules[0].entries.is_empty());
        assert_eq!(personal.rules[1].entries.len(), 1);

        for input in [
            b"[{".as_slice(),
            b"[null]",
            br#"[{"OutboundTag":"proxy","OutboundTag":"direct"}]"#,
            &[0xff],
        ] {
            assert!(
                inspect_unified_import_bytes(input, OPTIONS).is_err(),
                "{input:?}"
            );
        }
    }

    #[test]
    fn every_export_round_trips_matching_kinds_and_punycode() {
        let canonical = vec![
            entry("api.example.com", MatchKind::Exact),
            entry("xn--bcher-kva.de", MatchKind::Exact),
            entry("xn--bcher-kva.de", MatchKind::Suffix),
        ];
        let mut entries = canonical.iter().rev().cloned().collect::<Vec<_>>();
        entries.push(canonical[0].clone());
        for (format, expected) in [
            (ExportFormat::StandardJson, ImportFormat::StandardJson),
            (ExportFormat::PlainText, ImportFormat::PlainText),
            (ExportFormat::SingBox, ImportFormat::SingBox),
            (ExportFormat::V2rayn, ImportFormat::V2rayn),
        ] {
            let bytes = render_export(&entries, format).unwrap();
            assert_eq!(bytes, render_export(&canonical, format).unwrap());
            let inspected = inspect_import_bytes(&bytes, OPTIONS).unwrap();
            assert_eq!(inspected.format, expected);
            assert!(inspected.errors.is_empty());
            assert!(inspected.adjustments.is_empty());
            let imported = if matches!(expected, ImportFormat::V2rayn) {
                assert_eq!(inspected.rules.len(), 1);
                assert!(inspected.rules[0].skipped.is_empty());
                inspected
                    .rules
                    .into_iter()
                    .flat_map(|row| row.entries)
                    .collect()
            } else {
                inspected.entries
            };
            assert_eq!(imported, canonical);
        }
    }

    #[test]
    fn text_supports_bom_comments_mixed_prefixes_and_safe_www_stripping() {
        let bytes = b"\xef\xbb\xbf# Header\r\n\r\n  // Comment\r\nfull:WWW.Example.com\r\ndomain:WWW.Example.com\r\nhttps://www.example.com/path?token=hidden\r\nwww.co.uk\r\nexample.com\r\nfull:127.0.0.1\r\n*.test.example\r\nhost.lan\r\ndomain:example.com/path\r\n";
        let inspected = inspect_import_bytes(bytes, OPTIONS).unwrap();
        assert_eq!(inspected.format, ImportFormat::PlainText);
        assert_eq!(
            inspected.entries,
            [
                entry("www.example.com", MatchKind::Exact),
                entry("www.example.com", MatchKind::Suffix),
                entry("example.com", MatchKind::Suffix),
                entry("www.co.uk", MatchKind::Suffix),
            ],
        );
        assert!(inspected.has_unprefixed_lines);
        assert_eq!(inspected.adjustments.len(), 1);
        assert_eq!(inspected.adjustments[0].line, 6);
        assert_eq!(
            inspected
                .errors
                .iter()
                .map(|error| error.line)
                .collect::<Vec<_>>(),
            [9, 10, 11, 12],
        );
        assert!(
            !serde_json::to_string(&inspected)
                .unwrap()
                .contains("hidden")
        );

        let exact = inspect_import_bytes(
            bytes,
            PreviewOptions {
                match_kind: MatchKind::Exact,
                strip_www: true,
            },
        )
        .unwrap();
        assert!(exact.adjustments.is_empty());
        assert_eq!(exact.entries[0], entry("www.example.com", MatchKind::Exact));
        assert_eq!(
            exact.entries[1],
            entry("www.example.com", MatchKind::Suffix)
        );
        assert_eq!(exact.entries[2], entry("www.co.uk", MatchKind::Exact));
        assert!(
            !inspect_import_bytes(b"# comment\nfull:example.com", OPTIONS)
                .unwrap()
                .has_unprefixed_lines
        );
    }

    #[test]
    fn empty_exports_use_safe_formats_and_still_import() {
        assert_eq!(render_export(&[], ExportFormat::V2rayn).unwrap(), b"[]");
        assert_eq!(
            render_export(&[], ExportFormat::SingBox).unwrap(),
            br#"{"version":3,"rules":[]}"#,
        );
        for format in [
            ExportFormat::StandardJson,
            ExportFormat::PlainText,
            ExportFormat::SingBox,
            ExportFormat::V2rayn,
        ] {
            let bytes = render_export(&[], format).unwrap();
            let mut with_bom = b"\xef\xbb\xbf".to_vec();
            with_bom.extend(bytes);
            let inspected = inspect_import_bytes(&with_bom, OPTIONS).unwrap();
            assert!(inspected.entries.is_empty());
            assert!(inspected.errors.is_empty());
            assert!(inspected.rules.is_empty());
        }
    }

    #[test]
    fn rejects_malformed_unsupported_unbounded_and_invalid_json() {
        for input in [
            r#" { "format":"gfw-list-manager","schemaVersion":1,"entries": ["#,
            r#"["#,
            r#"{ "format":"gfw-list-manager","schemaVersion":2,"entries":[] }"#,
            r#"{ "format":"gfw-list-manager","schemaVersion":1,"entries":[],"other":false }"#,
            r#"{ "format":"gfw-list-manager","schemaVersion":1,"entries":[{"host":"example.com","matchKind":"exact","other":1}] }"#,
            r#"{ "format":"gfw-list-manager","schemaVersion":1,"entries":[{"host":"www.Example.com","matchKind":"suffix"}] }"#,
            r#"{ "format":"gfw-list-manager","schemaVersion":1,"entries":[{"host":"host.lan","matchKind":"suffix"}] }"#,
            r#"{ "format":"gfw-list-manager","schemaVersion":1,"entries":[{"host":"https://example.com/","matchKind":"exact"}] }"#,
            r#"{ "format":"gfw-list-manager","schemaVersion":1,"entries":[{"host":"example.com","matchKind":"regexp"}] }"#,
            r#"{"version":7,"rules":[]}"#,
            r#"{"version":3,"rules":[],"extra":true}"#,
            r#"{"version":3,"rules":[{"domain_regex":[".*"]}]}"#,
            r#"{"unknown":"https://user:pass@example.com/"}"#,
        ] {
            let error = inspect_import_bytes(input.as_bytes(), OPTIONS).unwrap_err();
            assert!(!error.to_string().contains("https://"), "{input}");
        }

        assert!(inspect_import_bytes(&[0xff], OPTIONS).is_err());
        assert!(matches!(
            inspect_import_bytes(&vec![b'#'; MAX_IMPORT_BYTES + 1], OPTIONS),
            Err(ExchangeError::TooLarge)
        ));
        assert!(inspect_import_bytes(&vec![b'#'; MAX_IMPORT_BYTES], OPTIONS).is_ok());
        for format in [
            ExportFormat::StandardJson,
            ExportFormat::PlainText,
            ExportFormat::SingBox,
            ExportFormat::V2rayn,
        ] {
            assert!(render_export(&[entry("127.0.0.1", MatchKind::Exact)], format).is_err());
        }
    }

    #[test]
    fn bracketed_ipv6_remains_a_line_error_in_a_plain_list() {
        let inspected =
            inspect_import_bytes(b"[2001:db8::1]\r\nhttps://www.example.com", OPTIONS).unwrap();
        assert_eq!(inspected.format, ImportFormat::PlainText);
        assert_eq!(inspected.entries, [entry("example.com", MatchKind::Suffix)]);
        assert_eq!(inspected.errors.len(), 1);
        assert_eq!(inspected.errors[0].line, 1);
    }

    #[test]
    fn generated_backups_remain_within_the_import_limit() {
        let label = "a".repeat(63);
        let entries = (0..20_000)
            .map(|index| Entry {
                host: format!("entry{index}.{label}.{label}.{label}.test"),
                match_kind: MatchKind::Suffix,
            })
            .collect::<Vec<_>>();
        assert!(matches!(
            render_export(&entries, ExportFormat::StandardJson),
            Err(ExchangeError::TooLarge)
        ));
    }

    #[test]
    fn export_publishes_and_replaces_complete_files() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("测试名单.json");
        write_export_file(&target, b"first").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");
        write_export_file(&target, b"updated").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"updated");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn failed_export_keeps_an_existing_file_and_cleans_up_the_temporary_file() {
        use std::os::windows::fs::OpenOptionsExt;

        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("existing.json");
        fs::write(&target, b"existing backup").unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&target)
            .unwrap();
        assert!(write_export_file(&target, b"updated").is_err());
        drop(lock);
        assert_eq!(fs::read(&target).unwrap(), b"existing backup");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}

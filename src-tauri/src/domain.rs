use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;
use url::{Host, Url};

#[derive(Debug, PartialEq, Eq)]
pub struct InputError(&'static str);

impl fmt::Display for InputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for InputError {}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub host: String,
    pub match_kind: MatchKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    Exact,
    Suffix,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LineError {
    pub line: usize,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchPreview {
    pub entries: Vec<Entry>,
    pub errors: Vec<LineError>,
    pub adjustments: Vec<DomainAdjustment>,
    pub suggestions: Vec<RootSuggestion>,
}

#[derive(Debug, Clone, Copy)]
pub struct PreviewOptions {
    pub match_kind: MatchKind,
    pub strip_www: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainAdjustment {
    pub line: usize,
    pub original_host: String,
    pub normalized_host: String,
    pub reason: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RootSuggestion {
    pub line: usize,
    pub original_host: String,
    pub suggested_root: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRule {
    pub index: usize,
    pub label: String,
    pub entries: Vec<Entry>,
    pub skipped: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub entries: Vec<Entry>,
    pub skipped: Vec<String>,
}

pub fn normalize_domain(input: &str) -> Result<String, InputError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(InputError("请输入域名或网址。"));
    }
    if input.chars().any(char::is_control) {
        return Err(InputError("网址中不能包含控制字符。"));
    }

    let scheme = input
        .split_once("://")
        .filter(|(scheme, _)| !scheme.contains(['/', '?', '#', '\\']));
    let (authority_start, url) = match scheme {
        Some((scheme, rest))
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            (rest, Url::parse(input))
        }
        Some(_) => return Err(InputError("网址必须使用 HTTP 或 HTTPS。")),
        None => (input, Url::parse(&format!("https://{input}"))),
    };

    let authority = authority_start.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err(InputError("网址不能包含账号或密码。"));
    }
    if authority.is_empty()
        || authority.ends_with(':')
        || authority.contains('\\')
        || authority.chars().any(char::is_whitespace)
    {
        return Err(InputError("请输入有效的主机名。"));
    }

    let url = url.map_err(|_| InputError("请输入有效的域名或网址。"))?;
    let Some(Host::Domain(host)) = url.host() else {
        return Err(InputError("请输入域名，系统仅按域名匹配。"));
    };
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    if host.len() > 253
        || !host.contains('.')
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(InputError("请输入包含点号的有效域名，域名不能包含通配符。"));
    }

    const LOCAL_NAMES: [&str; 6] = [
        "local",
        "lan",
        "localhost",
        "localdomain",
        "internal",
        "home.arpa",
    ];
    if LOCAL_NAMES.iter().any(|name| {
        host == *name
            || host
                .strip_suffix(name)
                .is_some_and(|prefix| prefix.ends_with('.'))
    }) {
        return Err(InputError("个人代理名单不接受本地域名。"));
    }
    Ok(host)
}

pub fn preview_inputs(input: &str, options: PreviewOptions) -> BatchPreview {
    let mut preview = BatchPreview::default();
    let mut seen = HashSet::new();
    for (index, input_line) in input.lines().enumerate() {
        if input_line.trim().is_empty() {
            continue;
        }
        let line = index + 1;
        match preview_input_line(input_line, line, options, &mut preview) {
            Ok(entry) if seen.insert(entry.clone()) => preview.entries.push(entry),
            Ok(_) => {}
            Err(error) => preview.errors.push(LineError {
                line,
                message: error.to_string(),
            }),
        }
    }
    preview
}

pub(crate) fn preview_input_line(
    input: &str,
    line: usize,
    options: PreviewOptions,
    preview: &mut BatchPreview,
) -> Result<Entry, InputError> {
    let mut host = normalize_domain(input)?;
    if options.match_kind == MatchKind::Suffix {
        if let Some(rest) = host.strip_prefix("www.") {
            if options.strip_www && registrable_root(rest).is_some() {
                preview.adjustments.push(DomainAdjustment {
                    line,
                    original_host: host.clone(),
                    normalized_host: rest.to_owned(),
                    reason: "strip_www",
                });
                host = rest.to_owned();
            }
        } else if let Some(root) = registrable_root(&host).filter(|root| *root != host) {
            preview.suggestions.push(RootSuggestion {
                line,
                original_host: host.clone(),
                suggested_root: root.to_owned(),
            });
        }
    }
    Ok(Entry {
        host,
        match_kind: options.match_kind,
    })
}

fn registrable_root(host: &str) -> Option<&str> {
    let domain = psl::domain(host.as_bytes())?;
    if !domain.suffix().is_known() {
        return None;
    }
    std::str::from_utf8(domain.as_bytes()).ok()
}

pub fn list_v2rayn_rules(json: &str) -> Result<Vec<ImportRule>, InputError> {
    let rows = read_v2rayn_export(json)?;
    Ok(rows
        .iter()
        .enumerate()
        .map(|(index, row)| preview_rule(index, row))
        .collect())
}

pub fn parse_selected_v2rayn_rules(
    json: &str,
    selected: &[usize],
) -> Result<ImportPreview, InputError> {
    let rows = read_v2rayn_export(json)?;
    if selected.iter().any(|index| *index >= rows.len()) {
        return Err(InputError("所选规则超出导出文件中的规则范围。"));
    }

    let selected: HashSet<_> = selected.iter().copied().collect();
    let mut preview = ImportPreview::default();
    let mut seen = HashSet::new();
    for (index, row) in rows
        .iter()
        .enumerate()
        .filter(|(index, _)| selected.contains(index))
    {
        let rule = preview_rule(index, row);
        preview.entries.extend(
            rule.entries
                .into_iter()
                .filter(|entry| seen.insert(entry.clone())),
        );
        preview.skipped.extend(rule.skipped);
    }
    Ok(preview)
}

fn read_v2rayn_export(json: &str) -> Result<Vec<Value>, InputError> {
    let json = json.strip_prefix('\u{feff}').unwrap_or(json);
    serde_json::from_str(json).map_err(|_| InputError("请选择 v2rayN 导出的 JSON 规则数组。"))
}

pub(crate) fn preview_rule(index: usize, row: &Value) -> ImportRule {
    // Exported remarks and tag values can contain private paths or connection details.
    let label = format!("第 {} 条规则", index + 1);
    let mut rule = ImportRule {
        index,
        label,
        entries: Vec::new(),
        skipped: Vec::new(),
    };
    let domains = match candidate_domains(row) {
        Ok(domains) => domains,
        Err(reason) => {
            rule.skipped.push(format!("{}{reason}", rule.label));
            return rule;
        }
    };

    let mut seen = HashSet::new();
    for (index, domain) in domains.iter().enumerate() {
        match convert_pattern(domain) {
            Ok(entry) if seen.insert(entry.clone()) => rule.entries.push(entry),
            Ok(_) => {}
            Err(reason) => rule.skipped.push(format!(
                "{}中的第 {} 个域名项{reason}",
                rule.label,
                index + 1
            )),
        }
    }
    rule
}

pub(crate) fn candidate_domains(row: &Value) -> Result<&[Value], &'static str> {
    candidate_domains_with_bound_empty(row, false)
}

pub(crate) fn candidate_domains_with_bound_empty(
    row: &Value,
    allow_disabled_empty: bool,
) -> Result<&[Value], &'static str> {
    let fields = row.as_object().ok_or("的格式无效。")?;
    let mut seen = HashSet::new();
    let mut domains = None;
    let mut outbound_tag = None;
    let mut enabled = true;
    for (field, value) in fields {
        let field = field.to_ascii_lowercase();
        if !seen.insert(field.clone()) {
            return Err("包含重复字段。");
        }
        match field.as_str() {
            "enabled" => {
                enabled = value.as_bool().ok_or("已禁用或启用状态无效。")?;
                if !enabled && !allow_disabled_empty {
                    return Err("已禁用或启用状态无效。");
                }
            }
            "outboundtag" => outbound_tag = value.as_str(),
            "domain" => domains = value.as_array(),
            // The fixed managed rule applies to both routing and DNS.
            "ruletype"
                if !(value.is_null()
                    || value.as_u64() == Some(0)
                    || value
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case("all"))) =>
            {
                return Err("未同时应用于路由和 DNS。");
            }
            "port" | "network" if !value.is_null() && value.as_str() != Some("") => {
                return Err("包含端口或网络限制。");
            }
            "inboundtag" | "ip" | "protocol" | "process"
                if !value.is_null() && !value.as_array().is_some_and(Vec::is_empty) =>
            {
                return Err("包含入站、IP、协议或进程限制。");
            }
            "type" if !value.is_null() && !matches!(value.as_str(), Some("" | "field")) => {
                return Err("使用了无法转换的规则类型。");
            }
            "id" | "remarks" | "ruletype" | "port" | "network" | "inboundtag" | "ip"
            | "protocol" | "process" | "type" => {}
            _ => return Err("包含无法识别的字段。"),
        }
    }

    if outbound_tag != Some("proxy") {
        return Err("的出站需设为通用 proxy。");
    }
    domains
        .filter(|domains| enabled != domains.is_empty())
        .map(Vec::as_slice)
        .ok_or("未包含可读取的域名列表。")
}

pub(crate) fn convert_pattern(domain: &Value) -> Result<Entry, &'static str> {
    let (prefix, host) = domain
        .as_str()
        .and_then(|value| value.split_once(':'))
        .ok_or("不是精确或后缀匹配项。")?;
    let match_kind = match prefix {
        "full" => MatchKind::Exact,
        "domain" => MatchKind::Suffix,
        "geosite" | "ext" | "ext-domain" => return Err("引用了外部规则集。"),
        "regexp" | "regex" => return Err("使用正则表达式匹配。"),
        _ => return Err("不是精确或后缀匹配项。"),
    };
    let host = normalize_rule_host(host).map_err(|error| error.0)?;
    Ok(Entry { host, match_kind })
}

pub(crate) fn normalize_rule_host(host: &str) -> Result<String, InputError> {
    if host.contains([':', '/', '?', '#', '@', '%', '\\']) || host.chars().any(char::is_whitespace)
    {
        return Err(InputError("未填写纯主机名。"));
    }
    normalize_domain(host).map_err(|_| InputError("未填写有效的域名。"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_hosts_and_urls_to_ascii() {
        for (input, expected) in [
            (
                " HTTPS://Docs.Example.com.:8443/a?tab=1#part ",
                "docs.example.com",
            ),
            ("https://BÜCHER.Example/", "xn--bcher-kva.example"),
            (
                "docs.example.com:443/a?next=https://other.example",
                "docs.example.com",
            ),
            ("news.example.com./resources", "news.example.com"),
        ] {
            assert_eq!(normalize_domain(input).as_deref(), Ok(expected), "{input}");
        }
    }

    #[test]
    fn rejects_non_domain_authorities_and_malformed_hosts() {
        for input in [
            "",
            "https://user:pass@example.com",
            "https://@example.com",
            "ftp://example.com",
            "https:///example.com",
            "//example.com",
            "127.0.0.1",
            "https://127.1:443/",
            "0177.0.0.1",
            "0x7f.0x01",
            "2130706433",
            "http://[2001:db8::1]",
            "*.example.com",
            "intranet",
            "pc.LOCAL.",
            "pc.lan",
            "pc.localhost",
            "home.arpa",
            "pc.home.arpa",
            "exam ple.com",
            "exam\tple.com",
            "example.com:",
            "https://example.com\\path",
            "a..example.com",
            "-example.com",
            "example_.com",
        ] {
            assert!(normalize_domain(input).is_err(), "{input}");
        }
    }

    #[test]
    fn preview_deduplicates_and_reports_original_line_numbers() {
        let preview = preview_inputs(
            "\r\nhttps://Bücher.example/a\r\n*.example.com\r\nxn--bcher-kva.EXAMPLE.\r\n\r\ncomputer.local",
            PreviewOptions {
                match_kind: MatchKind::Suffix,
                strip_www: true,
            },
        );
        assert_eq!(
            preview.entries,
            [entry("xn--bcher-kva.example", MatchKind::Suffix)]
        );
        assert_eq!(
            preview
                .errors
                .iter()
                .map(|error| error.line)
                .collect::<Vec<_>>(),
            [3, 6]
        );
        assert!(preview.errors.iter().all(|error| !error.message.is_empty()));
    }

    #[test]
    fn previews_www_adjustments_and_opt_in_roots_only_when_safe() {
        let input = "https://www.asmr.one/works\nasmr.one\nwww.co.uk\nwww.com.cn\nwww.github.io\nwww.test.unknown-tld\napi.asmr.one\nwww.docs.example.co.uk";
        let mut options = PreviewOptions {
            match_kind: MatchKind::Suffix,
            strip_www: true,
        };
        let preview = preview_inputs(input, options);
        assert_eq!(
            preview
                .entries
                .iter()
                .map(|entry| entry.host.as_str())
                .collect::<Vec<_>>(),
            [
                "asmr.one",
                "www.co.uk",
                "www.com.cn",
                "www.github.io",
                "www.test.unknown-tld",
                "api.asmr.one",
                "docs.example.co.uk"
            ]
        );
        assert_eq!(preview.adjustments.len(), 2);
        assert_eq!(preview.adjustments[0].line, 1);
        assert_eq!(preview.adjustments[0].original_host, "www.asmr.one");
        assert_eq!(preview.adjustments[0].normalized_host, "asmr.one");
        assert_eq!(preview.suggestions.len(), 1);
        assert_eq!(preview.suggestions[0].line, 7);
        assert_eq!(preview.suggestions[0].suggested_root, "asmr.one");

        options.strip_www = false;
        let suffix = preview_inputs(input, options);
        assert!(suffix.adjustments.is_empty());
        assert_eq!(suffix.entries[0], entry("www.asmr.one", MatchKind::Suffix));
        options = PreviewOptions {
            match_kind: MatchKind::Exact,
            strip_www: true,
        };
        let exact = preview_inputs(input, options);
        assert!(exact.adjustments.is_empty());
        assert!(exact.suggestions.is_empty());
        assert_eq!(exact.entries[0], entry("www.asmr.one", MatchKind::Exact));
    }

    // v2rayN writes PascalCase internally and camelCase when copying selected rules.
    const EXPORTED_RULES: &str = r#"[
      {"Id":"unused-id","Type":"field","Port":"","Network":"","InboundTag":[],"OutboundTag":"proxy",
       "Ip":[],"Domain":["full:Docs.Example.com.","domain:docs.example.com","full:docs.example.com",
                           "geosite:example","keyword:example","plain.example","regexp:^example$",
                           "full:https://secret.example/private-route?token=private-token"],
       "Protocol":[],"Process":[],"Enabled":true,"Remarks":"C:\\private\\sample.json","RuleType":0},
      {"type":"field","outboundTag":"proxy","domain":["domain:other.example"],"enabled":true,"ruleType":null},
      {"outboundTag":"direct","domain":["full:direct.example"]},
      {"outboundTag":"proxy","enabled":false,"domain":["domain:disabled.example"]},
      {"outboundTag":"proxy","port":"443","domain":["domain:limited.example"]},
      {"outboundTag":"proxy","inboundTag":["private-inbound"],"domain":["domain:limited.example"]},
      {"outboundTag":"proxy","network":"tcp","domain":["domain:limited.example"]},
      {"outboundTag":"proxy","protocol":["tls"],"domain":["domain:limited.example"]},
      {"outboundTag":"proxy","process":["C:\\private\\secret.exe"],"domain":["domain:limited.example"]},
      {"outboundTag":"proxy","ip":["192.0.2.0/24"],"domain":["domain:limited.example"]},
      {"outboundTag":"proxy","ruleType":1,"domain":["domain:routing-only.example"]},
      {"outboundTag":"proxy","ruleType":2,"domain":["domain:dns-only.example"]},
      {"outboundTag":"ss://private-node-token","domain":["domain:node.example"]},
      {"OUTBOUNDTAG":"proxy","DOMAIN":["full:Docs.EXAMPLE.com","domain:third.example"],"RULETYPE":"ALL"}
    ]"#;

    #[test]
    fn import_preserves_match_kinds_and_only_uses_selected_rows() {
        let preview = parse_selected_v2rayn_rules(EXPORTED_RULES, &[13, 0, 0]).unwrap();
        assert_eq!(
            preview.entries,
            [
                entry("docs.example.com", MatchKind::Exact),
                entry("docs.example.com", MatchKind::Suffix),
                entry("third.example", MatchKind::Suffix),
            ],
        );
        assert_eq!(preview.skipped.len(), 5);
        assert!(preview.skipped.iter().all(|message| message.contains("1")));
    }

    #[test]
    fn import_lists_rows_and_excludes_constrained_or_ineligible_rules() {
        let rules = list_v2rayn_rules(EXPORTED_RULES).unwrap();
        assert_eq!(rules.len(), 14);
        assert_eq!(
            rules[1].entries,
            [entry("other.example", MatchKind::Suffix)]
        );
        assert!(
            rules[2..13]
                .iter()
                .all(|rule| rule.entries.is_empty() && !rule.skipped.is_empty())
        );
        assert!(
            rules
                .iter()
                .enumerate()
                .all(|(index, rule)| rule.index == index)
        );
        let preview =
            parse_selected_v2rayn_rules(EXPORTED_RULES, &[2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
                .unwrap();
        assert!(preview.entries.is_empty());
        assert_eq!(preview.skipped.len(), 11);
    }

    #[test]
    fn import_skips_domain_patterns_whose_literal_meaning_cannot_be_preserved() {
        let rules = list_v2rayn_rules(
            r#"[{"outboundTag":"proxy","domain":[
          "domain:.example.com", "domain:example.com:443", "full:example.com/private",
          "domain:*.example.com", "FULL:example.com", "domain:example.com?token=secret"
        ]}]"#,
        )
        .unwrap();
        assert!(rules[0].entries.is_empty());
        assert_eq!(rules[0].skipped.len(), 6);
    }

    #[test]
    fn import_previews_omit_raw_secrets_and_paths() {
        let rules = list_v2rayn_rules(EXPORTED_RULES).unwrap();
        assert!(rules.first().is_some_and(|rule| !rule.skipped.is_empty()));
        let strings = rules.iter().flat_map(|rule| {
            std::iter::once(rule.label.as_str())
                .chain(rule.skipped.iter().map(String::as_str))
                .chain(rule.entries.iter().map(|entry| entry.host.as_str()))
        });
        for value in strings {
            for secret in ["private", "secret.example", "ss://", "https://", "C:\\"] {
                assert!(!value.contains(secret), "{value}");
            }
        }
    }

    #[test]
    fn import_rejects_malformed_documents_and_out_of_range_selections() {
        assert!(list_v2rayn_rules(r#"{"node":"private-token"}"#).is_err());
        assert!(list_v2rayn_rules("[{").is_err());
        assert!(parse_selected_v2rayn_rules(EXPORTED_RULES, &[14]).is_err());
        assert!(
            parse_selected_v2rayn_rules(EXPORTED_RULES, &[])
                .unwrap()
                .entries
                .is_empty()
        );
    }

    fn entry(host: &str, match_kind: MatchKind) -> Entry {
        Entry {
            host: host.to_owned(),
            match_kind,
        }
    }
}

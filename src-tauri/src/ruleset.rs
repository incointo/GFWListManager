use crate::domain::{Entry, MatchKind, normalize_domain};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

const SOURCE_VERSION: u32 = 3;
pub(crate) const PERSONAL_TAG: &str = "geosite-personal-proxy";

#[derive(Debug, thiserror::Error)]
pub enum RuleError {
    #[error("域名「{host}」无效。{reason}")]
    InvalidHost { host: String, reason: String },
    #[error("规则文件的版本为 {0}，预期版本为 {SOURCE_VERSION}。")]
    UnsupportedVersion(u32),
    #[error("规则文件包含空的匹配项。")]
    EmptyRule,
    #[error("候选规则文件在验证前发生变化。")]
    ChangedCandidate,
    #[error("现有映射必须包含唯一一条指向「{}」的本地 source 规则集「{PERSONAL_TAG}」。", .rules_path.display())]
    InvalidMapping { rules_path: PathBuf },
    #[error("规则 JSON 格式错误：{0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RuleSource {
    version: u32,
    rules: Vec<DomainRule>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DomainRule {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    domain: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    domain_suffix: Vec<String>,
}

pub fn render_ruleset(entries: &[Entry]) -> Result<Vec<u8>, RuleError> {
    let mut rule = DomainRule::default();
    for entry in canonical_entries(entries.to_vec())? {
        match entry.match_kind {
            MatchKind::Exact => rule.domain.push(entry.host),
            MatchKind::Suffix => rule.domain_suffix.push(entry.host),
        }
    }

    let rules = if rule.domain.is_empty() && rule.domain_suffix.is_empty() {
        Vec::new()
    } else {
        vec![rule]
    };
    Ok(serde_json::to_vec(&RuleSource {
        version: SOURCE_VERSION,
        rules,
    })?)
}

pub(crate) fn parse_ruleset(bytes: &[u8]) -> Result<Vec<Entry>, RuleError> {
    let source: RuleSource = serde_json::from_slice(bytes)?;
    if source.version != SOURCE_VERSION {
        return Err(RuleError::UnsupportedVersion(source.version));
    }

    let mut entries = Vec::new();
    for rule in source.rules {
        if rule.domain.is_empty() && rule.domain_suffix.is_empty() {
            return Err(RuleError::EmptyRule);
        }
        entries.extend(rule.domain.into_iter().map(|host| Entry {
            host,
            match_kind: MatchKind::Exact,
        }));
        entries.extend(rule.domain_suffix.into_iter().map(|host| Entry {
            host,
            match_kind: MatchKind::Suffix,
        }));
    }
    canonical_entries(entries)
}

pub(crate) fn canonical_entries(mut entries: Vec<Entry>) -> Result<Vec<Entry>, RuleError> {
    for entry in &entries {
        let normalized = normalize_domain(&entry.host).map_err(|error| RuleError::InvalidHost {
            host: entry.host.clone(),
            reason: error.to_string(),
        })?;
        if normalized != entry.host {
            return Err(RuleError::InvalidHost {
                host: entry.host.clone(),
                reason: format!("请使用规范化后的域名「{normalized}」。"),
            });
        }
    }
    entries.sort_unstable_by(|left, right| {
        left.host.cmp(&right.host).then_with(|| {
            (left.match_kind == MatchKind::Suffix).cmp(&(right.match_kind == MatchKind::Suffix))
        })
    });
    entries.dedup();
    Ok(entries)
}

pub(crate) fn render_mapping(path: &Path) -> Result<Vec<u8>, RuleError> {
    #[derive(Serialize)]
    struct Mapping<'a> {
        tag: &'static str,
        #[serde(rename = "type")]
        kind: &'static str,
        format: &'static str,
        path: &'a Path,
    }

    Ok(serde_json::to_vec_pretty(&[Mapping {
        tag: PERSONAL_TAG,
        kind: "local",
        format: "source",
        path,
    }])?)
}

pub(crate) fn validate_mapping(bytes: &[u8], rules_path: &Path) -> Result<(), RuleError> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mappings: Vec<Value> = serde_json::from_slice(bytes)?;
    let mut managed = mappings
        .iter()
        .filter(|mapping| mapping.get("tag").and_then(Value::as_str) == Some(PERSONAL_TAG));
    let valid = managed.next().is_some_and(|mapping| {
        mapping.get("type").and_then(Value::as_str) == Some("local")
            && mapping.get("format").and_then(Value::as_str) == Some("source")
            && mapping.get("path").and_then(Value::as_str).map(Path::new) == Some(rules_path)
    });
    if valid && managed.next().is_none() {
        return Ok(());
    }
    Err(RuleError::InvalidMapping {
        rules_path: rules_path.to_owned(),
    })
}

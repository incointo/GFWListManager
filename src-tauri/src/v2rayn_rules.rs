use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::domain::{
    Entry, MatchKind, candidate_domains_with_bound_empty, convert_pattern, normalize_domain,
};

const MANAGED_REMARKS: &str = "GFW 名单管理器";
const HOT_MARKER: &str = "geosite:personal-proxy";
#[cfg(test)]
const HOT_REMARKS: &str = "GFW 名单管理器（热重载）";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Hash)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum TargetRuleRef {
    ById(String),
    ByIndex(usize),
    CreateManaged,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RuleTracking {
    pub created: BTreeSet<String>,
    pub auto_disabled: BTreeSet<String>,
}

impl RuleTracking {
    fn is_auto_disabled(&self, target: &TargetRuleRef) -> bool {
        matches!(target, TargetRuleRef::ById(id) if self.auto_disabled.contains(id))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GfwPosition {
    Before,
    After,
    Same,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleCandidate {
    pub target_rule: TargetRuleRef,
    pub index: usize,
    pub label: String,
    pub position: GfwPosition,
    pub personal_count: usize,
    pub preserved_pattern_count: usize,
    pub contains_gfw: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetRuleInspection {
    pub selected: Option<TargetRuleRef>,
    pub candidate: Option<RuleCandidate>,
    pub candidates: Vec<RuleCandidate>,
    pub other_importable_count: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OtherRuleImport {
    pub index: usize,
    pub label: String,
    pub position: GfwPosition,
    pub entries: Vec<Entry>,
    pub skipped: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct TargetRuleMerge {
    pub rule_set: String,
    pub rule_num: usize,
    pub target_rule: TargetRuleRef,
    pub tracking: RuleTracking,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct HotRuleLayout {
    pub marker_id: String,
    domain_index: usize,
}

#[cfg(test)]
struct HotRuleMerge {
    pub rule: TargetRuleMerge,
    pub layout: Option<HotRuleLayout>,
}

pub fn inspect_rules(
    raw: &str,
    remembered: Option<&TargetRuleRef>,
    tracking: &RuleTracking,
) -> Result<TargetRuleInspection, RulesError> {
    let rows = parse_rows(raw)?;
    let anchor = gfw_anchor(&rows)?;
    let ids = id_counts(&rows);
    let mut candidates = Vec::new();
    let mut imports_by_index = vec![0; rows.len()];
    for (index, row) in rows.iter().enumerate() {
        let target_rule = rule_ref(row, index, &ids);
        let allow_disabled_empty = target_rule
            .as_ref()
            .is_some_and(|target| tracking.is_auto_disabled(target));
        let Some(domains) = profile_domains(row, allow_disabled_empty) else {
            continue;
        };
        let mut preserved_pattern_count = 0;
        let personal_count = extract_entries(domains, |_, _| preserved_pattern_count += 1).len();
        imports_by_index[index] = personal_count;
        if let Some(target_rule) = target_rule {
            candidates.push(RuleCandidate {
                target_rule,
                index,
                label: display_label(row),
                position: gfw_position(index, anchor),
                personal_count,
                preserved_pattern_count,
                contains_gfw: contains_gfw(domains),
                enabled: is_enabled(row),
            });
        }
    }

    let mut managed = candidates.iter().filter(|candidate| {
        candidate.enabled && !candidate.contains_gfw && is_managed_marker(&rows[candidate.index])
    });
    let first_managed = managed.next();
    let remembered = remembered.filter(|target| match target {
        TargetRuleRef::CreateManaged => first_managed.is_none(),
        target => candidates
            .iter()
            .any(|candidate| &candidate.target_rule == *target),
    });
    let selected = if let Some(remembered) = remembered {
        Some(remembered.clone())
    } else if let Some(managed_rule) = first_managed {
        managed
            .next()
            .is_none()
            .then(|| managed_rule.target_rule.clone())
    } else {
        automatic_target(&candidates)
    };
    let candidate = candidates
        .iter()
        .find(|candidate| Some(&candidate.target_rule) == selected.as_ref())
        .cloned();
    let selected_index = candidate.as_ref().map(|candidate| candidate.index);
    let other_importable_count = imports_by_index
        .into_iter()
        .enumerate()
        .filter_map(|(index, count)| (Some(index) != selected_index).then_some(count))
        .sum();
    Ok(TargetRuleInspection {
        selected,
        candidate,
        candidates,
        other_importable_count,
    })
}

pub fn read_target_rule(raw: &str, target: &TargetRuleRef) -> Result<Vec<Entry>, RulesError> {
    let rows = parse_rows(raw)?;
    if *target == TargetRuleRef::CreateManaged {
        return Ok(Vec::new());
    }
    let index = resolve_target(&rows, target, true)?.expect("resolved existing target");
    let domains = profile_domains(&rows[index], true).expect("resolved target rule");
    Ok(extract_entries(domains, |_, _| {}))
}

pub fn merge_target_rule(
    raw: &str,
    target: &TargetRuleRef,
    entries: &[Entry],
    tracking: &RuleTracking,
) -> Result<TargetRuleMerge, RulesError> {
    validate_entries(entries)?;
    merge_rule_domains(
        raw,
        target,
        tracking,
        RowIdentity::AssignMissing,
        |domains| merge_domains(domains, entries),
    )
}

#[cfg(test)]
fn enable_hot_rule(
    raw: &str,
    target: &TargetRuleRef,
    tracking: &RuleTracking,
) -> Result<HotRuleMerge, RulesError> {
    let rows = parse_rows(raw)?;
    if hot_markers(&rows).next().is_some() {
        return Err(RulesError::HotTagCollision);
    }
    let index = resolve_target(&rows, target, tracking.is_auto_disabled(target))?;
    let protected = index
        .and_then(|index| profile_domains(&rows[index], true).map(|domains| (index, domains)))
        .filter(|(_, domains)| {
            domains
                .iter()
                .any(|pattern| convert_pattern(pattern).is_err())
        });
    let Some((index, domains)) = protected else {
        let rule = merge_rule_domains(raw, target, tracking, RowIdentity::AssignMissing, |_| {
            vec![json!(HOT_MARKER)]
        })?;
        return Ok(HotRuleMerge { rule, layout: None });
    };
    let domain_index = domains
        .iter()
        .position(|domain| convert_pattern(domain).is_ok())
        .unwrap_or(domains.len());
    // An empty sing-box ruleset can mask other matchers in the same rule.
    let mut rule = merge_rule_domains(
        raw,
        target,
        tracking,
        RowIdentity::AssignMissing,
        |domains| {
            domains
                .iter()
                .filter(|pattern| convert_pattern(pattern).is_err())
                .cloned()
                .collect()
        },
    )?;
    let marker_id = fresh_id(&parse_rows(&rule.rule_set)?);
    let mut output = preserve_rows(&rule.rule_set)?;
    output.insert(
        index + 1,
        serialize_row(&json!({
            "Id": marker_id,
            "Type": "field",
            "OutboundTag": "proxy",
            "Domain": [HOT_MARKER],
            "Enabled": true,
            "Remarks": HOT_REMARKS,
            "RuleType": 0,
        }))?,
    );
    rule.rule_num = output.len();
    rule.rule_set = serde_json::to_string(&output).map_err(|_| RulesError::InvalidJson)?;
    Ok(HotRuleMerge {
        rule,
        layout: Some(HotRuleLayout {
            marker_id,
            domain_index,
        }),
    })
}

pub(crate) fn disable_hot_rule(
    raw: &str,
    target: &TargetRuleRef,
    entries: &[Entry],
    tracking: &RuleTracking,
    layout: Option<&HotRuleLayout>,
) -> Result<TargetRuleMerge, RulesError> {
    replace_hot_rule(
        raw,
        target,
        entries,
        tracking,
        layout,
        RowIdentity::AssignMissing,
    )
}

pub(crate) fn inline_hot_rule(
    raw: &str,
    target: &TargetRuleRef,
    entries: &[Entry],
    tracking: &RuleTracking,
    layout: Option<&HotRuleLayout>,
) -> Result<TargetRuleMerge, RulesError> {
    replace_hot_rule(
        raw,
        target,
        entries,
        tracking,
        layout,
        RowIdentity::Preserve,
    )
}

#[derive(Clone, Copy)]
enum RowIdentity {
    AssignMissing,
    Preserve,
}

fn replace_hot_rule(
    raw: &str,
    target: &TargetRuleRef,
    entries: &[Entry],
    tracking: &RuleTracking,
    layout: Option<&HotRuleLayout>,
    identity: RowIdentity,
) -> Result<TargetRuleMerge, RulesError> {
    let marker_index = validated_hot_marker(raw, target, layout)?;
    validate_entries(entries)?;
    let Some(layout) = layout else {
        return merge_rule_domains(raw, target, tracking, identity, |_| {
            merge_domains(&[], entries)
        });
    };
    let mut output = preserve_rows(raw)?;
    output.remove(marker_index);
    let restored = serde_json::to_string(&output).map_err(|_| RulesError::InvalidJson)?;
    merge_rule_domains(&restored, target, tracking, identity, |domains| {
        let mut domains = domains.to_vec();
        let index = layout.domain_index.min(domains.len());
        domains.splice(index..index, merge_domains(&[], entries));
        domains
    })
}

#[cfg(test)]
fn validate_hot_rule(
    raw: &str,
    target: &TargetRuleRef,
    layout: Option<&HotRuleLayout>,
) -> Result<(), RulesError> {
    validated_hot_marker(raw, target, layout).map(|_| ())
}

fn validated_hot_marker(
    raw: &str,
    target: &TargetRuleRef,
    layout: Option<&HotRuleLayout>,
) -> Result<usize, RulesError> {
    let rows = parse_rows(raw)?;
    let index = resolve_target(&rows, target, false)?.ok_or(RulesError::InvalidHotRule)?;
    let marker_index = if let Some(layout) = layout {
        let marker = TargetRuleRef::ById(layout.marker_id.clone());
        let marker_index =
            resolve_target(&rows, &marker, false)?.ok_or(RulesError::InvalidHotRule)?;
        let domains = profile_domains(&rows[index], false).expect("resolved protected rule");
        if marker_index != index + 1
            || domains
                .iter()
                .any(|pattern| convert_pattern(pattern).is_ok())
        {
            return Err(RulesError::InvalidHotRule);
        }
        marker_index
    } else {
        index
    };
    let mut markers = hot_markers(&rows);
    if markers.next() != Some((marker_index, HOT_MARKER)) || markers.next().is_some() {
        return Err(RulesError::InvalidHotRule);
    }
    let domains = profile_domains(&rows[marker_index], false).expect("resolved hot rule");
    if !matches!(domains, [marker] if marker.as_str() == Some(HOT_MARKER)) {
        return Err(RulesError::InvalidHotRule);
    }
    Ok(marker_index)
}

fn hot_markers(rows: &[Value]) -> impl Iterator<Item = (usize, &str)> {
    rows.iter().enumerate().flat_map(|(index, row)| {
        row.as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| key.eq_ignore_ascii_case("Domain"))
            .filter_map(|(_, value)| value.as_array())
            .flatten()
            .filter_map(Value::as_str)
            .filter(|pattern| pattern.trim().eq_ignore_ascii_case(HOT_MARKER))
            .map(move |pattern| (index, pattern))
    })
}

pub(crate) fn contains_legacy_hot_marker(raw: &str) -> Result<bool, RulesError> {
    let rows = parse_rows(raw)?;
    Ok(hot_markers(&rows).next().is_some())
}

fn validate_entries(entries: &[Entry]) -> Result<(), RulesError> {
    if entries
        .iter()
        .any(|entry| normalize_domain(&entry.host).as_deref() != Ok(entry.host.as_str()))
    {
        return Err(RulesError::InvalidEntry);
    }
    Ok(())
}

fn merge_rule_domains(
    raw: &str,
    target: &TargetRuleRef,
    tracking: &RuleTracking,
    identity: RowIdentity,
    next_domains: impl FnOnce(&[Value]) -> Vec<Value>,
) -> Result<TargetRuleMerge, RulesError> {
    let mut rows = parse_rows(raw)?;
    let anchor = gfw_anchor(&rows)?;

    let unchanged = |rule_num| TargetRuleMerge {
        rule_set: raw.to_owned(),
        rule_num,
        target_rule: target.clone(),
        tracking: tracking.clone(),
    };
    let index = match target {
        TargetRuleRef::CreateManaged => None,
        _ => resolve_target(&rows, target, tracking.is_auto_disabled(target))?,
    };
    let mut output;
    let mut next_tracking = tracking.clone();
    let target_rule = if let Some(index) = index {
        let current_domains = profile_domains(&rows[index], true).expect("resolved target rule");
        let domains = next_domains(current_domains);
        let enabled = !domains.is_empty();
        let enabled_changed = enabled != is_enabled(&rows[index]);
        if domains == current_domains && !enabled_changed {
            return Ok(unchanged(rows.len()));
        }
        output = preserve_rows(raw)?;
        if !enabled
            && let TargetRuleRef::ById(id) = target
            && tracking.created.contains(id)
            && has_unique_managed_marker(&rows, index)
        {
            output.remove(index);
            next_tracking.created.remove(id);
            next_tracking.auto_disabled.remove(id);
            TargetRuleRef::CreateManaged
        } else {
            let rule_ref = if matches!(target, TargetRuleRef::ByIndex(_))
                && matches!(identity, RowIdentity::AssignMissing)
            {
                let id = fresh_id(&rows);
                set_field(&mut rows[index], "Id", Value::String(id.clone()));
                TargetRuleRef::ById(id)
            } else {
                target.clone()
            };
            *domains_mut(&mut rows[index]) = domains;
            if enabled_changed {
                set_field(&mut rows[index], "Enabled", Value::Bool(enabled));
            }
            if let TargetRuleRef::ById(id) = &rule_ref {
                if enabled {
                    next_tracking.auto_disabled.remove(id);
                } else {
                    next_tracking.auto_disabled.insert(id.clone());
                }
            }
            output[index] = serialize_row(&rows[index])?;
            rule_ref
        }
    } else {
        let domains = next_domains(&[]);
        if domains.is_empty() {
            return Ok(unchanged(rows.len()));
        }
        resolve_target(&rows, target, false)?;
        let id = fresh_id(&rows);
        output = preserve_rows(raw)?;
        output.insert(
            anchor,
            serialize_row(&json!({
                "Id": id,
                "Type": "field",
                "OutboundTag": "proxy",
                "Domain": domains,
                "Enabled": true,
                "Remarks": MANAGED_REMARKS,
                "RuleType": 0,
            }))?,
        );
        next_tracking.created.insert(id.clone());
        TargetRuleRef::ById(id)
    };

    Ok(TargetRuleMerge {
        rule_set: serde_json::to_string(&output).map_err(|_| RulesError::InvalidJson)?,
        rule_num: output.len(),
        target_rule,
        tracking: next_tracking,
    })
}

pub fn list_other_importable_rules(
    raw: &str,
    target: &TargetRuleRef,
) -> Result<Vec<OtherRuleImport>, RulesError> {
    let rows = parse_rows(raw)?;
    let anchor = gfw_anchor(&rows)?;
    let selected = if *target == TargetRuleRef::CreateManaged {
        None
    } else {
        resolve_target(&rows, target, true)?
    };
    Ok(rows
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != selected)
        .filter_map(|(index, row)| {
            let domains = profile_domains(row, false)?;
            let mut skipped = Vec::new();
            let entries = extract_entries(domains, |pattern_index, reason| {
                skipped.push(format!(
                    "第 {} 条规则中的第 {} 个域名项{reason}",
                    index + 1,
                    pattern_index + 1,
                ));
            });
            (!entries.is_empty()).then(|| OtherRuleImport {
                index,
                label: display_label(row),
                position: gfw_position(index, anchor),
                entries,
                skipped,
            })
        })
        .collect())
}

pub fn validate_target_selection(
    raw: &str,
    target: &TargetRuleRef,
    tracking: &RuleTracking,
) -> Result<(), RulesError> {
    let rows = parse_rows(raw)?;
    gfw_anchor(&rows)?;
    resolve_target(&rows, target, tracking.is_auto_disabled(target))?;
    Ok(())
}

pub fn target_index_guard(raw: &str, target: &TargetRuleRef) -> Result<Option<String>, RulesError> {
    if !matches!(target, TargetRuleRef::ByIndex(_)) {
        return Ok(None);
    }
    let rows = parse_rows(raw)?;
    let index = resolve_target(&rows, target, true)?.expect("resolved index target");
    let original_rows = raw_rows(raw)?;
    Ok(Some(format!(
        "{:x}",
        Sha256::digest(original_rows[index].get())
    )))
}

#[derive(Debug, thiserror::Error)]
pub enum RulesError {
    #[error("v2rayN 的路由规则格式无效。")]
    InvalidJson,
    #[error("同步名单包含未规范化或无效的域名。")]
    InvalidEntry,
    #[error("所选路由方案已没有启用的 GFW 代理规则。")]
    MissingGfwRule,
    #[error("所选目标规则已删除、无法唯一识别或不再符合编辑条件。请重新选择目标规则。")]
    InvalidTarget,
    #[error("当前方案已有「{MANAGED_REMARKS}」专属规则。请选择已有规则。")]
    ManagedAlreadyExists,
    #[error("当前方案已有 geosite:personal-proxy 规则，无法接管该标签。")]
    HotTagCollision,
    #[error("已绑定的热重载规则被更改。请在 v2rayN 检查 geosite:personal-proxy 的位置和内容。")]
    InvalidHotRule,
}

pub fn has_gfw_tag(raw: &str) -> Result<bool, RulesError> {
    Ok(parse_rows(raw)?.iter().any(is_gfw_rule))
}

fn gfw_anchor(rows: &[Value]) -> Result<usize, RulesError> {
    rows.iter()
        .position(is_gfw_rule)
        .ok_or(RulesError::MissingGfwRule)
}

fn gfw_position(index: usize, anchor: usize) -> GfwPosition {
    match index.cmp(&anchor) {
        Ordering::Less => GfwPosition::Before,
        Ordering::Equal => GfwPosition::Same,
        Ordering::Greater => GfwPosition::After,
    }
}

fn contains_gfw(domains: &[Value]) -> bool {
    domains
        .iter()
        .any(|domain| domain.as_str() == Some("geosite:gfw"))
}

fn profile_domains(row: &Value, allow_disabled_empty: bool) -> Option<&[Value]> {
    let fields = row.as_object()?;
    let domains = candidate_domains_with_bound_empty(row, allow_disabled_empty).ok()?;
    field(fields, "RuleType")
        .is_none_or(|value| value.is_null() || value.as_u64() == Some(0))
        .then_some(domains)
}

fn is_enabled(row: &Value) -> bool {
    field(row.as_object().expect("parsed rule object"), "Enabled")
        .is_none_or(|value| value.as_bool() == Some(true))
}

fn remarks(row: &Value) -> Option<&str> {
    field(row.as_object().expect("parsed rule object"), "Remarks")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|remarks| !remarks.is_empty())
}

fn display_label(row: &Value) -> String {
    remarks(row).unwrap_or("无备注").to_owned()
}

fn raw_rows(raw: &str) -> Result<Vec<&RawValue>, RulesError> {
    serde_json::from_str(strip_bom(raw)).map_err(|_| RulesError::InvalidJson)
}

fn preserve_rows(raw: &str) -> Result<Vec<Cow<'_, RawValue>>, RulesError> {
    Ok(raw_rows(raw)?.into_iter().map(Cow::Borrowed).collect())
}

fn serialize_row(row: &Value) -> Result<Cow<'static, RawValue>, RulesError> {
    to_raw_value(row)
        .map(Cow::Owned)
        .map_err(|_| RulesError::InvalidJson)
}

fn is_managed_marker(row: &Value) -> bool {
    remarks(row) == Some(MANAGED_REMARKS)
}

fn row_ids(row: &Value) -> impl Iterator<Item = &Value> {
    row.as_object()
        .expect("parsed rule object")
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("Id"))
        .map(|(_, value)| value)
}

fn id_counts(rows: &[Value]) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for id in rows
        .iter()
        .flat_map(row_ids)
        .filter_map(Value::as_str)
        .filter(|id| !id.trim().is_empty())
    {
        *counts.entry(id).or_default() += 1;
    }
    counts
}

fn rule_ref(row: &Value, index: usize, ids: &HashMap<&str, usize>) -> Option<TargetRuleRef> {
    let mut values = row_ids(row);
    let id = values.next();
    if values.next().is_some() {
        return None;
    }
    match id {
        None | Some(Value::Null) => Some(TargetRuleRef::ByIndex(index)),
        Some(Value::String(id)) if id.trim().is_empty() => Some(TargetRuleRef::ByIndex(index)),
        Some(Value::String(id)) if ids.get(id.as_str()) == Some(&1) => {
            Some(TargetRuleRef::ById(id.clone()))
        }
        _ => None,
    }
}

fn automatic_target(candidates: &[RuleCandidate]) -> Option<TargetRuleRef> {
    let mut eligible = candidates
        .iter()
        .filter(|rule| rule.enabled && !rule.contains_gfw && rule.personal_count > 0);
    match eligible.next() {
        None => Some(TargetRuleRef::CreateManaged),
        Some(rule) if eligible.next().is_none() => Some(rule.target_rule.clone()),
        Some(_) => None,
    }
}

fn resolve_target(
    rows: &[Value],
    target: &TargetRuleRef,
    allow_disabled_empty: bool,
) -> Result<Option<usize>, RulesError> {
    let ids = id_counts(rows);
    let index = match target {
        TargetRuleRef::ByIndex(index) => Some(*index),
        TargetRuleRef::ById(id) if ids.get(id.as_str()) == Some(&1) => rows
            .iter()
            .position(|row| row_ids(row).any(|value| value.as_str() == Some(id))),
        TargetRuleRef::ById(_) => None,
        TargetRuleRef::CreateManaged => {
            if rows.iter().enumerate().any(|(index, row)| {
                is_managed_marker(row)
                    && rule_ref(row, index, &ids).is_some()
                    && profile_domains(row, false).is_some_and(|domains| !contains_gfw(domains))
            }) {
                return Err(RulesError::ManagedAlreadyExists);
            }
            return Ok(None);
        }
    };
    let index = index.ok_or(RulesError::InvalidTarget)?;
    let row = rows.get(index).ok_or(RulesError::InvalidTarget)?;
    if rule_ref(row, index, &ids).as_ref() != Some(target)
        || profile_domains(row, allow_disabled_empty).is_none()
    {
        return Err(RulesError::InvalidTarget);
    }
    Ok(Some(index))
}

fn has_unique_managed_marker(rows: &[Value], index: usize) -> bool {
    is_managed_marker(&rows[index]) && rows.iter().filter(|row| is_managed_marker(row)).count() == 1
}

fn fresh_id(rows: &[Value]) -> String {
    let ids = id_counts(rows);
    loop {
        let id = Uuid::new_v4().simple().to_string();
        if !ids.contains_key(id.as_str()) {
            return id;
        }
    }
}

fn extract_entries(domains: &[Value], mut on_skipped: impl FnMut(usize, &str)) -> Vec<Entry> {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for (index, pattern) in domains.iter().enumerate() {
        match convert_pattern(pattern) {
            Ok(entry) if seen.insert(entry.clone()) => entries.push(entry),
            Ok(_) => {}
            Err(reason) => on_skipped(index, reason),
        }
    }
    entries
}

fn merge_domains(domains: &[Value], entries: &[Entry]) -> Vec<Value> {
    let wanted: HashSet<_> = entries.iter().collect();
    let parsed: Vec<_> = domains
        .iter()
        .map(|value| convert_pattern(value).ok())
        .collect();
    let mut seen = HashSet::new();
    let mut removed = HashMap::new();
    for (index, entry) in parsed.iter().enumerate() {
        if let Some(entry) = entry {
            if wanted.contains(entry) {
                seen.insert(entry);
            } else {
                removed.entry(entry).or_insert(index);
            }
        }
    }

    let mut replacements = HashMap::new();
    let mut additions = Vec::new();
    for entry in entries.iter().filter(|entry| seen.insert(*entry)) {
        let other_kind = match entry.match_kind {
            MatchKind::Exact => MatchKind::Suffix,
            MatchKind::Suffix => MatchKind::Exact,
        };
        let same_host = Entry {
            host: entry.host.clone(),
            match_kind: other_kind,
        };
        if let Some(index) = removed.remove(&same_host) {
            replacements.insert(index, entry);
        } else {
            additions.push(entry);
        }
    }
    // With only one unmatched removal and one addition, reuse the removed slot.
    if let [entry] = additions.as_slice()
        && let Some(&index) = removed.values().next()
        && removed.len() == 1
    {
        replacements.insert(index, *entry);
        additions.clear();
    }

    let mut result = Vec::new();
    for (index, (pattern, entry)) in domains.iter().zip(&parsed).enumerate() {
        if entry.as_ref().is_none_or(|entry| wanted.contains(entry)) {
            result.push(pattern.clone());
        } else if let Some(replacement) = replacements.get(&index) {
            result.push(serialize_entry(replacement));
        }
    }
    result.extend(additions.into_iter().map(serialize_entry));
    result
}

fn serialize_entry(entry: &Entry) -> Value {
    let prefix = match entry.match_kind {
        MatchKind::Exact => "full",
        MatchKind::Suffix => "domain",
    };
    Value::String(format!("{prefix}:{}", entry.host))
}

fn set_field(row: &mut Value, name: &str, value: Value) {
    let fields = row.as_object_mut().expect("resolved target rule");
    let key = fields
        .keys()
        .find(|key| key.eq_ignore_ascii_case(name))
        .cloned()
        .unwrap_or_else(|| name.to_owned());
    fields.insert(key, value);
}

fn parse_rows(raw: &str) -> Result<Vec<Value>, RulesError> {
    let rows: Vec<Value> =
        serde_json::from_str(strip_bom(raw)).map_err(|_| RulesError::InvalidJson)?;
    if !rows.iter().all(Value::is_object) {
        return Err(RulesError::InvalidJson);
    }
    Ok(rows)
}

fn strip_bom(raw: &str) -> &str {
    raw.strip_prefix('\u{feff}').unwrap_or(raw)
}

fn is_gfw_rule(row: &Value) -> bool {
    let fields = row.as_object().expect("parsed rule object");
    let mut rule_types = fields
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("RuleType"))
        .map(|(_, value)| value);
    let applies_to_routing = rule_types
        .next()
        .is_none_or(|value| value.is_null() || matches!(value.as_u64(), Some(0 | 1)))
        && rule_types.next().is_none();
    applies_to_routing
        && fields
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("Enabled"))
            .all(|(_, value)| value.as_bool() == Some(true))
        && field(fields, "OutboundTag").and_then(Value::as_str) == Some("proxy")
        && field(fields, "Domain")
            .and_then(Value::as_array)
            .is_some_and(|domains| contains_gfw(domains))
}

fn field<'a>(fields: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    let mut matches = fields
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name));
    let (_, value) = matches.next()?;
    matches.next().is_none().then_some(value)
}

fn domains_mut(row: &mut Value) -> &mut Vec<Value> {
    row.as_object_mut()
        .and_then(|fields| {
            fields
                .iter_mut()
                .find(|(key, _)| key.eq_ignore_ascii_case("Domain"))
        })
        .and_then(|(_, value)| value.as_array_mut())
        .expect("editable rule domain array")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::MatchKind::{Exact, Suffix};
    use serde_json::{Value, json};

    const GFW: &str = r#"{"Enabled":true,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
    const MARKER: &str = "GFW 名单管理器";

    fn entry(host: &str, match_kind: crate::domain::MatchKind) -> Entry {
        Entry {
            host: host.to_owned(),
            match_kind,
        }
    }

    fn inspect(
        raw: &str,
        remembered: Option<&TargetRuleRef>,
    ) -> Result<TargetRuleInspection, RulesError> {
        inspect_rules(raw, remembered, &RuleTracking::default())
    }

    fn merge(
        raw: &str,
        target: &TargetRuleRef,
        entries: &[Entry],
    ) -> Result<TargetRuleMerge, RulesError> {
        merge_target_rule(raw, target, entries, &RuleTracking::default())
    }

    fn validate(raw: &str, target: &TargetRuleRef) -> Result<(), RulesError> {
        validate_target_selection(raw, target, &RuleTracking::default())
    }

    #[test]
    fn hot_reload_keeps_protected_matchers_in_their_own_row_and_restores_latest_entries() {
        let other =
            r#"{ "Id": "other", "OutboundTag": "direct", "Domain": ["full:other.example"] }"#;
        let selected = r#"{"Id":"selected","OutboundTag":"proxy","Domain":["regexp:^login","full:old.example","geosite:cn","domain:sub.example"]}"#;
        let raw = format!("[{other},{GFW},{selected},{other}]");
        let target = TargetRuleRef::ById("selected".into());
        let hot = enable_hot_rule(&raw, &target, &RuleTracking::default()).unwrap();
        assert_eq!(hot.rule.rule_num, 5);
        assert_eq!(hot.rule.target_rule, target);
        assert!(hot.rule.rule_set.contains(other));
        assert!(hot.rule.rule_set.contains(GFW));
        let rows = parse_rows(&hot.rule.rule_set).unwrap();
        assert_eq!(rows[2]["Domain"], json!(["regexp:^login", "geosite:cn"]));
        assert_eq!(rows[3]["Domain"], json!([HOT_MARKER]));
        assert_eq!(rows[4]["Id"], "other");
        validate_hot_rule(&hot.rule.rule_set, &target, hot.layout.as_ref()).unwrap();

        let mut moved = rows;
        moved.swap(3, 4);
        assert!(
            validate_hot_rule(
                &serde_json::to_string(&moved).unwrap(),
                &target,
                hot.layout.as_ref()
            )
            .is_err()
        );

        let inline = disable_hot_rule(
            &hot.rule.rule_set,
            &target,
            &[entry("new.example", Suffix)],
            &hot.rule.tracking,
            hot.layout.as_ref(),
        )
        .unwrap();
        assert_eq!(inline.target_rule, target);
        assert!(inline.rule_set.contains(other));
        assert!(inline.rule_set.contains(GFW));
        assert_eq!(
            parse_rows(&inline.rule_set).unwrap()[2]["Domain"],
            json!(["regexp:^login", "domain:new.example", "geosite:cn"])
        );
    }

    #[test]
    fn an_empty_hot_rule_is_mounted_before_gfw_and_removed_when_disabled() {
        let raw = format!("[{GFW}]");
        let hot = enable_hot_rule(
            &raw,
            &TargetRuleRef::CreateManaged,
            &RuleTracking::default(),
        )
        .unwrap();
        assert!(hot.layout.is_none());
        let rows = parse_rows(&hot.rule.rule_set).unwrap();
        assert_eq!(rows[0]["Domain"], json!(["geosite:personal-proxy"]));
        assert_eq!(rows[0]["Enabled"], true);
        assert_eq!(rows[0]["RuleType"], 0);
        assert_eq!(rows[0]["OutboundTag"], "proxy");
        assert_eq!(rows[1]["Domain"], json!(["geosite:gfw"]));
        let inline = disable_hot_rule(
            &hot.rule.rule_set,
            &hot.rule.target_rule,
            &[],
            &hot.rule.tracking,
            None,
        )
        .unwrap();
        assert_eq!(inline.target_rule, TargetRuleRef::CreateManaged);
        assert_eq!(inline.rule_set, raw);
    }

    #[test]
    fn rejects_marker_collisions_and_a_moved_or_modified_hot_rule() {
        let target = TargetRuleRef::ById("chosen".into());
        let baseline = r#"{"Id":"chosen","OutboundTag":"proxy","Domain":["full:old.example"]}"#;
        let colliding =
            r#"{"Enabled":false,"OutboundTag":"direct","Domain":["geosite:personal-proxy"]}"#;
        assert!(matches!(
            enable_hot_rule(
                &format!("[{GFW},{baseline},{colliding}]"),
                &target,
                &RuleTracking::default()
            ),
            Err(RulesError::HotTagCollision)
        ));
        for invalid in [
            format!("[{GFW},{baseline},{colliding}]"),
            format!(
                "[{GFW},{}]",
                baseline.replace(
                    "full:old.example",
                    "geosite:personal-proxy\",\"full:new.example"
                )
            ),
        ] {
            assert!(validate_hot_rule(&invalid, &target, None).is_err());
        }
    }

    #[test]
    fn recognizes_only_enabled_gfw_proxy_tags() {
        let disabled = r#"{"Enabled":false,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
        let direct = r#"{"enabled":true,"outboundTag":"direct","domain":["geosite:gfw"]}"#;
        let related = r#"{"outboundTag":"proxy","domain":["geosite:gfw@ads"]}"#;
        assert!(!has_gfw_tag(&format!("[{disabled},{direct},{related}]")).unwrap());
        assert!(has_gfw_tag(&format!("[{disabled},{GFW}]")).unwrap());
        assert!(has_gfw_tag(r#"[{"outboundTag":"proxy","domain":["geosite:gfw"]}]"#).unwrap());
    }

    #[test]
    fn uses_the_first_gfw_rule_that_applies_to_routing() {
        let dns = r#"{"RuleType":2,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
        let unknown = r#"{"RuleType":3,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
        let ambiguous =
            r#"{"RuleType":1,"ruleType":2,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
        let routing = r#"{"ruleType":1,"outboundTag":"proxy","domain":["geosite:gfw"]}"#;
        let all = r#"{"RuleType":0,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
        let default = r#"{"RuleType":null,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
        assert!(!has_gfw_tag(&format!("[{dns},{unknown},{ambiguous}]")).unwrap());
        for row in [routing, all, default] {
            assert!(has_gfw_tag(&format!("[{row}]")).unwrap());
        }
    }

    #[test]
    fn rejects_invalid_rule_sets_entries_and_target_constraints() {
        let target = TargetRuleRef::CreateManaged;
        for raw in ["[{", "{}", "[1]"] {
            assert!(has_gfw_tag(raw).is_err());
            assert!(read_target_rule(raw, &target).is_err());
            assert!(merge(raw, &target, &[]).is_err());
        }
        let invalid_entry = [entry("*.example.com", Exact)];
        assert!(matches!(
            merge(&format!("[{GFW}]"), &target, &invalid_entry),
            Err(RulesError::InvalidEntry)
        ));
        assert!(matches!(
            merge("[]", &target, &[]),
            Err(RulesError::MissingGfwRule)
        ));

        let second_rule = TargetRuleRef::ByIndex(1);
        for (key, value) in [
            ("RuleType", json!(1)),
            ("RuleType", json!(2)),
            ("RuleType", json!("all")),
            ("Type", json!("custom")),
            ("Enabled", json!(false)),
            ("Port", json!("443")),
            ("Network", json!("tcp")),
            ("InboundTag", json!(["local"])),
            ("Ip", json!(["192.0.2.0/24"])),
            ("Protocol", json!(["tls"])),
            ("Process", json!(["browser"])),
            ("FutureField", json!(false)),
        ] {
            let raw = format!(
                r#"[{GFW},{{"Domain":["full:one.example"],"OutboundTag":"proxy","{key}":{value}}}]"#
            );
            assert!(validate(&raw, &second_rule).is_err(), "{key}: {value}");
            assert!(
                list_other_importable_rules(&raw, &target)
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn inspects_single_manual_rule_and_reports_other_sources() {
        let raw = r#"[
            {"Id":"manual","Remarks":"My rules","OutboundTag":"proxy","Domain":["full:One.Example.","full:one.example","regexp:^keep"]},
            {"Id":"anchor","OutboundTag":"proxy","Domain":["geosite:gfw","domain:anchor.example"]},
            {"Id":"limited","OutboundTag":"proxy","Domain":["full:skip.example"],"Port":"443"}
        ]"#;
        let target = TargetRuleRef::ById("manual".into());
        let inspection = inspect(raw, None).unwrap();
        assert_eq!(inspection.selected, Some(target.clone()));
        assert_eq!(inspection.other_importable_count, 1);
        let selected = inspection.candidate.unwrap();
        assert_eq!(selected.index, 0);
        assert_eq!(selected.label, "My rules");
        assert_eq!(selected.personal_count, 1);
        assert_eq!(selected.preserved_pattern_count, 1);
        assert_eq!(selected.position, GfwPosition::Before);
        assert_eq!(
            read_target_rule(raw, &target).unwrap(),
            [entry("one.example", Exact)]
        );
        let imports = list_other_importable_rules(raw, &target).unwrap();
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].position, GfwPosition::Same);
        assert_eq!(imports[0].entries, [entry("anchor.example", Suffix)]);
        assert_eq!(imports[0].skipped.len(), 1);
    }

    #[test]
    fn prefers_remembered_then_unique_managed_and_waits_on_ambiguity() {
        let manual = r#"{"Id":"manual","OutboundTag":"proxy","Domain":["full:one.example"]}"#;
        let other = r#"{"Id":"other","OutboundTag":"proxy","Domain":["full:two.example"]}"#;
        let managed = format!(
            r#"{{"Id":"managed","Remarks":"{MARKER}","OutboundTag":"proxy","Domain":["full:three.example"]}}"#
        );
        let raw = format!("[{GFW},{manual},{other}]");
        assert_eq!(inspect(&raw, None).unwrap().selected, None);
        let target = TargetRuleRef::ById("manual".into());
        let managed_target = TargetRuleRef::ById("managed".into());
        let raw = format!("[{GFW},{other},{managed},{manual}]");
        assert_eq!(inspect(&raw, None).unwrap().selected, Some(managed_target));
        let resolved = inspect(&raw, Some(&target)).unwrap();
        assert_eq!(resolved.selected, Some(target));
        assert_eq!(resolved.candidate.unwrap().index, 3);
        let second_managed = managed.replace("\"managed\"", "\"second\"");
        let raw = format!("[{GFW},{manual},{managed},{second_managed}]");
        assert_eq!(inspect(&raw, None).unwrap().selected, None);
    }

    #[test]
    fn rejects_duplicate_ids_as_targets_even_when_other_row_is_ineligible() {
        let raw = format!(
            r#"[
                {GFW},
                {{"Id":"duplicate","OutboundTag":"proxy","Domain":["full:one.example"]}},
                {{"id":"duplicate","OutboundTag":"direct","Domain":["full:other.example"]}}
            ]"#
        );
        let target = TargetRuleRef::ById("duplicate".into());
        assert!(validate(&raw, &target).is_err());
        assert!(read_target_rule(&raw, &target).is_err());
        assert!(merge(&raw, &target, &[]).is_err());
        assert!(validate(&raw, &TargetRuleRef::ByIndex(1)).is_err());
        assert!(
            !inspect(&raw, Some(&target))
                .unwrap()
                .candidates
                .iter()
                .any(|row| row.index == 1)
        );
    }

    #[test]
    fn edits_in_place_using_available_slots_for_match_and_host_changes() {
        let raw = format!(
            r#"[
                {{"OutboundTag":"direct","Domain":["full:old.example"],"Custom":17}},
                {{"id":"target","domain":["geosite:ai","full:Same.Example.","regexp:^keep","full:old.example","domain:Kept.Example.","keyword:end"],"outboundTag":"proxy","enabled":true,"ruleType":null}},
                {{"Id":"other","OutboundTag":"proxy","Domain":["full:old.example"]}},
                {GFW}
            ]"#
        );
        let data: Value = serde_json::from_str(&raw).unwrap();
        let target = TargetRuleRef::ById("target".into());
        let output = merge(
            &raw,
            &target,
            &[
                entry("same.example", Suffix),
                entry("replaced.example", Exact),
                entry("kept.example", Suffix),
            ],
        )
        .unwrap();
        assert_eq!(output.target_rule, target);
        assert_eq!(output.rule_num, 4);
        let mut expected = data;
        expected[1]["domain"] = json!([
            "geosite:ai",
            "domain:same.example",
            "regexp:^keep",
            "full:replaced.example",
            "domain:Kept.Example.",
            "keyword:end"
        ]);
        assert_eq!(
            serde_json::from_str::<Value>(&output.rule_set).unwrap(),
            expected
        );
        let added = merge(
            &output.rule_set,
            &target,
            &[
                entry("new.example", Exact),
                entry("kept.example", Suffix),
                entry("same.example", Suffix),
                entry("replaced.example", Exact),
            ],
        )
        .unwrap();
        expected[1]["domain"]
            .as_array_mut()
            .unwrap()
            .push(json!("full:new.example"));
        assert_eq!(
            serde_json::from_str::<Value>(&added.rule_set).unwrap(),
            expected
        );
    }

    #[test]
    fn keeps_untouched_rule_objects_verbatim_on_write() {
        let untouched = r#"{ "Remarks" : "Other", "Domain": [ "full:other.example" ], "OutboundTag": "proxy" }"#;
        let target = r#"{"Id":"target","OutboundTag":"proxy","Domain":["full:one.example"]}"#;
        let raw = format!("[{untouched},{target},{GFW}]");
        let updated = merge(
            &raw,
            &TargetRuleRef::ById("target".into()),
            &[entry("two.example", Exact)],
        )
        .unwrap();
        assert!(updated.rule_set.starts_with(&format!("[{untouched},")));
        assert!(updated.rule_set.ends_with(&format!(",{GFW}]")));
    }

    #[test]
    fn clearing_and_readding_reuses_the_same_manual_rule() {
        let raw = format!(
            r#"[
                {{"Id":"manual","OUTBOUNDTAG":"proxy","DOMAIN":["full:one.example"],"enabled":true}},
                {{"Id":"unrelated","OutboundTag":"proxy","Domain":[],"Enabled":false}},
                {GFW}
            ]"#
        );
        let target = TargetRuleRef::ById("manual".into());
        let cleared = merge(&raw, &target, &[]).unwrap();
        assert_eq!(cleared.target_rule, target);
        assert_eq!(cleared.rule_num, 3);
        let value: Value = serde_json::from_str(&cleared.rule_set).unwrap();
        assert_eq!(value[0]["DOMAIN"], json!([]));
        assert_eq!(value[0]["enabled"], false);
        assert!(validate(&cleared.rule_set, &target).is_err());
        validate_target_selection(&cleared.rule_set, &target, &cleared.tracking).unwrap();
        let inspection =
            inspect_rules(&cleared.rule_set, Some(&target), &cleared.tracking).unwrap();
        assert_eq!(inspection.selected, Some(target.clone()));
        assert!(!inspection.candidate.unwrap().enabled);
        assert!(!inspection.candidates.iter().any(|rule| rule.index == 1));
        let after_switch = inspect_rules(
            &cleared.rule_set,
            Some(&TargetRuleRef::CreateManaged),
            &cleared.tracking,
        )
        .unwrap();
        assert!(
            after_switch
                .candidates
                .iter()
                .any(|rule| rule.target_rule == target && !rule.enabled)
        );
        assert_eq!(after_switch.selected, Some(TargetRuleRef::CreateManaged));
        let untouched =
            merge_target_rule(&cleared.rule_set, &target, &[], &cleared.tracking).unwrap();
        assert_eq!(untouched.rule_set, cleared.rule_set);
        assert_eq!(untouched.tracking, cleared.tracking);
        let restored = merge_target_rule(
            &cleared.rule_set,
            &target,
            &[entry("again.example", Exact)],
            &cleared.tracking,
        )
        .unwrap();
        assert!(restored.tracking.auto_disabled.is_empty());
        let restored: Value = serde_json::from_str(&restored.rule_set).unwrap();
        assert_eq!(restored[0]["DOMAIN"], json!(["full:again.example"]));
        assert_eq!(restored[0]["enabled"], true);
        assert_eq!(restored[1], value[1]);
        assert_eq!(restored[2], value[2]);
    }

    #[test]
    fn retains_the_gfw_anchor_when_its_personal_domains_are_removed() {
        let raw = r#"[{"Id":"mixed","OutboundTag":"proxy","Domain":["geosite:gfw","full:one.example", "regexp:^keep"]}]"#;
        let target = TargetRuleRef::ById("mixed".into());
        let inspection = inspect(raw, None).unwrap();
        assert_eq!(inspection.selected, Some(TargetRuleRef::CreateManaged));
        assert_eq!(inspection.candidates.len(), 1);
        assert!(inspection.candidates[0].contains_gfw);
        validate(raw, &target).unwrap();
        let output = merge(raw, &target, &[]).unwrap();
        let row: Value = serde_json::from_str(&output.rule_set).unwrap();
        assert_eq!(row[0]["Domain"], json!(["geosite:gfw", "regexp:^keep"]));
        assert!(has_gfw_tag(&output.rule_set).unwrap());
    }

    #[test]
    fn legacy_binding_gets_an_id_only_after_a_real_change() {
        let raw = format!(
            r#"[ {GFW}, {{"id":"","OutboundTag":"proxy","Domain":["full:Kept.Example.","full:kept.example"]}} ]"#
        );
        let target = TargetRuleRef::ByIndex(1);
        let bound = inspect(&raw, None).unwrap().selected.unwrap();
        assert_eq!(bound, target);
        let guard = target_index_guard(&raw, &target).unwrap().unwrap();
        assert_eq!(guard.len(), 64);
        assert_ne!(
            target_index_guard(&raw.replace("Kept.Example.", "Kept.Example"), &target).unwrap(),
            Some(guard)
        );
        let untouched = merge(&raw, &target, &[entry("kept.example", Exact)]).unwrap();
        assert_eq!(untouched.rule_set, raw);
        assert_eq!(untouched.target_rule, target);
        let edited = merge(&raw, &target, &[entry("new.example", Exact)]).unwrap();
        let TargetRuleRef::ById(id) = &edited.target_rule else {
            panic!("legacy rule was not assigned an ID")
        };
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let rows: Value = serde_json::from_str(&edited.rule_set).unwrap();
        assert_eq!(rows[1]["id"], id.as_str());
        assert_eq!(
            target_index_guard(&edited.rule_set, &edited.target_rule).unwrap(),
            None
        );
        assert!(validate(&edited.rule_set, &target).is_err());
    }

    #[test]
    fn managed_target_is_lazy_and_can_be_removed_after_clearing() {
        let dns = r#"{"RuleType":2,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
        let routing = r#"{"RuleType":1,"OutboundTag":"proxy","Domain":["geosite:gfw"]}"#;
        let raw = format!("[ {dns}, {routing}, {GFW} ]");
        let target = TargetRuleRef::CreateManaged;
        let untouched = merge(&raw, &target, &[]).unwrap();
        assert_eq!(untouched.rule_set, raw);
        assert_eq!(untouched.target_rule, target);
        let created = merge(&raw, &target, &[entry("one.example", Exact)]).unwrap();
        let rows: Value = serde_json::from_str(&created.rule_set).unwrap();
        assert_eq!(rows[0]["RuleType"], 2);
        assert_eq!(rows[1]["Remarks"], MARKER);
        assert_eq!(rows[2]["RuleType"], 1);
        assert_eq!(created.rule_num, 4);
        assert!(
            read_target_rule(&created.rule_set, &target)
                .unwrap()
                .is_empty()
        );
        assert!(validate(&created.rule_set, &target).is_err());
        assert_eq!(
            merge(&created.rule_set, &target, &[]).unwrap().rule_set,
            created.rule_set
        );
        assert!(merge(&created.rule_set, &target, &[entry("two.example", Suffix)]).is_err());
        let TargetRuleRef::ById(ref id) = created.target_rule else {
            panic!("managed creation did not return an ID")
        };
        assert!(created.tracking.created.contains(id));
        let cleared = merge_target_rule(
            &created.rule_set,
            &created.target_rule,
            &[],
            &created.tracking,
        )
        .unwrap();
        assert_eq!(cleared.target_rule, target);
        assert_eq!(cleared.rule_num, 3);
        assert_eq!(cleared.tracking, RuleTracking::default());
        assert_eq!(
            serde_json::from_str::<Value>(&cleared.rule_set).unwrap(),
            serde_json::from_str::<Value>(&raw).unwrap()
        );
    }

    #[test]
    fn reserved_label_and_generated_id_shape_do_not_prove_row_ownership() {
        let id = "23456789abcdef01923456789abcdef0";
        let raw = format!(
            r#"[{{"Id":"{id}","Type":"field","Remarks":"{MARKER}","OutboundTag":"proxy","Domain":["full:one.example"]}},{GFW}]"#
        );
        let target = TargetRuleRef::ById(id.into());
        let output = merge(&raw, &target, &[]).unwrap();
        assert_eq!(output.target_rule, target);
        assert!(output.tracking.created.is_empty());
        assert!(output.tracking.auto_disabled.contains(id));
        let rows: Value = serde_json::from_str(&output.rule_set).unwrap();
        assert_eq!(rows[0]["Id"], id);
        assert_eq!(rows[0]["Domain"], json!([]));
        assert_eq!(rows[0]["Enabled"], false);
    }

    #[test]
    fn serializes_each_target_reference_for_the_frontend() {
        for (target, wire) in [
            (
                TargetRuleRef::ById("stable".into()),
                json!({"kind":"byId","value":"stable"}),
            ),
            (
                TargetRuleRef::ByIndex(2),
                json!({"kind":"byIndex","value":2}),
            ),
            (
                TargetRuleRef::CreateManaged,
                json!({"kind":"createManaged"}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&target).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<TargetRuleRef>(wire).unwrap(),
                target
            );
        }
    }
}

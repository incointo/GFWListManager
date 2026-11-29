use crate::domain::Entry;
use crate::ruleset::{PERSONAL_TAG, RuleError, render_mapping, render_ruleset, validate_mapping};
use crate::store::{
    MAPPING_FILE, RULES_FILE, RulesStore, StoreError, persist, read_if_present, stage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum HotError {
    #[error("现有自定义映射已使用「{PERSONAL_TAG}」，无法接管该标签。")]
    TagCollision,
    #[error("无法读取现有的 v2rayN 自定义规则集映射「{}」。{source}", .path.display())]
    MappingIo { path: PathBuf, source: io::Error },
    #[error("v2rayN 自定义规则集映射应包含 JSON 记录数组。")]
    MappingFormat,
    #[error("v2rayN 自定义规则集映射的文本编码无效。")]
    MappingEncoding,
    #[error("无法还原本地热重载文件。{rollback} 原始错误为 {write}")]
    Rollback {
        write: StoreError,
        rollback: StoreError,
    },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    InvalidRules(#[from] RuleError),
}

impl HotError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::TagCollision => "hot_reload_tag_conflict",
            Self::MappingFormat | Self::MappingEncoding | Self::InvalidRules(_) => "invalid_rules",
            Self::MappingIo { .. } | Self::Rollback { .. } => "io",
            Self::Store(error) => error.code(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct HotPaths {
    pub source: PathBuf,
    pub mapping: PathBuf,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct HotContents {
    pub source: Option<Vec<u8>>,
    pub mapping: Option<Vec<u8>>,
}

impl HotPaths {
    pub(crate) fn new(app_data: &Path, generation: Uuid) -> Self {
        let directory = app_data
            .join("v2rayn-hot-reload")
            .join(generation.simple().to_string());
        Self {
            source: directory.join(RULES_FILE),
            mapping: directory.join(MAPPING_FILE),
        }
    }

    pub(crate) fn store(&self) -> RulesStore {
        RulesStore::new(
            self.source
                .parent()
                .expect("hot-reload generation directory")
                .to_owned(),
        )
    }

    pub(crate) fn read(&self) -> Result<HotContents, HotError> {
        Ok(HotContents {
            source: read_if_present(&self.source)?,
            mapping: read_if_present(&self.mapping)?,
        })
    }

    pub(crate) fn initial_contents(
        &self,
        installation_folder: &Path,
        original_mapping: Option<&str>,
        entries: &[Entry],
    ) -> Result<HotContents, HotError> {
        let mut records = match original_mapping.filter(|path| !path.is_empty()) {
            Some(path) => {
                let path = installation_folder.join(path);
                let bytes =
                    fs::read(&path).map_err(|source| HotError::MappingIo { path, source })?;
                mapping_records(&mapping_json(&bytes)?)?
            }
            None => Vec::new(),
        };
        if reserved_count(&records)? != 0 {
            return Err(HotError::TagCollision);
        }
        records.extend(mapping_records(&render_mapping(&self.source)?)?);
        Ok(HotContents {
            source: Some(render_ruleset(entries)?),
            mapping: Some(serde_json::to_vec_pretty(&records).map_err(RuleError::from)?),
        })
    }

    pub(crate) fn validate_mapping(&self) -> Result<String, HotError> {
        let bytes = fs::read(&self.mapping).map_err(|source| HotError::MappingIo {
            path: self.mapping.clone(),
            source,
        })?;
        let json = mapping_json(&bytes)?;
        if reserved_count(&mapping_records(&json)?)? > 1 {
            return Err(HotError::TagCollision);
        }
        validate_mapping(&json, &self.source)?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    pub(crate) fn replace(
        &self,
        previous: &HotContents,
        next: &HotContents,
    ) -> Result<(), HotError> {
        if self.read()? != *previous {
            return Err(StoreError::Conflict.into());
        }
        let previous_source = previous.source.as_deref();
        let next_source = next.source.as_deref();
        replace_file(&self.source, previous_source, next_source)?;
        if let Err(write) = replace_file(
            &self.mapping,
            previous.mapping.as_deref(),
            next.mapping.as_deref(),
        ) {
            if let Err(rollback) = replace_file(&self.source, next_source, previous_source) {
                return Err(HotError::Rollback { write, rollback });
            }
            return Err(write.into());
        }
        Ok(())
    }
}

fn mapping_records(bytes: &[u8]) -> Result<Vec<Box<RawValue>>, HotError> {
    serde_json::from_slice(bytes).map_err(|_| HotError::MappingFormat)
}

fn mapping_json(bytes: &[u8]) -> Result<Vec<u8>, HotError> {
    let mut json = match bytes {
        [0xff, 0xfe, 0, 0, text @ ..] => read_utf32(text, u32::from_le_bytes)?,
        [0, 0, 0xfe, 0xff, text @ ..] => read_utf32(text, u32::from_be_bytes)?,
        [0xff, 0xfe, text @ ..] => read_utf16(text, u16::from_le_bytes)?,
        [0xfe, 0xff, text @ ..] => read_utf16(text, u16::from_be_bytes)?,
        bytes => {
            let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            str::from_utf8(text).map_err(|_| HotError::MappingEncoding)?;
            text.to_vec()
        }
    };
    let mut cursor = 0;
    let mut quoted = false;
    while cursor < json.len() {
        match json[cursor] {
            b'\\' if quoted => cursor += 2,
            b'"' => {
                quoted = !quoted;
                cursor += 1;
            }
            b'/' if !quoted => {
                let end = match json.get(cursor + 1) {
                    Some(b'/') => json[cursor + 2..]
                        .iter()
                        .position(|&byte| matches!(byte, b'\r' | b'\n'))
                        .map_or(json.len(), |offset| cursor + 2 + offset),
                    Some(b'*') => json[cursor + 2..]
                        .windows(2)
                        .position(|pair| pair == b"*/")
                        .map(|offset| cursor + 4 + offset)
                        .ok_or(HotError::MappingFormat)?,
                    _ => {
                        cursor += 1;
                        continue;
                    }
                };
                // Replace comments with whitespace so they never join adjacent JSON tokens.
                json[cursor..end].fill(b' ');
                cursor = end;
            }
            _ => cursor += 1,
        }
    }
    Ok(json)
}

fn read_utf16(bytes: &[u8], decode: fn([u8; 2]) -> u16) -> Result<Vec<u8>, HotError> {
    let (words, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(HotError::MappingEncoding);
    }
    let units = words.iter().copied().map(decode);
    let text: String = char::decode_utf16(units)
        .collect::<Result<_, _>>()
        .map_err(|_| HotError::MappingEncoding)?;
    Ok(text.into_bytes())
}

fn read_utf32(bytes: &[u8], decode: fn([u8; 4]) -> u32) -> Result<Vec<u8>, HotError> {
    let (words, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(HotError::MappingEncoding);
    }
    let text: String = words
        .iter()
        .copied()
        .map(decode)
        .map(char::from_u32)
        .collect::<Option<_>>()
        .ok_or(HotError::MappingEncoding)?;
    Ok(text.into_bytes())
}

fn reserved_count(records: &[Box<RawValue>]) -> Result<usize, HotError> {
    let mut count = 0;
    for record in records {
        let record: Value =
            serde_json::from_str(record.get()).map_err(|_| HotError::MappingFormat)?;
        let fields = record.as_object().ok_or(HotError::MappingFormat)?;
        count += fields
            .iter()
            .filter(|(key, value)| {
                key.eq_ignore_ascii_case("tag")
                    && value
                        .as_str()
                        .is_some_and(|tag| tag.trim().eq_ignore_ascii_case(PERSONAL_TAG))
            })
            .count();
    }
    Ok(count)
}

fn replace_file(
    path: &Path,
    previous: Option<&[u8]>,
    next: Option<&[u8]>,
) -> Result<(), StoreError> {
    if previous == next {
        return Ok(());
    }
    let staged = next.map(|bytes| stage(path, bytes)).transpose()?;
    if read_if_present(path)?.as_deref() != previous {
        return Err(StoreError::Conflict);
    }
    match staged {
        Some(staged) => persist(staged, path, previous.is_some()),
        None => fs::remove_file(path).map_err(|source| StoreError::Io {
            operation: "移除热重载文件",
            path: path.to_owned(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::MatchKind;
    use serde_json::json;

    #[test]
    fn merges_mappings_without_writing_the_existing_file() {
        let sandbox = tempfile::tempdir().unwrap();
        let installation = sandbox.path().join("v2rayN");
        fs::create_dir(&installation).unwrap();
        let existing = installation.join("previous.json");
        let original = r#"{ "tag": "geosite-cn", "type": "local", "format": "binary", "path": "other.srs", "new_setting": true }"#;
        let previous = format!("\u{feff}[{original}]");
        fs::write(&existing, &previous).unwrap();
        let paths = HotPaths::new(sandbox.path(), uuid::Uuid::new_v4());
        let contents = paths
            .initial_contents(&installation, Some("previous.json"), &[])
            .unwrap();
        let mapping = contents.mapping.as_deref().unwrap();
        assert!(std::str::from_utf8(mapping).unwrap().contains(original));
        let rows: Vec<Value> = serde_json::from_slice(mapping).unwrap();
        assert_eq!(
            rows[1],
            json!({
                "tag": "geosite-personal-proxy", "type": "local", "format": "source", "path": paths.source
            })
        );
        paths.replace(&HotContents::default(), &contents).unwrap();
        assert_eq!(fs::read_to_string(existing).unwrap(), previous);
        paths.validate_mapping().unwrap();
        assert!(paths.store().load_list().unwrap().entries.is_empty());
        assert_eq!(
            fs::read(&paths.source).unwrap(),
            br#"{"version":3,"rules":[]}"#
        );
    }

    #[test]
    fn refuses_an_existing_reserved_mapping_tag() {
        let sandbox = tempfile::tempdir().unwrap();
        let existing = sandbox.path().join("previous.json");
        fs::write(&existing, br#"[{"Tag":"Geosite-Personal-Proxy"}]"#).unwrap();
        let paths = HotPaths::new(sandbox.path(), uuid::Uuid::new_v4());
        assert!(matches!(
            paths.initial_contents(sandbox.path(), Some("previous.json"), &[]),
            Err(HotError::TagCollision)
        ));
        assert!(!paths.mapping.exists());
    }

    #[test]
    fn accepts_native_json_comments_and_keeps_original_mapping() {
        let sandbox = tempfile::tempdir().unwrap();
        let original_path = sandbox.path().join("previous.json");
        let original = r#"/* notes */ [
            // retain relative order and each string value
            {"tag":"geosite-existing", "url":"https://example.test/*set*/", "name":"\"//literal"}
        ] // tail"#;
        fs::write(&original_path, original).unwrap();
        let paths = HotPaths::new(sandbox.path(), Uuid::new_v4());
        let some = Some("previous.json");
        let files = paths.initial_contents(sandbox.path(), some, &[]).unwrap();
        paths.replace(&HotContents::default(), &files).unwrap();
        let rows: Vec<Value> = serde_json::from_slice(files.mapping.as_ref().unwrap()).unwrap();
        assert_eq!(rows[0]["url"], "https://example.test/*set*/");
        assert_eq!(rows[0]["name"], "\"//literal");
        assert_eq!(fs::read_to_string(&original_path).unwrap(), original);
        paths.validate_mapping().unwrap();

        fs::write(original_path, "[] /* unclosed block comment").unwrap();
        assert!(matches!(
            paths.initial_contents(sandbox.path(), some, &[]),
            Err(HotError::MappingFormat)
        ));
    }

    #[test]
    fn reads_utf16_and_utf32_bom_mappings() {
        let sandbox = tempfile::tempdir().unwrap();
        let original = r#"[{"tag":"geosite-额外"}]"#;
        let mut utf16 = vec![0xfe, 0xff];
        utf16.extend(original.encode_utf16().flat_map(u16::to_be_bytes));
        let mut utf32 = vec![0xff, 0xfe, 0, 0];
        utf32.extend(
            original
                .chars()
                .flat_map(|char| (char as u32).to_le_bytes()),
        );
        let existing = sandbox.path().join("previous.json");
        let paths = HotPaths::new(sandbox.path(), Uuid::new_v4());
        for bytes in [utf16, utf32] {
            fs::write(&existing, &bytes).unwrap();
            let contents = paths
                .initial_contents(sandbox.path(), Some("previous.json"), &[])
                .unwrap();
            let rows: Vec<Value> =
                serde_json::from_slice(contents.mapping.as_ref().unwrap()).unwrap();
            assert_eq!(rows[0]["tag"], "geosite-额外");
            assert_eq!(fs::read(&existing).unwrap(), bytes);
        }
    }

    #[test]
    fn edits_use_the_generation_source_and_preserve_offline_files() {
        let sandbox = tempfile::tempdir().unwrap();
        let offline = RulesStore::new(sandbox.path().to_owned())
            .initialize_binding()
            .unwrap();
        let paths = HotPaths::new(sandbox.path(), uuid::Uuid::new_v4());
        let generation_before = paths.initial_contents(sandbox.path(), None, &[]).unwrap();
        paths
            .replace(&HotContents::default(), &generation_before)
            .unwrap();
        let store = paths.store();
        let before = store.load_list().unwrap();
        assert!(!before.can_restore);
        let entries = [Entry {
            host: "new.example".into(),
            match_kind: MatchKind::Suffix,
        }];
        let after = store.apply_list(&entries, &before.revision).unwrap();
        assert_eq!(store.load_list().unwrap().entries, entries);
        assert_eq!(
            fs::read(offline.rules_path).unwrap(),
            br#"{"version":3,"rules":[]}"#
        );
        let restored = store.restore_previous(&after.revision).unwrap();
        assert!(restored.entries.is_empty());
        assert_eq!(paths.read().unwrap(), generation_before);
    }
}

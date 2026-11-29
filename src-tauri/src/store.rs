use crate::domain::Entry;
use crate::ruleset::{RuleError, parse_ruleset, render_mapping, render_ruleset, validate_mapping};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use tempfile::{Builder, TempPath};

pub(crate) const RULES_FILE: &str = "personal-proxy.json";
pub(crate) const MAPPING_FILE: &str = "v2rayn-rulesets.json";
const BACKUP_DIR: &str = ".backups";
static STORE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub entries: Vec<Entry>,
    pub revision: String,
    pub can_restore: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingPaths {
    pub rules_path: PathBuf,
    pub mapping_path: PathBuf,
    pub data_dir: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("规则文件已更改，请重新读取后再应用。")]
    Conflict,
    #[error("没有可恢复的上一版名单。")]
    NoBackup,
    #[error("规则存储暂不可用。")]
    Busy,
    #[error(transparent)]
    InvalidRules(#[from] RuleError),
    #[error("无法{operation}「{}」。{source}", .path.display())]
    Io {
        operation: &'static str,
        path: PathBuf,
        source: io::Error,
    },
}

impl StoreError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Conflict => "conflict",
            Self::NoBackup => "no_backup",
            Self::Busy => "busy",
            Self::InvalidRules(_) => "invalid_rules",
            Self::Io { .. } => "io",
        }
    }
}

pub struct RulesStore {
    root: PathBuf,
}

struct CurrentSource {
    bytes: Vec<u8>,
    revision: String,
    present: bool,
}

impl RulesStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn load_list(&self) -> Result<Snapshot, StoreError> {
        let _lock = lock_store()?;
        let current = self.read_current()?;
        Ok(Snapshot {
            entries: parse_ruleset(&current.bytes)?,
            can_restore: current.present && self.previous_path(&current.revision).is_file(),
            revision: current.revision,
        })
    }

    pub fn apply_list(
        &self,
        entries: &[Entry],
        expected_revision: &str,
    ) -> Result<Snapshot, StoreError> {
        let _lock = lock_store()?;
        let current = self.checked_current(expected_revision)?;
        let candidate = render_ruleset(entries)?;
        self.publish(current, &candidate)
    }

    pub fn restore_previous(&self, expected_revision: &str) -> Result<Snapshot, StoreError> {
        let _lock = lock_store()?;
        let current = self.checked_current(expected_revision)?;
        if !current.present {
            return Err(StoreError::NoBackup);
        }
        let backup = self.previous_path(&current.revision);
        let candidate = read_if_present(&backup)?.ok_or(StoreError::NoBackup)?;
        self.publish(current, &candidate)
    }

    pub fn initialize_binding(&self) -> Result<BindingPaths, StoreError> {
        let _lock = lock_store()?;
        let data_dir = std::path::absolute(&self.root)
            .map_err(|error| file_error("定位应用数据目录", &self.root, error))?;
        let rules_path = data_dir.join(RULES_FILE);
        let mapping_path = data_dir.join(MAPPING_FILE);
        create_if_missing(&rules_path, &render_ruleset(&[])?)?;
        create_if_missing(&mapping_path, &render_mapping(&rules_path)?)?;
        let mapping = fs::read(&mapping_path)
            .map_err(|error| file_error("读取映射文件", &mapping_path, error))?;
        validate_mapping(&mapping, &rules_path)?;
        Ok(BindingPaths {
            rules_path,
            mapping_path,
            data_dir,
        })
    }

    fn read_current(&self) -> Result<CurrentSource, StoreError> {
        let (bytes, present) = match read_if_present(&self.root.join(RULES_FILE))? {
            Some(bytes) => (bytes, true),
            None => (render_ruleset(&[])?, false),
        };
        Ok(CurrentSource {
            revision: revision(&bytes),
            bytes,
            present,
        })
    }

    fn checked_current(&self, expected_revision: &str) -> Result<CurrentSource, StoreError> {
        let current = self.read_current()?;
        if current.revision != expected_revision {
            return Err(StoreError::Conflict);
        }
        Ok(current)
    }

    fn previous_path(&self, revision: &str) -> PathBuf {
        self.root.join(BACKUP_DIR).join(format!("{revision}.json"))
    }

    fn publish(&self, current: CurrentSource, candidate: &[u8]) -> Result<Snapshot, StoreError> {
        let current_entries = parse_ruleset(&current.bytes)?;
        let previous = self.previous_path(&current.revision);
        if current.bytes == candidate {
            return Ok(Snapshot {
                entries: current_entries,
                can_restore: current.present && previous.is_file(),
                revision: current.revision,
            });
        }

        let source = self.root.join(RULES_FILE);
        let staged = stage(&source, candidate)?;
        let staged_bytes =
            fs::read(&staged).map_err(|error| file_error("验证候选规则文件", &source, error))?;
        if staged_bytes != candidate {
            return Err(RuleError::ChangedCandidate.into());
        }
        let entries = parse_ruleset(&staged_bytes)?;
        let next_revision = revision(&staged_bytes);

        // The live revision selects the active backup, so a failed rename leaves its rollback point intact.
        let next_previous = self.previous_path(&next_revision);
        persist(stage(&next_previous, &current.bytes)?, &next_previous, true)?;
        let committed = self
            .checked_current(&current.revision)
            .and_then(|live| persist(staged, &source, live.present));
        if let Err(error) = committed {
            let _ = fs::remove_file(next_previous);
            return Err(error);
        }

        let _ = fs::remove_file(previous);
        Ok(Snapshot {
            entries,
            revision: next_revision,
            can_restore: true,
        })
    }
}

fn lock_store() -> Result<MutexGuard<'static, ()>, StoreError> {
    STORE_LOCK.lock().map_err(|_| StoreError::Busy)
}

fn revision(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn file_error(operation: &'static str, path: &Path, source: io::Error) -> StoreError {
    StoreError::Io {
        operation,
        path: path.to_owned(),
        source,
    }
}

pub(crate) fn read_if_present(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(file_error("读取文件", path, error)),
    }
}

fn create_if_missing(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    if file_exists(path)? {
        return Ok(());
    }
    match persist(stage(path, bytes)?, path, false) {
        Err(StoreError::Io { ref source, .. })
            if source.kind() == io::ErrorKind::AlreadyExists && file_exists(path)? =>
        {
            Ok(())
        }
        result => result,
    }
}

fn file_exists(path: &Path) -> Result<bool, StoreError> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(file_error(
            "使用文件",
            path,
            io::Error::new(io::ErrorKind::InvalidInput, "该路径不是常规文件。"),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(file_error("检查文件", path, error)),
    }
}

pub(crate) fn stage(path: &Path, bytes: &[u8]) -> Result<TempPath, StoreError> {
    let directory = path.parent().expect("store files have a parent directory");
    fs::create_dir_all(directory).map_err(|error| file_error("创建目录", directory, error))?;
    let directory =
        fs::canonicalize(directory).map_err(|error| file_error("定位目录", directory, error))?;
    let mut staged = Builder::new()
        .prefix(".rules-")
        .tempfile_in(directory)
        .map_err(|error| file_error("创建临时文件", path, error))?;
    staged
        .write_all(bytes)
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|error| file_error("写入临时文件", path, error))?;
    Ok(staged.into_temp_path())
}

pub(crate) fn persist(staged: TempPath, path: &Path, replace: bool) -> Result<(), StoreError> {
    // TempPath uses MoveFileExW on Windows. Both names are in the same directory and volume.
    let destination = staged
        .parent()
        .expect("a staged file has a parent directory")
        .join(path.file_name().expect("store files have a name"));
    let result = if replace {
        staged.persist(destination)
    } else {
        staged.persist_noclobber(destination)
    };
    result.map_err(|error| file_error("发布文件", path, error.error))
}

use crate::domain::MatchKind;
use crate::v2rayn_rules::{HotRuleLayout, RuleTracking, TargetRuleRef};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const SETTINGS_FILE: &str = "v2rayn-folder.json";
static SETTINGS_WRITE: Mutex<()> = Mutex::new(());

pub(crate) const DEFAULT_QUICK_ADD_SHORTCUT: &str = "Alt+Shift+G";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct TrayPreferences {
    pub close_to_tray: bool,
    pub shortcut_enabled: bool,
    pub shortcut: String,
    pub default_match_kind: MatchKind,
    pub strip_www: bool,
}

impl Default for TrayPreferences {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            shortcut_enabled: true,
            shortcut: DEFAULT_QUICK_ADD_SHORTCUT.into(),
            default_match_kind: MatchKind::Suffix,
            strip_www: true,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    targets: Vec<ProfileTarget>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    auto_restart_folders: Vec<PathBuf>,
    #[serde(skip_serializing_if = "is_default_tray_preferences")]
    tray: TrayPreferences,
}

fn is_default_tray_preferences(preferences: &TrayPreferences) -> bool {
    *preferences == TrayPreferences::default()
}

pub(crate) fn load_tray_preferences(data_dir: &Path) -> io::Result<TrayPreferences> {
    Ok(read_settings(data_dir)?.tray)
}

pub(crate) fn save_tray_preferences(
    data_dir: &Path,
    preferences: &TrayPreferences,
) -> io::Result<()> {
    let _guard = lock_settings()?;
    let mut settings = read_settings(data_dir)?;
    settings.tray = preferences.clone();
    write_settings(data_dir, &settings)
}

#[derive(Deserialize, Serialize)]
struct ProfileTarget {
    folder: PathBuf,
    profile_id: String,
    #[serde(flatten)]
    state: SavedProfile,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct SavedTarget {
    pub target_rule: TargetRuleRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_guard: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct SavedProfile {
    #[serde(flatten)]
    pub binding: Option<SavedTarget>,
    pub tracking: RuleTracking,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hot_reload: Option<SavedHotReload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hot_transition: Option<Box<HotTransition>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct SavedHotReload {
    pub generation: uuid::Uuid,
    pub previous_mapping: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<HotRuleLayout>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct HotTransition {
    pub mapping_before: Option<String>,
    pub mapping_after: Option<String>,
    pub next: SavedProfile,
}

pub(crate) fn auto_restart(data_dir: &Path, folder: &Path) -> io::Result<bool> {
    Ok(read_settings(data_dir)?
        .auto_restart_folders
        .iter()
        .any(|saved| saved == folder))
}

pub(crate) fn set_auto_restart(data_dir: &Path, folder: &Path, enabled: bool) -> io::Result<()> {
    let _guard = lock_settings()?;
    let mut settings = read_settings(data_dir)?;
    settings
        .auto_restart_folders
        .retain(|saved| saved != folder);
    if enabled {
        settings.auto_restart_folders.push(folder.to_owned());
    }
    write_settings(data_dir, &settings)
}

pub(crate) fn get_profile_state(
    data_dir: &Path,
    folder: &Path,
    profile_id: &str,
) -> io::Result<SavedProfile> {
    Ok(settings_for_folder_choice(data_dir)?
        .targets
        .into_iter()
        .find(|profile| profile.folder == folder && profile.profile_id == profile_id)
        .map(|profile| profile.state)
        .unwrap_or_default())
}

pub(crate) fn save_profile_state(
    data_dir: &Path,
    folder: &Path,
    profile_id: &str,
    state: &SavedProfile,
) -> io::Result<()> {
    let _guard = lock_settings()?;
    let mut settings = settings_for_folder_choice(data_dir)?;
    let existing = settings
        .targets
        .iter()
        .position(|profile| profile.folder == folder && profile.profile_id == profile_id);
    let empty = *state == SavedProfile::default();
    match (existing, empty) {
        (None, true) => return Ok(()),
        (Some(index), true) => {
            settings.targets.remove(index);
        }
        (Some(index), false) => {
            if settings.targets[index].state == *state {
                return Ok(());
            }
            settings.targets[index].state = state.clone();
        }
        (None, false) => settings.targets.push(ProfileTarget {
            folder: folder.to_owned(),
            profile_id: profile_id.to_owned(),
            state: state.clone(),
        }),
    }
    write_settings(data_dir, &settings)
}

pub fn load_folder(data_dir: &Path) -> io::Result<Option<PathBuf>> {
    Ok(read_settings(data_dir)?.folder)
}

pub fn save_folder(data_dir: &Path, folder: Option<&Path>) -> io::Result<()> {
    let _guard = lock_settings()?;
    let mut settings = settings_for_folder_choice(data_dir)?;
    settings.folder = folder.map(Path::to_owned);
    write_settings(data_dir, &settings)
}

fn settings_for_folder_choice(data_dir: &Path) -> io::Result<Settings> {
    match read_settings(data_dir) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(Settings::default()),
        result => result,
    }
}

fn read_settings(data_dir: &Path) -> io::Result<Settings> {
    match fs::read(data_dir.join(SETTINGS_FILE)) {
        Ok(bytes) => {
            let json = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
            serde_json::from_slice(json)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error),
    }
}

fn write_settings(data_dir: &Path, settings: &Settings) -> io::Result<()> {
    let destination = data_dir.join(SETTINGS_FILE);
    if settings.folder.is_none()
        && settings.targets.is_empty()
        && settings.auto_restart_folders.is_empty()
        && is_default_tray_preferences(&settings.tray)
    {
        return match fs::remove_file(destination) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    fs::create_dir_all(data_dir)?;
    let mut file = tempfile::NamedTempFile::new_in(data_dir)?;
    serde_json::to_writer(&mut file, settings)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.into_temp_path()
        .persist(destination)
        .map_err(|error| error.error)
}

fn lock_settings() -> io::Result<MutexGuard<'static, ()>> {
    SETTINGS_WRITE
        .lock()
        .map_err(|_| io::Error::other("v2rayN settings unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_settings_upgrade_without_discarding_the_connection() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let selected = root.join("v2rayN");
        save_folder(root, Some(&selected)).unwrap();
        set_auto_restart(root, &selected, true).unwrap();
        assert_eq!(
            load_tray_preferences(root).unwrap(),
            TrayPreferences::default()
        );
        let preferences = TrayPreferences {
            shortcut_enabled: false,
            default_match_kind: MatchKind::Exact,
            ..TrayPreferences::default()
        };
        save_tray_preferences(root, &preferences).unwrap();
        assert_eq!(load_tray_preferences(root).unwrap(), preferences);
        assert!(auto_restart(root, &selected).unwrap());
        assert_eq!(load_folder(root).unwrap(), Some(selected));
        save_folder(root, None).unwrap();
        assert_eq!(load_tray_preferences(root).unwrap(), preferences);
    }

    fn get_binding(data: &Path, folder: &Path, id: &str) -> io::Result<Option<SavedTarget>> {
        Ok(get_profile_state(data, folder, id)?.binding)
    }

    fn save_binding(
        data: &Path,
        folder: &Path,
        id: &str,
        target: Option<&SavedTarget>,
    ) -> io::Result<()> {
        let mut state = get_profile_state(data, folder, id)?;
        state.binding = target.cloned();
        save_profile_state(data, folder, id, &state)
    }

    #[test]
    fn remembers_switches_and_disconnects_folder() {
        let data = tempfile::tempdir().unwrap();
        let from = data.path().join("带空格 v2rayN");
        let to = data.path().join("下一安装目录");
        assert_eq!(load_folder(data.path()).unwrap(), None);
        save_folder(data.path(), Some(&from)).unwrap();
        assert_eq!(load_folder(data.path()).unwrap(), Some(from));
        save_folder(data.path(), Some(&to)).unwrap();
        assert_eq!(load_folder(data.path()).unwrap(), Some(to));
        save_folder(data.path(), None).unwrap();
        assert_eq!(load_folder(data.path()).unwrap(), None);
    }
    #[test]
    fn migrates_legacy_folder_settings_and_scopes_remembered_targets() {
        let data = tempfile::tempdir().unwrap();
        let from = data.path().join("含空格 v2rayN");
        let to = data.path().join("另一个 v2rayN");
        let settings = data.path().join(SETTINGS_FILE);
        std::fs::write(
            &settings,
            serde_json::to_vec(&serde_json::json!({ "folder": from })).unwrap(),
        )
        .unwrap();
        assert_eq!(load_folder(data.path()).unwrap(), Some(from.clone()));
        assert_eq!(get_binding(data.path(), &from, "profile-a").unwrap(), None);

        let first = SavedTarget {
            target_rule: TargetRuleRef::ByIndex(1),
            index_guard: Some("row-fingerprint".into()),
        };
        let second = SavedTarget {
            target_rule: TargetRuleRef::ById("second".into()),
            index_guard: None,
        };
        save_binding(data.path(), &from, "profile-a", Some(&first)).unwrap();
        save_binding(data.path(), &from, "profile-b", Some(&second)).unwrap();
        save_binding(data.path(), &to, "profile-a", Some(&second)).unwrap();
        assert_eq!(
            get_binding(data.path(), &from, "profile-a").unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            get_binding(data.path(), &from, "profile-b").unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            get_binding(data.path(), &to, "profile-a").unwrap(),
            Some(second.clone())
        );

        save_folder(data.path(), Some(&to)).unwrap();
        save_folder(data.path(), None).unwrap();
        assert_eq!(load_folder(data.path()).unwrap(), None);
        assert_eq!(
            get_binding(data.path(), &from, "profile-a").unwrap(),
            Some(first)
        );

        save_binding(data.path(), &from, "profile-a", None).unwrap();
        assert_eq!(get_binding(data.path(), &from, "profile-a").unwrap(), None);
        assert_eq!(
            get_binding(data.path(), &from, "profile-b").unwrap(),
            Some(second)
        );
    }
    #[test]
    fn remembers_tracked_rules_even_without_an_active_binding() {
        let data = tempfile::tempdir().unwrap();
        let folder = data.path().join("v2rayN");
        let mut state = SavedProfile::default();
        state.tracking.created.insert("managed".into());
        state.tracking.auto_disabled.insert("disabled".into());
        save_folder(data.path(), Some(&folder)).unwrap();
        save_profile_state(data.path(), &folder, "profile", &state).unwrap();
        save_folder(data.path(), None).unwrap();
        assert_eq!(
            get_profile_state(data.path(), &folder, "profile").unwrap(),
            state
        );
        assert_eq!(
            get_profile_state(data.path(), &folder, "another").unwrap(),
            SavedProfile::default()
        );
        state.binding = Some(SavedTarget {
            target_rule: TargetRuleRef::ById("chosen".into()),
            index_guard: None,
        });
        save_profile_state(data.path(), &folder, "profile", &state).unwrap();
        assert_eq!(
            get_profile_state(data.path(), &folder, "profile").unwrap(),
            state
        );
    }
}

mod connection;
pub mod domain;
pub mod ruleset;
pub mod store;
pub mod v2rayn_profile;
pub mod v2rayn_rules;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

use crate::domain::{BatchPreview, Entry, ImportRule, MatchKind};
use crate::store::{BindingPaths, RulesStore, Snapshot, StoreError};
use crate::v2rayn_profile::{ProfileError, ProfileSnapshot, V2raynProfile};
use crate::v2rayn_rules::{OtherRuleImport, TargetRuleRef};

#[derive(Debug, Serialize)]
struct CommandError {
    code: &'static str,
    message: String,
}

impl CommandError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<StoreError> for CommandError {
    fn from(error: StoreError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

impl From<ProfileError> for CommandError {
    fn from(error: ProfileError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

#[derive(Serialize)]
struct ImportFile {
    rules: Vec<ImportRule>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum AppSnapshot {
    Offline(Snapshot),
    Connected(Box<ProfileSnapshot>),
}

struct AppState {
    data_dir: PathBuf,
    offline: RulesStore,
    connection_lock: Mutex<()>,
}

impl AppState {
    fn new(data_dir: PathBuf) -> Self {
        Self {
            offline: RulesStore::new(data_dir.clone()),
            data_dir,
            connection_lock: Mutex::new(()),
        }
    }

    fn lock_connection(&self) -> Result<MutexGuard<'_, ()>, CommandError> {
        self.connection_lock
            .lock()
            .map_err(|_| CommandError::new("busy", "v2rayN 连接繁忙，请重试。"))
    }

    fn current_profile(&self) -> Result<Option<V2raynProfile>, CommandError> {
        let folder = connection::load_folder(&self.data_dir).map_err(|_| {
            CommandError::new(
                "needs_v2rayn",
                "无法读取保存的 v2rayN 目录。请选择目录重新连接。",
            )
        })?;
        Ok(folder.map(|folder| V2raynProfile::new(folder, self.data_dir.clone())))
    }

    fn save_folder(&self, folder: Option<&Path>) -> Result<(), CommandError> {
        connection::save_folder(&self.data_dir, folder)
            .map_err(|_| CommandError::new("connection", "无法保存 v2rayN 连接设置。"))
    }
}

#[tauri::command]
fn load_list(state: State<'_, AppState>) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    match state.current_profile()? {
        Some(profile) => Ok(AppSnapshot::Connected(Box::new(profile.load()?))),
        None => Ok(AppSnapshot::Offline(state.offline.load_list()?)),
    }
}

#[tauri::command]
async fn choose_v2rayn_folder(app: AppHandle) -> Result<Option<AppSnapshot>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut dialog = app.dialog().file().set_title("选择 v2rayN 解压目录");
        if let Ok(desktop) = app.path().desktop_dir() {
            dialog = dialog.set_directory(desktop);
        }
        let Some(selected) = dialog.blocking_pick_folder() else {
            return Ok(None);
        };
        let folder = selected
            .into_path()
            .map_err(|_| CommandError::new("needs_v2rayn", "请选择本机的 v2rayN 解压目录。"))?;
        let state = app.state::<AppState>();
        let _lock = state.lock_connection()?;
        let snapshot = V2raynProfile::new(folder, state.data_dir.clone()).load()?;
        state.save_folder(Some(&snapshot.connection.folder))?;
        Ok(Some(AppSnapshot::Connected(Box::new(snapshot))))
    })
    .await
    .map_err(|_| CommandError::new("connection", "目录选择窗口未能完成。"))?
}

#[tauri::command]
fn disconnect_v2rayn(state: State<'_, AppState>) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    let offline = state.offline.load_list()?;
    state.save_folder(None)?;
    Ok(AppSnapshot::Offline(offline))
}

#[tauri::command]
fn preview_inputs(text: String, match_kind: MatchKind) -> BatchPreview {
    domain::preview_inputs(&text, match_kind)
}

#[tauri::command]
async fn select_v2rayn_import(app: AppHandle) -> Result<Option<ImportFile>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(selected) = app
            .dialog()
            .file()
            .add_filter("v2rayN JSON", &["json"])
            .blocking_pick_file()
        else {
            return Ok(None);
        };
        let path = selected
            .into_path()
            .map_err(|_| CommandError::new("import", "请选择本地 JSON 文件。"))?;
        read_import_file(&path).map(Some)
    })
    .await
    .map_err(|_| CommandError::new("import", "文件选择窗口未能完成。"))?
}

fn read_import_file(path: &Path) -> Result<ImportFile, CommandError> {
    const MAX_BYTES: usize = 4 * 1024 * 1024;
    let file = File::open(path).map_err(|_| CommandError::new("import", "无法打开所选文件。"))?;
    if !file
        .metadata()
        .map_err(|_| CommandError::new("import", "无法读取所选文件。"))?
        .is_file()
    {
        return Err(CommandError::new("import", "请选择常规 JSON 文件。"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| CommandError::new("import", "无法读取所选文件。"))?;
    if bytes.len() > MAX_BYTES {
        return Err(CommandError::new("import", "路由 JSON 文件超过 4 MB。"));
    }
    let input = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .map_err(|_| CommandError::new("import", "请选择 UTF-8 编码的 v2rayN 路由 JSON。"))?;
    let rules = domain::list_v2rayn_rules(input)
        .map_err(|error| CommandError::new("import", error.to_string()))?;
    Ok(ImportFile { rules })
}

#[tauri::command]
fn apply_list(
    entries: Vec<Entry>,
    expected_revision: String,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    match state.current_profile()? {
        Some(profile) => Ok(AppSnapshot::Connected(Box::new(
            profile.apply(&entries, &expected_revision)?,
        ))),
        None => Ok(AppSnapshot::Offline(
            state.offline.apply_list(&entries, &expected_revision)?,
        )),
    }
}

#[tauri::command]
fn restore_previous(
    expected_revision: String,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    match state.current_profile()? {
        Some(profile) => Ok(AppSnapshot::Connected(Box::new(
            profile.restore(&expected_revision)?,
        ))),
        None => Ok(AppSnapshot::Offline(
            state.offline.restore_previous(&expected_revision)?,
        )),
    }
}

#[tauri::command]
fn select_target_rule(
    target_rule: TargetRuleRef,
    expected_revision: String,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, CommandError> {
    let _lock = state.lock_connection()?;
    let profile = state
        .current_profile()?
        .ok_or_else(|| CommandError::new("needs_v2rayn", "请先连接 v2rayN 文件夹。"))?;
    Ok(AppSnapshot::Connected(Box::new(
        profile.select_target(&target_rule, &expected_revision)?,
    )))
}

#[tauri::command]
fn list_profile_import_rules(
    expected_revision: String,
    state: State<'_, AppState>,
) -> Result<Vec<OtherRuleImport>, CommandError> {
    let _lock = state.lock_connection()?;
    let profile = state
        .current_profile()?
        .ok_or_else(|| CommandError::new("needs_v2rayn", "请先连接 v2rayN 文件夹。"))?;
    Ok(profile.list_other_imports(&expected_revision)?)
}

#[tauri::command]
fn initialize_binding(state: State<'_, AppState>) -> Result<BindingPaths, CommandError> {
    Ok(state.offline.initialize_binding()?)
}

#[tauri::command]
fn reveal_binding(state: State<'_, AppState>) -> Result<(), CommandError> {
    let paths = state.offline.initialize_binding()?;
    let windows = std::env::var_os("SystemRoot")
        .ok_or_else(|| CommandError::new("open_folder", "无法定位 Windows 目录。"))?;
    std::process::Command::new(Path::new(&windows).join("explorer.exe"))
        .arg(paths.data_dir)
        .spawn()
        .map_err(|_| CommandError::new("open_folder", "无法在文件资源管理器中打开规则目录。"))?;
    Ok(())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            app.manage(AppState::new(app.path().app_local_data_dir()?));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_list,
            choose_v2rayn_folder,
            disconnect_v2rayn,
            preview_inputs,
            select_v2rayn_import,
            select_target_rule,
            list_profile_import_rules,
            apply_list,
            restore_previous,
            initialize_binding,
            reveal_binding,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run GFW List Manager");
}

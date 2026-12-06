use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use serde::Serialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, Monitor, PhysicalPosition, PhysicalSize, WebviewWindow, Window,
    WindowEvent, Wry,
};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

use crate::connection::{self, TrayPreferences};
use crate::{AppState, CommandError};

const QUICK: &str = "quick-add";
const WIDTH: f64 = 620.0;
const MIN_HEIGHT: f64 = 88.0;
const MAX_HEIGHT: f64 = 360.0;
const SHORTCUT_CONFLICT: &str = "全局快捷键已被占用，请更换或点击托盘右键使用。";

struct TrayState {
    item: MenuItem<Wry>,
    close_to_tray: AtomicBool,
    active_shortcut_id: AtomicU32,
    settings: Mutex<Registration>,
}

struct Registration {
    preferences: TrayPreferences,
    active: Option<Shortcut>,
    shortcut_error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SettingsStatus {
    #[serde(flatten)]
    preferences: TrayPreferences,
    shortcut_error: Option<String>,
}

impl Registration {
    fn status(&self) -> SettingsStatus {
        SettingsStatus {
            preferences: self.preferences.clone(),
            shortcut_error: self.shortcut_error.clone(),
        }
    }
}

impl TrayState {
    fn apply_to_tray(&self, registration: &Registration) {
        self.close_to_tray
            .store(registration.preferences.close_to_tray, Ordering::Release);
        self.active_shortcut_id.store(
            registration.active.as_ref().map_or(0, Shortcut::id),
            Ordering::Release,
        );
        let text = if registration.active.is_some() {
            format!("快速添加代理（{}）", registration.preferences.shortcut)
        } else {
            "快速添加代理".into()
        };
        let _ = self.item.set_text(text);
    }
}

fn policy_error(error: impl std::fmt::Display) -> CommandError {
    CommandError::new("tray", format!("快捷设置暂不可用。{error}"))
}

fn parse_shortcut(value: &str) -> Result<Shortcut, CommandError> {
    if value.len() > 40
        || !value
            .rsplit_once('+')
            .map_or("", |(modifiers, _)| modifiers)
            .split('+')
            .any(|modifier| {
                matches!(
                    modifier.trim().to_ascii_lowercase().as_str(),
                    "alt" | "option" | "control" | "ctrl" | "super" | "win"
                )
            })
    {
        return Err(CommandError::new(
            "shortcut_invalid",
            "快捷键需包含 Ctrl、Alt 或 Win 和一个普通按键。",
        ));
    }
    let shortcut: Shortcut = value
        .parse()
        .map_err(|_| CommandError::new("shortcut_invalid", "无法识别该组合，请重新录制快捷键。"))?;
    if shortcut == Shortcut::new(Some(Modifiers::ALT), Code::KeyW) {
        return Err(CommandError::new(
            "shortcut_invalid",
            "Alt+W 已用于浮窗切换去 www.，请选择其他组合。",
        ));
    }
    Ok(shortcut)
}

pub(crate) fn shortcut_plugin() -> tauri::plugin::TauriPlugin<Wry> {
    tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, key, event| {
            if event.state == ShortcutState::Pressed
                && app.try_state::<TrayState>().is_some_and(|state| {
                    state.active_shortcut_id.load(Ordering::Acquire) == key.id()
                })
            {
                let _ = open(app, true);
            }
        })
        .build()
}

pub(crate) fn setup(app: &AppHandle, data_dir: &std::path::Path) -> tauri::Result<()> {
    let preferences = connection::load_tray_preferences(data_dir).unwrap_or_default();
    let item = MenuItem::with_id(app, "quick-add", "快速添加代理", true, None::<&str>)?;
    let show = MenuItem::with_id(app, "show-main", "打开主窗口", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let exit = MenuItem::with_id(app, "exit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&item, &show, &separator, &exit])?;
    let mut tray = TrayIconBuilder::with_id("gfw-tray")
        .tooltip("GFW 名单管理器")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "quick-add" => {
                let _ = open(app, false);
            }
            "show-main" => {
                let _ = show_main(app);
            }
            "exit" => app.exit(0),
            _ => (),
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                let _ = show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    app.manage(TrayState {
        item,
        close_to_tray: AtomicBool::new(preferences.close_to_tray),
        active_shortcut_id: AtomicU32::new(0),
        settings: Mutex::new(Registration {
            preferences,
            active: None,
            shortcut_error: None,
        }),
    });
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<TrayState>();
        if let Ok(mut registration) = state.settings.lock() {
            if registration.preferences.shortcut_enabled && registration.active.is_none() {
                let result = parse_shortcut(&registration.preferences.shortcut).and_then(|key| {
                    app.global_shortcut()
                        .register(key)
                        .map_err(|_| CommandError::new("shortcut_conflict", SHORTCUT_CONFLICT))?;
                    Ok(key)
                });
                match result {
                    Ok(key) => registration.active = Some(key),
                    Err(error) => registration.shortcut_error = Some(error.message),
                }
                state.apply_to_tray(&registration);
            }
        }
    });
    Ok(())
}

pub(crate) fn watch_window(window: &Window, event: &WindowEvent) {
    let app = window.app_handle();
    if window.label() == "main" {
        if let WindowEvent::CloseRequested { api, .. } = event {
            if app
                .try_state::<TrayState>()
                .is_some_and(|state| state.close_to_tray.load(Ordering::Acquire))
            {
                api.prevent_close();
                let _ = window.hide();
            } else {
                app.exit(0);
            }
        }
    } else if window.label() == QUICK && !busy(app) {
        match event {
            WindowEvent::Focused(false) => {
                let _ = window.hide();
            }
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.hide();
            }
            _ => (),
        }
    } else if window.label() == QUICK
        && let WindowEvent::CloseRequested { api, .. } = event
    {
        api.prevent_close();
    }
}

fn busy(app: &AppHandle) -> bool {
    app.try_state::<AppState>()
        .is_some_and(|state| state.quick_add_busy.load(Ordering::Acquire))
}

pub(crate) fn show_main(app: &AppHandle) -> tauri::Result<()> {
    let Some(window) = app.get_webview_window("main") else {
        return Ok(());
    };
    window.show()?;
    window.unminimize()?;
    window.set_focus()
}

fn placement(
    origin: PhysicalPosition<i32>,
    area: PhysicalSize<u32>,
    scale: f64,
    height: f64,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let width = ((WIDTH * scale).round() as u32).min(area.width).max(1);
    let height = ((height.clamp(MIN_HEIGHT, MAX_HEIGHT) * scale).round() as u32)
        .min(area.height)
        .max(1);
    let x = area.width.saturating_sub(width) / 2;
    let y =
        ((f64::from(area.height) * 0.20).round() as u32).min(area.height.saturating_sub(height));
    (
        PhysicalPosition::new(
            origin.x.saturating_add(x as i32),
            origin.y.saturating_add(y as i32),
        ),
        PhysicalSize::new(width, height),
    )
}

fn place(window: &WebviewWindow, monitor: &Monitor, height: f64) -> tauri::Result<()> {
    let area = monitor.work_area();
    let (position, size) = placement(area.position, area.size, monitor.scale_factor(), height);
    window.set_position(position)?;
    window.set_size(size)
}

fn open(app: &AppHandle, toggle: bool) -> tauri::Result<()> {
    let Some(window) = app.get_webview_window(QUICK) else {
        return Ok(());
    };
    if window.is_visible()? && busy(app) {
        return window.set_focus();
    }
    if toggle && window.is_visible()? && window.is_focused()? {
        return window.hide();
    }
    let monitor = window
        .cursor_position()
        .ok()
        .and_then(|point| window.monitor_from_point(point.x, point.y).ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten());
    if let Some(monitor) = monitor {
        place(&window, &monitor, 96.0)?;
    }
    window.show()?;
    window.set_focus()?;
    app.emit_to(QUICK, "quick-add:open", ())
}

#[tauri::command]
pub(crate) fn open_quick_add(app: AppHandle) -> Result<(), CommandError> {
    open(&app, false).map_err(policy_error)
}

#[tauri::command]
pub(crate) fn show_main_window(app: AppHandle) -> Result<(), CommandError> {
    show_main(&app).map_err(policy_error)
}

#[tauri::command]
pub(crate) fn hide_quick_add(app: AppHandle) -> Result<(), CommandError> {
    if !busy(&app)
        && let Some(window) = app.get_webview_window(QUICK)
    {
        window.hide().map_err(policy_error)?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn resize_quick_add(app: AppHandle, height: f64) -> Result<(), CommandError> {
    if !height.is_finite() {
        return Err(CommandError::new("tray", "浮窗高度无效。"));
    }
    if let Some(window) = app.get_webview_window(QUICK)
        && let Some(monitor) = window.current_monitor().map_err(policy_error)?
    {
        let area = monitor.work_area();
        let (_, size) = placement(area.position, area.size, monitor.scale_factor(), height);
        window.set_size(size).map_err(policy_error)?;
        let position = window.outer_position().map_err(policy_error)?;
        let bottom = area
            .position
            .y
            .saturating_add(area.size.height.saturating_sub(size.height) as i32);
        if position.y > bottom {
            window
                .set_position(PhysicalPosition::new(position.x, bottom))
                .map_err(policy_error)?;
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn get_tray_shortcut_settings(
    app: AppHandle,
) -> Result<SettingsStatus, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app
            .try_state::<TrayState>()
            .ok_or_else(|| policy_error("系统托盘尚未就绪。"))?;
        Ok(state.settings.lock().map_err(policy_error)?.status())
    })
    .await
    .map_err(policy_error)?
}

#[tauri::command]
pub(crate) async fn update_tray_shortcut_settings(
    app: AppHandle,
    mut settings: TrayPreferences,
) -> Result<SettingsStatus, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        settings.shortcut = settings.shortcut.trim().to_owned();
        let desired = parse_shortcut(&settings.shortcut)?;
        let state = app
            .try_state::<TrayState>()
            .ok_or_else(|| policy_error("系统托盘尚未就绪。"))?;
        let data = app.state::<AppState>();
        let mut current = state.settings.lock().map_err(policy_error)?;
        let shortcut = app.global_shortcut();
        let old = current.active;
        let mut next = settings.shortcut_enabled.then_some(desired);
        let mut shortcut_error = None;
        if let Some(key) = next.filter(|key| Some(*key) != old)
            && shortcut.register(key).is_err()
        {
            if !current.preferences.shortcut_enabled
                || settings.shortcut != current.preferences.shortcut
                || old.is_some()
            {
                return Err(CommandError::new("shortcut_conflict", SHORTCUT_CONFLICT));
            }
            next = None;
            shortcut_error = Some(SHORTCUT_CONFLICT.into());
        }
        if let Some(key) = old.filter(|key| Some(*key) != next)
            && let Err(error) = shortcut.unregister(key)
        {
            if let Some(key) = next {
                let _ = shortcut.unregister(key);
            }
            return Err(policy_error(error));
        }
        if let Err(error) = connection::save_tray_preferences(&data.data_dir, &settings) {
            if let Some(key) = next.filter(|key| Some(*key) != old) {
                let _ = shortcut.unregister(key);
            }
            if let Some(key) = old.filter(|key| Some(*key) != next)
                && shortcut.register(key).is_err()
            {
                current.active = None;
                current.shortcut_error = Some(SHORTCUT_CONFLICT.into());
                state.apply_to_tray(&current);
            }
            return Err(policy_error(error));
        }
        *current = Registration {
            preferences: settings,
            active: next,
            shortcut_error,
        };
        state.apply_to_tray(&current);
        Ok(current.status())
    })
    .await
    .map_err(policy_error)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_uses_the_physical_work_area_and_clamps_height() {
        let (origin, size) = placement(
            PhysicalPosition::new(-1920, 42),
            PhysicalSize::new(1920, 1012),
            1.5,
            500.0,
        );
        assert_eq!(size, PhysicalSize::new(930, 540));
        assert_eq!(origin, PhysicalPosition::new(-1425, 244));
        let (origin, size) = placement(
            PhysicalPosition::new(0, 30),
            PhysicalSize::new(400, 250),
            2.0,
            360.0,
        );
        assert_eq!(size, PhysicalSize::new(400, 250));
        assert_eq!(origin, PhysicalPosition::new(0, 30));
    }

    #[test]
    fn rejects_unmodified_keys() {
        assert!(parse_shortcut("G").is_err());
        assert!(parse_shortcut("Alt+W").is_err());
        assert!(parse_shortcut("Alt+Shift+G").is_ok());
    }
}

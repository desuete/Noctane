use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use rusqlite::OptionalExtension;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
#[cfg(not(target_os = "linux"))]
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::{Code, GlobalShortcut, Modifiers, Shortcut, ShortcutState};

use crate::{
    catalog::config::write_flag,
    db::Db,
    error::{AppError, AppResult},
};

const FOLDERS_KEY: &str = "library.folders";
const DIAGNOSTICS_KEY: &str = "desktop.diagnostics";
pub(crate) const AUDIO_KEY: &str = "player.audio_processing";
const WINDOW_KEY: &str = "desktop.window";
const TRAY_ID: &str = "noctane-tray";

fn invalid(message: impl Into<String>) -> AppError {
    AppError::Provider(message.into())
}

pub(crate) fn read<T: DeserializeOwned>(db: &Db, key: &str) -> AppResult<Option<T>> {
    let value: Option<String> = db.with(|conn| {
        Ok(conn
            .query_row(
                "SELECT value FROM provider_settings WHERE key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()?)
    })?;
    value
        .map(|value| {
            serde_json::from_str(&value)
                .map_err(|error| invalid(format!("Could not read {key}: {error}")))
        })
        .transpose()
}

pub(crate) fn write<T: Serialize>(db: &Db, key: &str, value: &T) -> AppResult<()> {
    let json = serde_json::to_string(value)
        .map_err(|error| invalid(format!("Could not save {key}: {error}")))?;
    write_flag(db, key, Some(&json))
}

#[tauri::command]
pub fn settings_library_folders(db: State<'_, Db>) -> AppResult<Option<Vec<String>>> {
    read(&db, FOLDERS_KEY)
}

fn load_taste(db: &Db, owner: &str) -> AppResult<Option<serde_json::Value>> {
    let json: Option<String> = db.with(|conn| {
        Ok(conn
            .query_row(
                "SELECT profile FROM music_taste WHERE owner = ?1",
                [owner],
                |r| r.get(0),
            )
            .optional()?)
    })?;
    json.map(|value| {
        serde_json::from_str(&value).map_err(|_| invalid("Invalid music taste profile"))
    })
    .transpose()
}

fn save_taste(db: &Db, owner: &str, profile: &serde_json::Value) -> AppResult<()> {
    let json = profile.to_string();
    if owner.is_empty() || owner.len() > 128 || json.len() > 1_048_576 || !profile.is_object() {
        return Err(invalid("Invalid music taste profile"));
    }
    db.with(|conn| {
        conn.execute(
            "INSERT INTO music_taste (owner, profile) VALUES (?1, ?2)
             ON CONFLICT(owner) DO UPDATE SET profile = excluded.profile",
            (owner, json),
        )?;
        Ok(())
    })
}

#[tauri::command]
pub fn settings_music_taste(
    db: State<'_, Db>,
    owner: String,
) -> AppResult<Option<serde_json::Value>> {
    load_taste(&db, &owner)
}

#[tauri::command]
pub fn settings_set_music_taste(
    db: State<'_, Db>,
    owner: String,
    profile: serde_json::Value,
) -> AppResult<()> {
    save_taste(&db, &owner, &profile)
}

fn validate_folders(paths: Vec<String>, previous: &[String]) -> AppResult<Vec<String>> {
    if paths.len() > 256 {
        return Err(invalid("Select at most 256 music folders."));
    }
    let mut folders = Vec::new();
    for path in paths {
        let candidate = Path::new(&path);
        if path.len() > 4096 || path.contains('\0') || !candidate.is_absolute() {
            return Err(invalid(
                "Each music folder must be an absolute directory path.",
            ));
        }
        // A removable drive or network share can be offline while editing other roots.
        let resolved = if previous.contains(&path) {
            path
        } else {
            let canonical: PathBuf = candidate
                .canonicalize()
                .map_err(|error| invalid(format!("Cannot open {path}: {error}")))?;
            if !canonical.is_dir() {
                return Err(invalid(format!("{path} is not a directory.")));
            }
            canonical
                .into_os_string()
                .into_string()
                .map_err(|_| invalid("This music folder has an unsupported path encoding."))?
        };
        if !folders.contains(&resolved) {
            folders.push(resolved);
        }
    }
    Ok(folders)
}

#[tauri::command]
pub async fn settings_set_library_folders(
    db: State<'_, Db>,
    writes: State<'_, Writes>,
    paths: Vec<String>,
    migrate: Option<bool>,
) -> AppResult<Vec<String>> {
    let _guard = writes.0.lock().await;
    let db = db.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let previous = read::<Vec<String>>(&db, FOLDERS_KEY)?;
        if migrate == Some(true) {
            if let Some(previous) = previous {
                return Ok(previous);
            }
        }
        let folders = if migrate == Some(true) {
            // The previous device may have had removable or temporarily offline folders.
            validate_folders(paths.clone(), &paths)?
        } else {
            validate_folders(paths, previous.as_deref().unwrap_or_default())?
        };
        write(&db, FOLDERS_KEY, &folders)?;
        Ok(folders)
    })
    .await
    .map_err(|error| invalid(format!("Could not save music folders: {error}")))?
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LogLevel {
    Errors,
    Standard,
    Verbose,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Diagnostics {
    pub performance_log: bool,
    pub artwork_log: bool,
    pub developer_mode: bool,
    pub log_level: LogLevel,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self {
            performance_log: true,
            artwork_log: true,
            developer_mode: false,
            log_level: LogLevel::Standard,
        }
    }
}

static LOG_FLAGS: AtomicU8 = AtomicU8::new(0b0000_0111);

fn apply_diagnostics(settings: Diagnostics) {
    let level = match settings.log_level {
        LogLevel::Errors => 0,
        LogLevel::Standard => 1,
        LogLevel::Verbose => 2,
    };
    let flags = u8::from(settings.performance_log)
        | (u8::from(settings.artwork_log) << 1)
        | (level << 2)
        | (u8::from(settings.developer_mode) << 4);
    LOG_FLAGS.store(flags, Ordering::Relaxed);
}

pub(crate) fn log_event(artwork: bool, event: &str) -> bool {
    let flags = LOG_FLAGS.load(Ordering::Relaxed);
    let enabled = flags & (if artwork { 2 } else { 1 }) != 0;
    enabled
        && (flags & 12 != 0
            || ["error", "failed", "failure"]
                .iter()
                .any(|key| event.contains(key)))
}

pub(crate) fn log_developer_details() -> bool {
    let flags = LOG_FLAGS.load(Ordering::Relaxed);
    flags & 2 != 0 && flags & 24 != 0
}

#[tauri::command]
pub fn settings_diagnostics(db: State<'_, Db>) -> AppResult<Diagnostics> {
    Ok(read(&db, DIAGNOSTICS_KEY)?.unwrap_or_default())
}

#[tauri::command]
pub fn settings_set_diagnostics(
    db: State<'_, Db>,
    settings: Diagnostics,
) -> AppResult<Diagnostics> {
    if settings.performance_log && crate::perf_logging::get().is_none() {
        return Err(invalid("The performance log file is unavailable."));
    }
    if settings.artwork_log && crate::artwork_log::get().is_none() {
        return Err(invalid("The artwork log file is unavailable."));
    }
    write(&db, DIAGNOSTICS_KEY, &settings)?;
    apply_diagnostics(settings);
    Ok(settings)
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum CloseAction {
    #[default]
    Quit,
    Minimize,
    Tray,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WindowSettings {
    start_minimized: bool,
    show_tray: bool,
    close_action: CloseAction,
    media_keys: bool,
    global_shortcuts: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WindowPatch {
    start_minimized: Option<bool>,
    show_tray: Option<bool>,
    close_action: Option<CloseAction>,
    media_keys: Option<bool>,
    global_shortcuts: Option<bool>,
}

impl WindowPatch {
    fn apply(self, previous: WindowSettings) -> WindowSettings {
        WindowSettings {
            start_minimized: self.start_minimized.unwrap_or(previous.start_minimized),
            show_tray: self.show_tray.unwrap_or(previous.show_tray),
            close_action: self.close_action.unwrap_or(previous.close_action),
            media_keys: self.media_keys.unwrap_or(previous.media_keys),
            global_shortcuts: self.global_shortcuts.unwrap_or(previous.global_shortcuts),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSettings {
    window: WindowSettings,
    autostart: Option<bool>,
    shortcuts_available: bool,
    errors: Vec<String>,
}

fn desktop_error(error: impl std::fmt::Display) -> AppError {
    invalid(format!("Desktop integration: {error}"))
}

fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if let Err(error) = window
            .show()
            .and_then(|_| window.unminimize())
            .and_then(|_| window.set_focus())
        {
            eprintln!("Could not restore Noctane: {error}");
        }
    }
}

fn apply_tray(app: &AppHandle, enabled: bool) -> AppResult<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::TrayIconBuilder;
    if !enabled {
        app.remove_tray_by_id(TRAY_ID);
        return Ok(());
    }
    if app.tray_by_id(TRAY_ID).is_some() {
        return Ok(());
    }
    let open = MenuItem::with_id(app, "tray-open", "Open Noctane", true, None::<&str>)
        .map_err(desktop_error)?;
    let quit = MenuItem::with_id(app, "tray-quit", "Quit Noctane", true, None::<&str>)
        .map_err(desktop_error)?;
    let menu = Menu::with_items(app, &[&open, &quit]).map_err(desktop_error)?;
    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Noctane")
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray-open" => show_main(app),
            "tray-quit" => app.exit(0),
            _ => {}
        });
    let tray = match app.default_window_icon() {
        Some(icon) => tray.icon(icon.clone()),
        None => tray,
    };
    tray.build(app).map_err(desktop_error)?;
    Ok(())
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
enum MediaAction {
    Toggle,
    Next,
    Previous,
}

fn shortcut_group(media: bool) -> [(Shortcut, MediaAction); 3] {
    if media {
        [
            (
                Shortcut::new(None, Code::MediaPlayPause),
                MediaAction::Toggle,
            ),
            (Shortcut::new(None, Code::MediaTrackNext), MediaAction::Next),
            (
                Shortcut::new(None, Code::MediaTrackPrevious),
                MediaAction::Previous,
            ),
        ]
    } else {
        let modifiers = Some(Modifiers::CONTROL | Modifiers::SHIFT);
        [
            (Shortcut::new(modifiers, Code::Space), MediaAction::Toggle),
            (
                Shortcut::new(modifiers, Code::ArrowRight),
                MediaAction::Next,
            ),
            (
                Shortcut::new(modifiers, Code::ArrowLeft),
                MediaAction::Previous,
            ),
        ]
    }
}

fn apply_shortcuts(app: &AppHandle, media: bool, enabled: bool) -> AppResult<()> {
    let Some(manager) = app.try_state::<GlobalShortcut<tauri::Wry>>() else {
        return if enabled {
            Err(invalid(
                "Global shortcut service is unavailable in this desktop session.",
            ))
        } else {
            Ok(())
        };
    };
    let mut changed = Vec::new();
    for (shortcut, action) in shortcut_group(media) {
        if enabled == manager.is_registered(shortcut) {
            continue;
        }
        let result = if enabled {
            manager.on_shortcut(shortcut, move |app, _, event| {
                if event.state() == ShortcutState::Pressed {
                    if let Err(error) = app.emit("settings://media-action", action) {
                        eprintln!("Could not deliver a desktop shortcut: {error}");
                    }
                }
            })
        } else {
            manager.unregister(shortcut)
        };
        if let Err(error) = result {
            for (shortcut, action) in changed {
                if enabled {
                    let _ = manager.unregister(shortcut);
                } else {
                    let _ = manager.on_shortcut(shortcut, move |app, _, event| {
                        if event.state() == ShortcutState::Pressed {
                            let _ = app.emit("settings://media-action", action);
                        }
                    });
                }
            }
            return Err(desktop_error(error));
        }
        changed.push((shortcut, action));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn autostart_path(app: &AppHandle) -> AppResult<PathBuf> {
    Ok(app
        .path()
        .config_dir()
        .map_err(desktop_error)?
        .join("autostart/com.noctane.musicplayer.desktop"))
}

#[cfg(target_os = "linux")]
fn read_autostart(app: &AppHandle) -> AppResult<bool> {
    match std::fs::read_to_string(autostart_path(app)?) {
        Ok(desktop) => Ok(!desktop.lines().any(|line| {
            matches!(
                line.trim(),
                "Hidden=true" | "X-GNOME-Autostart-enabled=false"
            )
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(desktop_error(error)),
    }
}

#[cfg(not(target_os = "linux"))]
fn read_autostart(app: &AppHandle) -> AppResult<bool> {
    app.autolaunch().is_enabled().map_err(desktop_error)
}

#[cfg(target_os = "linux")]
fn write_autostart(app: &AppHandle, enabled: bool) -> AppResult<()> {
    let path = autostart_path(app)?;
    if !enabled {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(desktop_error(error)),
        };
    }
    let executable = app
        .env()
        .appimage
        .map(PathBuf::from)
        .unwrap_or(std::env::current_exe()?);
    let executable = executable
        .to_str()
        .filter(|value| !value.chars().any(char::is_control))
        .ok_or_else(|| {
            invalid("The Noctane executable path cannot be represented in a desktop entry.")
        })?;
    let mut escaped = String::new();
    for ch in executable.chars() {
        let prefix = match ch {
            '\\' => r"\\\",
            '"' | '\x60' | '$' => r"\\",
            '%' => "%",
            _ => "",
        };
        escaped.push_str(prefix);
        escaped.push(ch);
    }
    let content = format!(
        "[Desktop Entry]\nType=Application\nName=Noctane\nExec=\"{escaped}\"\nTerminal=false\n"
    );
    let directory = path.parent().expect("autostart path has a parent");
    std::fs::create_dir_all(directory)?;
    let temp = directory.join(format!(".noctane-{}", uuid::Uuid::new_v4()));
    std::fs::write(&temp, content)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        if let Err(cleanup) = std::fs::remove_file(&temp) {
            eprintln!("Could not clean up temporary startup registration: {cleanup}");
        }
        return Err(desktop_error(error));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn write_autostart(app: &AppHandle, enabled: bool) -> AppResult<()> {
    let manager = app.autolaunch();
    if enabled {
        manager.enable()
    } else {
        manager.disable()
    }
    .map_err(desktop_error)
}

#[tauri::command]
pub fn settings_desktop(app: AppHandle, db: State<'_, Db>) -> AppResult<DesktopSettings> {
    let window: WindowSettings = read(&db, WINDOW_KEY)?.unwrap_or_default();
    let mut errors = Vec::new();
    let autostart = match read_autostart(&app) {
        Ok(enabled) => Some(enabled),
        Err(error) => {
            errors.push(format!("Could not read launch-at-login status: {error}"));
            None
        }
    };
    if window.show_tray && app.tray_by_id(TRAY_ID).is_none() {
        errors.push("The saved tray icon could not be started in this desktop session.".into());
    }
    let shortcuts = app.try_state::<GlobalShortcut<tauri::Wry>>();
    for (media, enabled) in [(true, window.media_keys), (false, window.global_shortcuts)] {
        if enabled
            && shortcut_group(media).iter().any(|(shortcut, _)| {
                shortcuts
                    .as_ref()
                    .is_none_or(|manager| !manager.is_registered(*shortcut))
            })
        {
            errors.push(
                if media {
                    "Media keys could not be registered."
                } else {
                    "Global shortcuts could not be registered."
                }
                .into(),
            );
        }
    }
    Ok(DesktopSettings {
        window,
        autostart,
        shortcuts_available: shortcuts.is_some(),
        errors,
    })
}

#[tauri::command]
pub async fn settings_set_autostart(app: AppHandle, enabled: bool) -> AppResult<bool> {
    let current = read_autostart(&app)?;
    if current != enabled {
        write_autostart(&app, enabled)?;
    }
    read_autostart(&app)
}

// Serialize native registration and persistence across IPC calls.
#[derive(Default)]
pub struct Writes(pub tokio::sync::Mutex<()>);

#[tauri::command]
pub async fn settings_set_window(
    app: AppHandle,
    db: State<'_, Db>,
    writes: State<'_, Writes>,
    patch: WindowPatch,
) -> AppResult<DesktopSettings> {
    let _guard = writes.0.lock().await;
    let previous: WindowSettings = read(&db, WINDOW_KEY)?.unwrap_or_default();
    let settings = patch.apply(previous);
    if settings.close_action == CloseAction::Tray && !settings.show_tray {
        return Err(invalid(
            "Enable the tray icon before choosing close to tray.",
        ));
    }
    let tray_changed = previous.show_tray != settings.show_tray;
    let media_changed = previous.media_keys != settings.media_keys;
    let global_changed = previous.global_shortcuts != settings.global_shortcuts;
    let result = (|| {
        if tray_changed {
            apply_tray(&app, settings.show_tray)?;
        }
        if media_changed {
            apply_shortcuts(&app, true, settings.media_keys)?;
        }
        if global_changed {
            apply_shortcuts(&app, false, settings.global_shortcuts)?;
        }
        write(&db, WINDOW_KEY, &settings)
    })();
    if let Err(error) = result {
        for rollback in [
            tray_changed.then(|| apply_tray(&app, previous.show_tray)),
            media_changed.then(|| apply_shortcuts(&app, true, previous.media_keys)),
            global_changed.then(|| apply_shortcuts(&app, false, previous.global_shortcuts)),
        ]
        .into_iter()
        .flatten()
        {
            if let Err(rollback) = rollback {
                eprintln!("Desktop setting rollback failed: {rollback}");
            }
        }
        return Err(error);
    }
    settings_desktop(app, db)
}

pub(crate) fn restore(app: &AppHandle, db: &Db) -> AppResult<()> {
    apply_diagnostics(read(db, DIAGNOSTICS_KEY)?.unwrap_or_default());
    let window: WindowSettings = read(db, WINDOW_KEY)?.unwrap_or_default();
    for result in [
        apply_tray(app, window.show_tray),
        apply_shortcuts(app, true, window.media_keys),
        apply_shortcuts(app, false, window.global_shortcuts),
    ] {
        if let Err(error) = result {
            eprintln!("Could not restore a saved desktop setting: {error}");
        }
    }
    if window.start_minimized {
        if let Some(window) = app.get_webview_window("main") {
            window.minimize().map_err(desktop_error)?;
        }
    }
    Ok(())
}

pub(crate) fn close_window(window: &tauri::Window, event: &tauri::WindowEvent) {
    let tauri::WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    let Some(db) = window.try_state::<Db>() else {
        return;
    };
    let settings = match read::<WindowSettings>(&db, WINDOW_KEY) {
        Ok(Some(settings)) => settings,
        Ok(None) => return,
        Err(error) => {
            eprintln!("Could not read close behavior: {error}");
            return;
        }
    };
    let result = match settings.close_action {
        CloseAction::Quit => return,
        CloseAction::Tray if window.app_handle().tray_by_id(TRAY_ID).is_some() => window.hide(),
        CloseAction::Tray | CloseAction::Minimize => window.minimize(),
    };
    match result {
        Ok(()) => api.prevent_close(),
        Err(error) => eprintln!("Could not apply close behavior: {error}"),
    }
}

#[cfg(target_os = "linux")]
async fn is_fullscreen(window: tauri::WebviewWindow) -> AppResult<bool> {
    use gtk::prelude::WidgetExt;
    // The window manager can enter fullscreen without a Tauri set_fullscreen call.
    let (result, receive) = tokio::sync::oneshot::channel();
    let desktop = window.clone();
    window
        .run_on_main_thread(move || {
            let state = desktop.gtk_window().map(|gtk| {
                gtk.window().is_some_and(|surface| {
                    surface.state().contains(gtk::gdk::WindowState::FULLSCREEN)
                })
            });
            let _ = result.send(state);
        })
        .map_err(desktop_error)?;
    receive.await.map_err(desktop_error)?.map_err(desktop_error)
}

#[cfg(not(target_os = "linux"))]
async fn is_fullscreen(window: tauri::WebviewWindow) -> AppResult<bool> {
    window.is_fullscreen().map_err(desktop_error)
}

#[tauri::command]
pub async fn settings_track_notification(
    app: AppHandle,
    title: String,
    artist: String,
    suppress_fullscreen: bool,
) -> AppResult<()> {
    let title: String = title.chars().take(200).collect();
    let artist: String = artist.chars().take(200).collect();
    if title.trim().is_empty() {
        return Err(invalid("Track notification requires a title."));
    }
    if suppress_fullscreen {
        if let Some(window) = app.get_webview_window("main") {
            if is_fullscreen(window).await? {
                return Ok(());
            }
        }
    }
    tauri::async_runtime::spawn_blocking(move || {
        notify_rust::Notification::new()
            .appname("Noctane")
            .summary(&title)
            .body(&artist)
            .show()
            .map(|_| ())
            .map_err(desktop_error)
    })
    .await
    .map_err(desktop_error)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_validate_and_keep_disconnected_roots() {
        let here = std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let missing = Path::new(&here)
            .join("unmounted-noctane-drive")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            validate_folders(
                vec![here.clone(), here.clone(), missing.clone()],
                &[missing.clone()]
            )
            .unwrap(),
            vec![here.clone(), missing.clone()]
        );
        assert!(validate_folders(vec!["relative".into()], &[]).is_err());
        assert!(validate_folders(vec![missing], &[]).is_err());
        assert!(validate_folders(
            vec![Path::new(&here)
                .join("Cargo.toml")
                .to_string_lossy()
                .into_owned()],
            &[]
        )
        .is_err());
    }

    #[test]
    fn music_taste_survives_reopen_and_is_scoped_to_the_owner() {
        let path = std::env::temp_dir().join(format!("noctane-taste-{}.db", uuid::Uuid::new_v4()));
        let db = Db::new(crate::db::open(&path).unwrap());
        let data = serde_json::json!({"genres": ["Jazz"], "hidden": ["local:2"]});
        save_taste(&db, "a", &data).unwrap();
        assert!(save_taste(&db, "a", &serde_json::Value::Null).is_err());
        drop(db);
        let db = Db::new(crate::db::open(&path).unwrap());
        assert_eq!(load_taste(&db, "a").unwrap(), Some(data));
        assert_eq!(load_taste(&db, "b").unwrap(), None);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn typed_preferences_survive_reopening_the_library_database() {
        let path =
            std::env::temp_dir().join(format!("noctane-settings-{}.db", uuid::Uuid::new_v4()));
        {
            let db = Db::new(crate::db::open(&path).unwrap());
            assert!(read::<Diagnostics>(&db, DIAGNOSTICS_KEY).unwrap().is_none());
            write(
                &db,
                DIAGNOSTICS_KEY,
                &Diagnostics {
                    performance_log: false,
                    ..Default::default()
                },
            )
            .unwrap();
            write(
                &db,
                WINDOW_KEY,
                &WindowSettings {
                    start_minimized: true,
                    ..Default::default()
                },
            )
            .unwrap();
            write(&db, FOLDERS_KEY, &vec!["music"]).unwrap();
        }
        {
            let db = Db::new(crate::db::open(&path).unwrap());
            assert!(
                !read::<Diagnostics>(&db, DIAGNOSTICS_KEY)
                    .unwrap()
                    .unwrap()
                    .performance_log
            );
            assert!(
                read::<WindowSettings>(&db, WINDOW_KEY)
                    .unwrap()
                    .unwrap()
                    .start_minimized
            );
            assert_eq!(
                read::<Vec<String>>(&db, FOLDERS_KEY).unwrap().unwrap(),
                vec!["music"]
            );
            assert!(read::<bool>(&db, FOLDERS_KEY).is_err());
        }
        std::fs::remove_file(path).unwrap();
    }
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Equalizer {
    Flat,
    Bass,
    Treble,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AudioQuality {
    #[default]
    BestAvailable,
    DataSaver,
}

impl AudioQuality {
    pub(crate) fn selector(self) -> &'static str {
        match self {
            Self::BestAvailable => "bestaudio",
            Self::DataSaver => "worstaudio",
        }
    }

    pub(crate) fn cache_key(self) -> &'static str {
        match self {
            Self::BestAvailable => "best_available",
            Self::DataSaver => "data_saver",
        }
    }
}

pub(crate) const MAX_CROSSFADE_SECONDS: u8 = 12;

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AudioSettings {
    gapless: bool,
    normalize: bool,
    skip_silence: bool,
    output_device: String,
    buffer_ms: u16,
    exclusive: bool,
    equalizer: Equalizer,
    pub(crate) crossfade_seconds: u8,
    pub(crate) quality: AudioQuality,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AudioPatch {
    gapless: Option<bool>,
    normalize: Option<bool>,
    skip_silence: Option<bool>,
    output_device: Option<String>,
    buffer_ms: Option<u16>,
    exclusive: Option<bool>,
    equalizer: Option<Equalizer>,
    crossfade_seconds: Option<u8>,
    quality: Option<AudioQuality>,
}

impl AudioPatch {
    fn apply(self, previous: &AudioSettings) -> AudioSettings {
        AudioSettings {
            gapless: self.gapless.unwrap_or(previous.gapless),
            normalize: self.normalize.unwrap_or(previous.normalize),
            skip_silence: self.skip_silence.unwrap_or(previous.skip_silence),
            output_device: self
                .output_device
                .unwrap_or_else(|| previous.output_device.clone()),
            buffer_ms: self.buffer_ms.unwrap_or(previous.buffer_ms),
            exclusive: self.exclusive.unwrap_or(previous.exclusive),
            equalizer: self.equalizer.unwrap_or(previous.equalizer),
            crossfade_seconds: self.crossfade_seconds.unwrap_or(previous.crossfade_seconds),
            quality: self.quality.unwrap_or(previous.quality),
        }
    }
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            gapless: true,
            normalize: false,
            skip_silence: false,
            output_device: "auto".into(),
            buffer_ms: 200,
            exclusive: false,
            equalizer: Equalizer::Flat,
            crossfade_seconds: 0,
            quality: AudioQuality::BestAvailable,
        }
    }
}

impl AudioSettings {
    pub(crate) fn options(&self) -> [(&'static str, serde_json::Value); 6] {
        use serde_json::json;
        [
            (
                "gapless-audio",
                json!(if self.gapless { "weak" } else { "no" }),
            ),
            (
                "replaygain",
                json!(if self.normalize { "track" } else { "no" }),
            ),
            ("audio-device", json!(self.output_device)),
            ("audio-buffer", json!(f64::from(self.buffer_ms) / 1000.0)),
            (
                "audio-exclusive",
                json!(if self.exclusive { "yes" } else { "no" }),
            ),
            ("af", json!(self.filters())),
        ]
    }

    fn filters(&self) -> String {
        let mut filters = Vec::new();
        if self.skip_silence {
            filters.push("silenceremove=start_periods=1:start_duration=0.20:start_threshold=-55dB:stop_periods=-1:stop_duration=0.5:stop_threshold=-55dB");
        }
        match self.equalizer {
            Equalizer::Flat => {}
            Equalizer::Bass => filters.push("bass=g=5:f=110"),
            Equalizer::Treble => filters.push("treble=g=5:f=4500"),
        }
        if filters.is_empty() {
            String::new()
        } else {
            format!("lavfi=[{}]", filters.join(","))
        }
    }

    fn validate(&self) -> AppResult<()> {
        if self.crossfade_seconds > MAX_CROSSFADE_SECONDS {
            return Err(invalid("Crossfade must be between 0 and 12 seconds."));
        }
        if self.exclusive && self.crossfade_seconds > 0 {
            return Err(invalid(
                "Turn off exclusive output before enabling crossfade.",
            ));
        }
        if !cfg!(target_os = "linux") && self.crossfade_seconds > 0 {
            return Err(invalid("Crossfade requires native Linux playback."));
        }
        if !(20..=2000).contains(&self.buffer_ms) {
            return Err(invalid(
                "Audio buffer must be between 20 and 2,000 milliseconds.",
            ));
        }
        if self.output_device.is_empty()
            || self.output_device.len() > 1024
            || self.output_device.chars().any(char::is_control)
        {
            return Err(invalid("Select an available audio device."));
        }
        Ok(())
    }
}

#[cfg(test)]
mod playback_preferences_tests {
    use super::*;

    #[test]
    fn legacy_defaults_and_restarted_audio_preferences_match() {
        let dir =
            std::env::temp_dir().join(format!("noctane-audio-settings-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("settings.sqlite");
        {
            let db = Db::new(crate::db::open(&path).unwrap());
            db.with(|conn| {
                conn.execute(
                    "INSERT INTO provider_settings (key, value) VALUES (?1, ?2)",
                    [AUDIO_KEY, r#"{"normalize":true,"gapless":false}"#],
                )?;
                Ok(())
            })
            .unwrap();
            let legacy = audio_preferences(&db).unwrap();
            assert!(legacy.normalize);
            assert!(!legacy.gapless);
            assert_eq!(legacy.crossfade_seconds, 0);
            assert_eq!(legacy.quality, AudioQuality::BestAvailable);
            let seconds = if cfg!(target_os = "linux") { 8 } else { 0 };
            let patch: AudioPatch = serde_json::from_value(serde_json::json!({
                "crossfadeSeconds": seconds,
                "quality": "dataSaver"
            }))
            .unwrap();
            let changed = patch.apply(&legacy);
            changed.validate().unwrap();
            write(&db, AUDIO_KEY, &changed).unwrap();
        }
        let db = Db::new(crate::db::open(&path).unwrap());
        let restored = audio_preferences(&db).unwrap();
        assert_eq!(
            restored.crossfade_seconds,
            if cfg!(target_os = "linux") { 8 } else { 0 }
        );
        assert_eq!(restored.quality, AudioQuality::DataSaver);
        assert!(restored.normalize);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_crossfade_and_quality_are_rejected() {
        let patch: AudioPatch = serde_json::from_str(r#"{"crossfadeSeconds":13}"#).unwrap();
        assert!(patch.apply(&AudioSettings::default()).validate().is_err());
        let patch: AudioPatch =
            serde_json::from_str(r#"{"crossfadeSeconds":4,"exclusive":true}"#).unwrap();
        assert!(patch.apply(&AudioSettings::default()).validate().is_err());
        assert!(serde_json::from_str::<AudioPatch>(r#"{"quality":"lossless"}"#).is_err());
        assert!(serde_json::from_str::<AudioPatch>(r#"{"crossfadeSeconds":-1}"#).is_err());
    }
}

#[tauri::command]
pub fn settings_audio(db: State<'_, Db>) -> AppResult<AudioSettings> {
    audio_preferences(&db)
}

pub(crate) fn audio_preferences(db: &Db) -> AppResult<AudioSettings> {
    Ok(read(db, AUDIO_KEY)?.unwrap_or_default())
}
#[derive(Deserialize, Serialize)]
pub struct AudioDevice {
    pub name: String,
    pub description: String,
}

#[tauri::command]
pub async fn settings_audio_devices(
    player: State<'_, crate::player::Player>,
) -> AppResult<Vec<AudioDevice>> {
    player.audio_devices().await
}

#[tauri::command]
pub async fn settings_set_audio(
    app: AppHandle,
    db: State<'_, Db>,
    player: State<'_, crate::player::Player>,
    writes: State<'_, Writes>,
    patch: AudioPatch,
) -> AppResult<AudioSettings> {
    let _guard = writes.0.lock().await;
    let previous: AudioSettings = read(&db, AUDIO_KEY)?.unwrap_or_default();
    let settings = patch.apply(&previous);
    settings.validate()?;
    if settings.quality == AudioQuality::DataSaver
        && settings.quality != previous.quality
        && !player.supports_data_saver()
    {
        return Err(invalid(
            "Data saver requires yt-dlp for native YouTube Music playback.",
        ));
    }
    if settings.output_device != "auto"
        && settings.output_device != previous.output_device
        && !player
            .audio_devices()
            .await?
            .iter()
            .any(|device| device.name == settings.output_device)
    {
        return Err(invalid("The selected audio device is no longer available."));
    }
    player.apply_audio_settings(&previous, &settings).await?;
    if let Err(error) = write(&db, AUDIO_KEY, &settings) {
        player.apply_audio_settings(&settings, &previous).await?;
        return Err(error);
    }
    if settings != previous {
        player.audio_preferences_saved(&previous, &settings).await;
        if let Err(error) = app.emit("settings://audio", &settings) {
            eprintln!("Could not broadcast saved audio preferences: {error}");
        }
    }
    Ok(settings)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseCheck {
    installed: &'static str,
    latest: Option<String>,
    update_available: bool,
}

fn version_parts(value: &str) -> Option<(u32, u32, u32)> {
    let value = value.strip_prefix('v').unwrap_or(value);
    let mut parts = value.split('.');
    let version = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(version)
}

#[tauri::command]
pub async fn settings_check_updates() -> AppResult<ReleaseCheck> {
    let installed = env!("CARGO_PKG_VERSION");
    let mut result = ReleaseCheck {
        installed,
        latest: None,
        update_available: false,
    };
    let client = reqwest::Client::builder()
        .user_agent("Noctane")
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| invalid(format!("Could not start the release check: {error}")))?;
    let response = client
        .get("https://api.github.com/repos/xlow12345/noctane-player-project/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|error| AppError::Network(format!("Could not check Noctane releases: {error}")))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(result);
    }
    let response = response
        .error_for_status()
        .map_err(|error| invalid(format!("Could not check Noctane releases: {error}")))?;
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
    }
    let release: Release = response
        .json()
        .await
        .map_err(|error| invalid(format!("Invalid Noctane release response: {error}")))?;
    let version = version_parts(&release.tag_name)
        .ok_or_else(|| invalid("The latest release has an unrecognized version tag."))?;
    let current = version_parts(installed)
        .ok_or_else(|| invalid("The installed build has an unrecognized version."))?;
    result.update_available = version > current;
    result.latest = Some(release.tag_name);
    Ok(result)
}

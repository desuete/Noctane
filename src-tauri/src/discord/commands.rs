//! Tauri commands for Discord Rich Presence.

use tauri::State;

use crate::db::Db;
use crate::discord::{DiscordConnectionStatus, DiscordManager, DiscordSettings};
use crate::error::{AppError, AppResult};

const SETTINGS_KEY: &str = "discord.settings";

pub(crate) fn load_settings(db: &Db) -> AppResult<DiscordSettings> {
    Ok(crate::settings::read(db, SETTINGS_KEY)?.unwrap_or_default())
}

#[tauri::command]
pub fn discord_get_settings(db: State<'_, Db>) -> AppResult<DiscordSettings> {
    load_settings(&db)
}

#[tauri::command]
pub async fn discord_set_settings(
    manager: State<'_, DiscordManager>,
    db: State<'_, Db>,
    settings: DiscordSettings,
) -> AppResult<()> {
    settings.validate()?;
    let mut session = manager.0.lock().await;
    crate::settings::write(&db, SETTINGS_KEY, &settings)?;
    session.set_enabled(settings.active()).await;
    Ok(())
}

#[tauri::command]
pub async fn discord_update_presence(
    manager: State<'_, DiscordManager>,
    activity: Option<serde_json::Value>,
) -> AppResult<()> {
    manager
        .0
        .lock()
        .await
        .update(activity)
        .await
        .map_err(AppError::Provider)
}

#[tauri::command]
pub async fn discord_clear_presence(manager: State<'_, DiscordManager>) -> AppResult<()> {
    discord_update_presence(manager, None).await
}

#[tauri::command]
pub async fn discord_is_connected(manager: State<'_, DiscordManager>) -> AppResult<bool> {
    Ok(manager.0.lock().await.status == DiscordConnectionStatus::Connected)
}

#[tauri::command]
pub async fn discord_status(
    manager: State<'_, DiscordManager>,
) -> AppResult<DiscordConnectionStatus> {
    Ok(manager.0.lock().await.status.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_upgrade_without_losing_privacy() {
        let db = Db::new(crate::db::open(std::path::Path::new(":memory:")).unwrap());
        crate::settings::write(
            &db,
            SETTINGS_KEY,
            &serde_json::json!({
                "enabled":true, "hide_local_files":true, "showTimestamps":false
            }),
        )
        .unwrap();
        let mut settings = load_settings(&db).unwrap();
        assert!(settings.enabled && settings.hide_local_files && !settings.show_timestamps);
        assert!(settings.show_when_paused && settings.show_artist_badge);
        settings.status_line = "album".into();
        settings.show_artist_badge = false;
        settings.show_when_paused = false;
        settings.listen_button = true;
        settings.download_button = true;
        settings.validate().unwrap();
        crate::settings::write(&db, SETTINGS_KEY, &settings).unwrap();
        assert_eq!(load_settings(&db).unwrap(), settings);
        settings.status_line = "not-a-field".into();
        assert!(settings.validate().is_err());
    }
}

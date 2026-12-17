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
    {
        let mut current = manager.settings.write().await;
        crate::settings::write(&db, SETTINGS_KEY, &settings)?;
        *current = settings.clone();
    }
    if !settings.enabled || settings.display_mode == "disabled" {
        return manager.clear(settings.enabled).await.map_err(|error| {
            AppError::Provider(format!(
                "Discord settings saved. Could not clear presence: {error}"
            ))
        });
    }
    // A missing Discord desktop process is reported by the status command.
    manager.try_connect().await;
    Ok(())
}

#[tauri::command]
pub async fn discord_update_presence(
    manager: State<'_, DiscordManager>,
    activity: Option<serde_json::Value>,
) -> AppResult<()> {
    let Some(activity) = activity else {
        return discord_clear_presence(manager).await;
    };
    manager.send(activity).await.map_err(AppError::Provider)
}

#[tauri::command]
pub async fn discord_clear_presence(manager: State<'_, DiscordManager>) -> AppResult<()> {
    manager.clear(true).await.map_err(AppError::Provider)
}

#[tauri::command]
pub async fn discord_is_connected(manager: State<'_, DiscordManager>) -> AppResult<bool> {
    Ok(*manager.status.read().await == DiscordConnectionStatus::Connected)
}

#[tauri::command]
pub async fn discord_status(
    manager: State<'_, DiscordManager>,
) -> AppResult<DiscordConnectionStatus> {
    Ok(manager.status.read().await.clone())
}

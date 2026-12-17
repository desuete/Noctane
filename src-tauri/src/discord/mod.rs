//! Discord Rich Presence state and background auto-connect task.
//! The Discord types live here so that `discord::commands` and `discord::client`
//! can import them without depending on the YouTube Music adapter.

use tauri::Manager;

/// Noctane's shared Discord Application ID.
pub const DISCORD_CLIENT_ID: &str = "1569339018477309992";

/// Connection status reported to the frontend.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiscordConnectionStatus {
    Disconnected,
    DiscordNotRunning,
    ConnectionFailed,
    Connected,
}

/// Discord Rich Presence settings. Stored in provider_settings as JSON under
/// key "discord.settings". client_id is intentionally absent -- it is the
/// build-time constant above.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DiscordSettings {
    pub enabled: bool,
    #[serde(alias = "show_title")]
    pub show_title: bool,
    #[serde(alias = "show_artist")]
    pub show_artist: bool,
    #[serde(alias = "show_album")]
    pub show_album: bool,
    #[serde(alias = "show_artwork")]
    pub show_artwork: bool,
    #[serde(alias = "show_noctane_logo")]
    pub show_noctane_logo: bool,
    #[serde(alias = "show_timestamps")]
    pub show_timestamps: bool,
    #[serde(alias = "show_status")]
    pub show_status: bool,
    #[serde(alias = "custom_details")]
    pub custom_details: String,
    #[serde(alias = "custom_state")]
    pub custom_state: String,
    #[serde(alias = "display_mode")]
    pub display_mode: String,
    #[serde(alias = "hide_local_files")]
    pub hide_local_files: bool,
    #[serde(alias = "hide_youtube_music")]
    pub hide_youtube_music: bool,
    #[serde(alias = "use_album_artwork")]
    pub use_album_artwork: bool,
    #[serde(alias = "use_noctane_branding")]
    pub use_noctane_branding: bool,
}

impl Default for DiscordSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            show_title: true,
            show_artist: true,
            show_album: true,
            show_artwork: true,
            show_noctane_logo: false,
            show_timestamps: true,
            show_status: true,
            custom_details: String::new(),
            custom_state: String::new(),
            display_mode: "current_track".to_string(),
            hide_local_files: false,
            hide_youtube_music: false,
            use_album_artwork: true,
            use_noctane_branding: false,
        }
    }
}

impl DiscordSettings {
    pub fn validate(&self) -> crate::error::AppResult<()> {
        if !matches!(
            self.display_mode.as_str(),
            "current_track" | "custom_text" | "minimal" | "disabled"
        ) {
            return Err(crate::error::AppError::Provider(
                "Select a valid Discord display mode.".into(),
            ));
        }
        if [&self.custom_details, &self.custom_state]
            .into_iter()
            .any(|value| value.chars().count() > 128 || value.chars().any(char::is_control))
        {
            return Err(crate::error::AppError::Provider(
                "Discord custom text must be 128 characters or fewer.".into(),
            ));
        }
        Ok(())
    }
}

/// Discord client state, managed as Tauri state.
pub struct DiscordManager {
    pub client: tokio::sync::Mutex<Option<client::DiscordClient>>,
    pub settings: tokio::sync::RwLock<DiscordSettings>,
    pub status: tokio::sync::RwLock<DiscordConnectionStatus>,
}

impl DiscordManager {
    pub fn new(settings: DiscordSettings) -> Self {
        DiscordManager {
            client: tokio::sync::Mutex::new(None),
            settings: tokio::sync::RwLock::new(settings),
            status: tokio::sync::RwLock::new(DiscordConnectionStatus::Disconnected),
        }
    }

    pub async fn try_connect(&self) {
        let settings = self.settings.read().await;
        if !settings.enabled || settings.display_mode == "disabled" {
            return;
        }
        let mut client = self.client.lock().await;
        let _ = self.ensure_connection(&mut client).await;
    }

    async fn ensure_connection(
        &self,
        slot: &mut Option<client::DiscordClient>,
    ) -> Result<(), String> {
        let client = slot.get_or_insert_with(client::DiscordClient::new);
        let result = if client.is_connected() {
            Ok(())
        } else {
            client.connect(DISCORD_CLIENT_ID).await
        };
        *self.status.write().await = match &result {
            Ok(()) => DiscordConnectionStatus::Connected,
            Err(error) if error.contains("not running") => {
                DiscordConnectionStatus::DiscordNotRunning
            }
            Err(_) => DiscordConnectionStatus::ConnectionFailed,
        };
        result
    }

    pub async fn send(&self, activity: serde_json::Value) -> Result<(), String> {
        let settings = self.settings.read().await;
        if !settings.enabled || settings.display_mode == "disabled" {
            return Ok(());
        }
        let mut slot = self.client.lock().await;
        self.ensure_connection(&mut slot).await?;
        let client = slot.as_mut().unwrap();
        let result = client.update_activity(&activity).await;
        if !client.is_connected() {
            *self.status.write().await = DiscordConnectionStatus::Disconnected;
        }
        result
    }

    pub async fn clear(&self, keep_connection: bool) -> Result<(), String> {
        let mut slot = self.client.lock().await;
        let result = if let Some(client) = slot.as_mut() {
            client.clear().await
        } else {
            Ok(())
        };
        if !keep_connection {
            *slot = None;
        }
        if (!keep_connection || result.is_err())
            && slot.as_ref().is_none_or(|client| !client.is_connected())
        {
            *self.status.write().await = DiscordConnectionStatus::Disconnected;
        }
        result
    }
}

/// Background task: repeatedly attempts to connect to Discord until successful,
/// then polls every 5s to detect Discord closing/restarting.
pub async fn auto_connect_task(handle: tauri::AppHandle) {
    let manager = handle.state::<DiscordManager>();
    loop {
        manager.try_connect().await;
        let connected = *manager.status.read().await == DiscordConnectionStatus::Connected;
        if connected {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        } else {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
    }
}

mod client;
pub mod commands;

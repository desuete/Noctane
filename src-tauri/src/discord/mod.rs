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
    pub status_line: String,
    pub show_artist_badge: bool,
    pub show_when_paused: bool,
    pub listen_button: bool,
    pub download_button: bool,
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
            status_line: "artist".into(),
            show_artist_badge: true,
            show_when_paused: true,
            listen_button: false,
            download_button: false,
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
    fn active(&self) -> bool {
        self.enabled && self.display_mode != "disabled"
    }

    pub fn validate(&self) -> crate::error::AppResult<()> {
        if !matches!(self.status_line.as_str(), "artist" | "track" | "album") {
            return Err(crate::error::AppError::Provider(
                "Select a valid Discord status line.".into(),
            ));
        }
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

/// Serialize settings, socket writes and reconnects so a clear cannot race a replay.
pub struct DiscordManager(tokio::sync::Mutex<Session>);

struct Session {
    enabled: bool,
    client: client::DiscordClient,
    status: DiscordConnectionStatus,
    activity: Option<serde_json::Value>,
}

impl DiscordManager {
    pub fn new(settings: DiscordSettings) -> Self {
        Self(tokio::sync::Mutex::new(Session {
            enabled: settings.active(),
            client: client::DiscordClient::new(),
            status: DiscordConnectionStatus::Disconnected,
            activity: None,
        }))
    }
}

impl Session {
    async fn maintain(&mut self) {
        if !self.enabled || self.client.is_connected() && self.client.ping().await.is_ok() {
            return;
        }
        self.reconnect(client::socket_candidates()).await;
    }

    async fn reconnect(&mut self, paths: Vec<std::path::PathBuf>) {
        self.status = match self.client.connect(DISCORD_CLIENT_ID, paths).await {
            Ok(()) => DiscordConnectionStatus::Connected,
            Err(error) if error.contains("not running") => {
                DiscordConnectionStatus::DiscordNotRunning
            }
            Err(_) => DiscordConnectionStatus::ConnectionFailed,
        };
        if self.client.is_connected() && self.activity.is_some() {
            let _ = self.publish().await;
        }
    }

    async fn publish(&mut self) -> Result<(), String> {
        let result = match &self.activity {
            Some(activity) => self.client.update_activity(activity).await,
            None => self.client.clear().await,
        };
        if !self.client.is_connected() {
            self.status = DiscordConnectionStatus::Disconnected;
        } else if result.is_err() {
            // A rejected replacement must not leave the previous song visible.
            self.activity = None;
            if self.client.clear().await.is_err() {
                self.disconnect();
            }
        }
        result
    }

    fn disconnect(&mut self) {
        self.client = client::DiscordClient::new();
        self.status = DiscordConnectionStatus::Disconnected;
    }

    async fn update(&mut self, activity: Option<serde_json::Value>) -> Result<(), String> {
        if !self.enabled || self.activity == activity {
            return Ok(());
        }
        self.activity = activity;
        if self.client.is_connected() {
            self.publish().await?;
        }
        Ok(())
    }

    async fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            self.maintain().await;
        } else {
            self.activity = None;
            let _ = self.client.clear().await;
            self.disconnect();
        }
    }
}

pub async fn auto_connect_task(handle: tauri::AppHandle) {
    let manager = handle.state::<DiscordManager>();
    loop {
        manager.0.lock().await.maintain().await;
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

mod client;
pub mod commands;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{UnixListener, UnixStream},
    };

    async fn frame(socket: &mut UnixStream, op: u32) -> Value {
        assert_eq!(socket.read_u32_le().await.unwrap(), op);
        let mut data = vec![0; socket.read_u32_le().await.unwrap() as usize];
        socket.read_exact(&mut data).await.unwrap();
        serde_json::from_slice(&data).unwrap()
    }

    async fn reply(socket: &mut UnixStream, op: u32, body: Value) {
        let data = body.to_string();
        socket.write_u32_le(op).await.unwrap();
        socket.write_u32_le(data.len() as u32).await.unwrap();
        socket.write_all(data.as_bytes()).await.unwrap();
    }

    #[tokio::test]
    async fn offline_changes_are_replayed_once_and_disable_clears_and_disconnects() {
        let path = std::env::temp_dir().join(format!("discord-test-{}", uuid::Uuid::new_v4()));
        let mut session = DiscordManager::new(DiscordSettings {
            enabled: true,
            ..Default::default()
        })
        .0
        .into_inner();
        session.reconnect(vec![path.clone()]).await;
        assert_eq!(session.status, DiscordConnectionStatus::DiscordNotRunning);
        session
            .update(Some(json!({"details":"Previous"})))
            .await
            .unwrap();
        let latest = json!({"details":"Current","type":2});
        session.update(Some(latest.clone())).await.unwrap();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            for run in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert_eq!(frame(&mut socket, 0).await["client_id"], DISCORD_CLIENT_ID);
                reply(&mut socket, 1, json!({"cmd":"DISPATCH","evt":"READY"})).await;
                let update = frame(&mut socket, 1).await;
                assert_eq!(update["args"]["activity"]["details"], "Current");
                reply(&mut socket, 1, json!({"nonce":update["nonce"]})).await;
                if run == 0 {
                    continue;
                }
                let ping = frame(&mut socket, 3).await;
                reply(&mut socket, 4, ping).await;
                let clear = frame(&mut socket, 1).await;
                assert!(clear["args"]["activity"].is_null());
                reply(&mut socket, 1, json!({"nonce":clear["nonce"]})).await;
                assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
            }
        });
        session.reconnect(vec![path.clone()]).await;
        assert!(session.client.ping().await.is_err());
        assert!(!session.client.is_connected());
        session.reconnect(vec![path.clone()]).await;
        session.update(Some(latest)).await.unwrap();
        session.maintain().await;
        assert_eq!(session.status, DiscordConnectionStatus::Connected);
        session.set_enabled(false).await;
        assert_eq!(session.status, DiscordConnectionStatus::Disconnected);
        assert!(session.activity.is_none());
        server.await.unwrap();
        std::fs::remove_file(path).unwrap();
    }
}

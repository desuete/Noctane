//! Discord's local IPC transport and framed activity messages.

use std::{path::PathBuf, time::Duration};

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[cfg(windows)]
use tokio::net::windows::named_pipe::ClientOptions;
#[cfg(unix)]
use tokio::net::UnixStream;

trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IpcStream for T {}

type Error = String;

#[derive(Default)]
pub struct DiscordClient {
    connection: Option<Box<dyn IpcStream>>,
}

impl DiscordClient {
    pub fn new() -> Self {
        Self::default()
    }

    async fn write_frame(stream: &mut dyn IpcStream, op: u32, body: &[u8]) -> Result<(), Error> {
        stream
            .write_all(&op.to_le_bytes())
            .await
            .map_err(|error| error.to_string())?;
        stream
            .write_all(&(body.len() as u32).to_le_bytes())
            .await
            .map_err(|error| error.to_string())?;
        stream
            .write_all(body)
            .await
            .map_err(|error| error.to_string())
    }

    async fn read_message(stream: &mut dyn IpcStream) -> Result<Value, Error> {
        loop {
            let mut header = [0; 8];
            stream
                .read_exact(&mut header)
                .await
                .map_err(|error| error.to_string())?;
            let op = u32::from_le_bytes(header[..4].try_into().unwrap());
            let length = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
            if length > 1024 * 1024 {
                return Err("Discord sent an oversized IPC frame.".into());
            }
            let mut body = vec![0; length];
            stream
                .read_exact(&mut body)
                .await
                .map_err(|error| error.to_string())?;
            match op {
                1 | 4 => return serde_json::from_slice(&body).map_err(|error| error.to_string()),
                2 => return Err("Discord closed its IPC connection.".into()),
                3 => Self::write_frame(stream, 4, &body).await?,
                _ => return Err("Discord returned an unexpected IPC frame.".into()),
            }
        }
    }

    pub async fn connect(&mut self, client_id: &str, paths: Vec<PathBuf>) -> Result<(), Error> {
        let mut opened = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        for path in paths {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            #[cfg(unix)]
            let Ok(stream) = tokio::time::timeout_at(deadline, UnixStream::connect(&path)).await
            else {
                return Err("Discord socket timed out".into());
            };
            #[cfg(windows)]
            let stream = ClientOptions::new().open(&path);
            let Ok(mut stream) = stream else { continue };
            opened = true;
            let response = tokio::time::timeout_at(
                deadline.min(tokio::time::Instant::now() + Duration::from_secs(2)),
                async {
                    Self::write_frame(
                        &mut stream,
                        0,
                        json!({ "v": 1, "client_id": client_id })
                            .to_string()
                            .as_bytes(),
                    )
                    .await?;
                    Self::read_message(&mut stream).await
                },
            )
            .await;
            if let Ok(Ok(response)) = response {
                if response["cmd"] == "DISPATCH" && response["evt"] == "READY" {
                    self.connection = Some(Box::new(stream));
                    return Ok(());
                }
            }
        }
        Err(if opened {
            "Discord handshake failed"
        } else {
            "Discord not running"
        }
        .into())
    }

    pub async fn update_activity(&mut self, activity: &Value) -> Result<(), Error> {
        self.request(
            1,
            json!({
                "cmd": "SET_ACTIVITY",
                "args": { "pid": std::process::id(), "activity": activity }
            }),
        )
        .await
    }

    pub async fn ping(&mut self) -> Result<(), Error> {
        let result = self.request(3, json!({})).await;
        if result.is_err() {
            self.connection = None;
        }
        result
    }

    async fn request(&mut self, op: u32, mut body: Value) -> Result<(), Error> {
        let stream = self.connection.as_mut().ok_or("Discord is disconnected.")?;
        let nonce = uuid::Uuid::new_v4().to_string();
        body["nonce"] = json!(nonce);
        let body = body.to_string();
        let response = tokio::time::timeout(Duration::from_secs(2), async {
            Self::write_frame(&mut **stream, op, body.as_bytes()).await?;
            loop {
                let message = Self::read_message(&mut **stream).await?;
                if message["nonce"] == nonce {
                    return Ok::<_, Error>(message);
                }
            }
        })
        .await;
        match response {
            Ok(Ok(message)) if message["evt"] == "ERROR" => {
                let reason = message["data"]["message"]
                    .as_str()
                    .unwrap_or("Invalid activity");
                Err(format!("Discord rejected the activity: {reason}"))
            }
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => {
                self.connection = None;
                Err(error)
            }
            Err(_) => {
                self.connection = None;
                Err("Discord did not acknowledge the request.".into())
            }
        }
    }

    pub async fn clear(&mut self) -> Result<(), Error> {
        if self.connection.is_none() {
            return Ok(());
        }
        self.update_activity(&Value::Null).await
    }

    pub fn is_connected(&self) -> bool {
        self.connection.is_some()
    }
}

pub(super) fn socket_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    return (0..10)
        .map(|id| PathBuf::from(format!(r"\\?\pipe\discord-ipc-{id}")))
        .collect();

    #[cfg(unix)]
    {
        let mut dirs = Vec::new();
        for key in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
            if let Some(path) = std::env::var_os(key).filter(|path| !path.is_empty()) {
                let path = PathBuf::from(path);
                if !dirs.contains(&path) {
                    dirs.push(path);
                }
            }
        }
        let fallback = PathBuf::from("/tmp");
        if !dirs.contains(&fallback) {
            dirs.push(fallback);
        }
        #[cfg(target_os = "linux")]
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
            let root = PathBuf::from(runtime);
            for subdir in [
                "app/com.discordapp.Discord",
                "app/com.discordapp.DiscordCanary",
                "app/dev.vencord.Vesktop",
                "snap.discord",
            ] {
                dirs.push(root.join(subdir));
            }
        }
        dirs.into_iter()
            .flat_map(|dir| (0..10).map(move |id| dir.join(format!("discord-ipc-{id}"))))
            .collect()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn discord_activity_requires_acknowledgement_and_clear_writes_null() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let joined = tokio::spawn(async move {
            for activity in [json!({ "details": "Playing music" }), Value::Null] {
                let received = DiscordClient::read_message(&mut server).await.unwrap();
                assert_eq!(received["cmd"], "SET_ACTIVITY");
                assert_eq!(received["args"]["activity"], activity);
                let body = json!({ "cmd": "SET_ACTIVITY", "nonce": received["nonce"] });
                DiscordClient::write_frame(&mut server, 1, body.to_string().as_bytes())
                    .await
                    .unwrap();
            }
        });
        let mut ipc = DiscordClient {
            connection: Some(Box::new(client)),
        };
        ipc.update_activity(&json!({ "details": "Playing music" }))
            .await
            .unwrap();
        ipc.clear().await.unwrap();
        joined.await.unwrap();
    }
}

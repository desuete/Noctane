use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};
use uuid::Uuid;

use super::google::{oauth_state, receive_code, AuthStart, GoogleAuth, GoogleAuthStatus};
use crate::error::{AppError, AppResult};

#[derive(Default)]
pub struct AuthPending(Mutex<Option<PendingSignIn>>);

struct PendingSignIn {
    id: Uuid,
    start: AuthStart,
    callback: JoinHandle<AppResult<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCredentials {
    client_id: Option<String>,
    client_secret: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectResponse {
    attempt_id: Uuid,
}

fn auth_error(message: impl Into<String>) -> AppError {
    AppError::Provider(message.into())
}

#[tauri::command]
pub async fn auth_google_connect(
    app: AppHandle,
    auth: State<'_, GoogleAuth>,
    pending: State<'_, AuthPending>,
    req: ClientCredentials,
) -> AppResult<ConnectResponse> {
    let mut pending = pending.0.lock().await;
    if let Some(client_id) = req.client_id {
        let id = client_id.trim();
        if !id.ends_with(".apps.googleusercontent.com")
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
        {
            return Err(auth_error("Enter a Google desktop OAuth client ID."));
        }
        auth.set_client_id(id.to_owned())?;
    }
    if let Some(secret) = req.client_secret.filter(|value| !value.trim().is_empty()) {
        auth.set_client_secret(secret)?;
    }
    if let Some(old) = pending.take() {
        old.callback.abort();
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect = format!(
        "http://127.0.0.1:{}/callback",
        listener.local_addr()?.port()
    );
    let state = oauth_state();
    let start = auth.start_auth(redirect, &state)?;
    app.opener()
        .open_url(&start.auth_url, None::<&str>)
        .map_err(|error| auth_error(format!("Could not open Google sign-in: {error}")))?;
    let id = Uuid::new_v4();
    let callback = tokio::spawn(async move { receive_code(listener, &state).await });
    *pending = Some(PendingSignIn {
        id,
        start,
        callback,
    });
    Ok(ConnectResponse { attempt_id: id })
}

#[tauri::command]
pub async fn auth_google_callback(
    auth: State<'_, GoogleAuth>,
    pending: State<'_, AuthPending>,
    attempt_id: Uuid,
) -> AppResult<GoogleAuthStatus> {
    let mut pending = pending.0.lock().await;
    let attempt = pending
        .as_ref()
        .filter(|attempt| attempt.id == attempt_id)
        .ok_or_else(|| auth_error("Start a new Google sign-in."))?;
    if !attempt.callback.is_finished() {
        return Err(auth_error(
            "Complete Google sign-in in your browser and try again.",
        ));
    }
    let attempt = pending.take().unwrap();
    let code = attempt
        .callback
        .await
        .map_err(|error| auth_error(format!("Google callback failed: {error}")))??;
    auth.complete_auth(code, attempt.start).await?;
    auth.status().await
}

#[tauri::command]
pub async fn auth_google_status(auth: State<'_, GoogleAuth>) -> AppResult<GoogleAuthStatus> {
    auth.status().await
}

#[tauri::command]
pub async fn auth_google_disconnect(
    auth: State<'_, GoogleAuth>,
    pending: State<'_, AuthPending>,
) -> AppResult<()> {
    let mut pending = pending.0.lock().await;
    if let Some(attempt) = pending.take() {
        attempt.callback.abort();
    }
    auth.disconnect().await
}

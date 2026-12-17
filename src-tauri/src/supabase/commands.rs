//! Tauri commands for Supabase authentication.
//!
//! Commands:
//!   - supabase_sign_up: create a new account
//!   - supabase_sign_in: sign in with email/password
//!   - supabase_sign_out: sign out and clear credentials
//!   - supabase_status: check connection state and refresh tokens if needed

use tauri::State;

use super::client::{
    AccountChange, AuthCallbackProgress, SupabaseAuthResult, SupabaseAuthStatus, SupabaseClient,
};
use crate::error::AppResult;

/// Sign up a new Supabase account with email and password.
///
/// Returns `connected: true` only when a valid session was persisted.
/// Returns `connected: false` when signup succeeded but email confirmation
/// is required (no session tokens issued).
#[tauri::command]
pub async fn supabase_sign_up(
    app: tauri::AppHandle,
    auth: State<'_, SupabaseClient>,
    email: String,
    password: String,
    display_name: Option<String>,
) -> AppResult<SupabaseAuthResult> {
    register_auth_callback(&app)?;
    auth.sign_up(email, password, display_name).await
}

fn register_auth_callback(_app: &tauri::AppHandle) -> AppResult<()> {
    #[cfg(any(target_os = "linux", all(debug_assertions, target_os = "windows")))]
    {
        use tauri_plugin_deep_link::DeepLinkExt;
        _app.deep_link().register_all().map_err(|_| {
            crate::error::AppError::Provider(
                "Could not register the Noctane browser callback.".into(),
            )
        })?;
    }
    Ok(())
}

/// Sign in to Supabase with email and password.
#[tauri::command]
pub async fn supabase_sign_in(
    auth: State<'_, SupabaseClient>,
    email: String,
    password: String,
) -> AppResult<SupabaseAuthResult> {
    auth.sign_in(email, password).await
}

/// Sign out of Supabase and clear all stored credentials.
#[tauri::command]
pub async fn supabase_sign_out(auth: State<'_, SupabaseClient>) -> AppResult<()> {
    auth.sign_out().await
}

/// Check the Supabase connection status.
///
/// Refreshes the access token if it is expired or expiring soon.
/// Network failures preserve stored credentials — they do NOT imply revocation.
#[tauri::command]
pub async fn supabase_status(auth: State<'_, SupabaseClient>) -> AppResult<SupabaseAuthStatus> {
    auth.status().await
}

#[tauri::command]
pub async fn supabase_sign_in_with_discord(
    app: tauri::AppHandle,
    auth: State<'_, SupabaseClient>,
) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;

    auth.begin_discord_sign_in(|url| {
        register_auth_callback(&app)?;
        app.opener().open_url(url, None::<&str>).map_err(|_| {
            crate::error::AppError::Provider(
                "Could not open Discord sign-in in your browser.".into(),
            )
        })
    })
    .await
}

#[tauri::command]
pub async fn supabase_cancel_discord(auth: State<'_, SupabaseClient>) -> AppResult<()> {
    auth.cancel_discord_sign_in().await
}

#[tauri::command]
pub async fn supabase_auth_progress(
    auth: State<'_, SupabaseClient>,
) -> AppResult<AuthCallbackProgress> {
    Ok(auth.auth_progress().await)
}

#[cfg(desktop)]
pub fn listen_for_auth_callbacks(app: &tauri::AppHandle) {
    use tauri::{Emitter, Manager};
    use tauri_plugin_deep_link::DeepLinkExt;

    let receive = {
        let app = app.clone();
        move |urls: Vec<reqwest::Url>| {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let auth = app.state::<SupabaseClient>();
                for url in urls {
                    if auth.receive_auth_callback(&url).await {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.unminimize();
                            let _ = window.set_focus();
                        }
                        let _ = app.emit("supabase-auth-result", ());
                    }
                }
            });
        }
    };
    let on_open = receive.clone();
    app.deep_link()
        .on_open_url(move |event| on_open(event.urls()));
    if let Ok(Some(urls)) = app.deep_link().get_current() {
        receive(urls);
    }
}

#[tauri::command]
pub async fn supabase_update_user(
    auth: State<'_, SupabaseClient>,
    change: AccountChange,
) -> AppResult<SupabaseAuthStatus> {
    auth.update_user(change).await
}

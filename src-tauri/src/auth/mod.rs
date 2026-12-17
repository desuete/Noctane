//! Google OAuth 2.0 authentication module.
//!
//! Provides desktop-app OAuth 2.0 with PKCE for connecting a Google account.
//! Tokens are stored in the OS credential store (Windows Credential Manager).

pub mod commands;
pub mod google;

use crate::auth::google::GoogleAuth;
use crate::catalog::config::ProviderConfig;
use reqwest::Client;

pub use commands::AuthPending;

/// Builds the `GoogleAuth` service from Tauri-managed state.
pub fn build_auth(client: Client, config: ProviderConfig) -> GoogleAuth {
    GoogleAuth::new(client, config)
}

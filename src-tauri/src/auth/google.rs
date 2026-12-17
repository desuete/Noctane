//! Google OAuth 2.0 authentication for desktop applications.
//!
//! Uses the Authorization Code Flow with PKCE (Proof Key for Code Exchange),
//! as specified in RFC 7636 and Google's OAuth 2.0 for Desktop Apps guide.
//!
//! This authenticates the user's Google account and provides access to the
//! YouTube Data API v3 (user's playlists, liked videos, channel info). It does
//! NOT authenticate the YouTube Music InnerTube playback flow used by mpv+yt-dlp,
//! and does NOT fix the "Sign in to confirm you're not a bot" challenge.
//! OAuth tokens from the YouTube Data API are not accepted by InnerTube.

use std::collections::HashMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::config::ProviderConfig;
use crate::error::{AppError, AppResult};

/// Google OAuth 2.0 endpoints.
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";

/// Scopes requested from the user. YouTube Data API v3 read-only access plus
/// basic profile info. These do NOT grant YouTube Music stream access.
const SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/youtube.readonly",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
];

/// Credential keys stored in the OS credential store (Windows Credential Manager).
const KEY_ACCESS_TOKEN: &str = "google.access_token";
const KEY_REFRESH_TOKEN: &str = "google.refresh_token";
const KEY_ACCESS_TOKEN_EXPIRES_AT: &str = "google.access_token_expires_at";
const KEY_GOOGLE_CLIENT_ID: &str = "google.client_id";
const KEY_GOOGLE_CLIENT_SECRET: &str = "google.client_secret";
const KEY_GOOGLE_ID: &str = "google.id";
const KEY_GOOGLE_EMAIL: &str = "google.email";
const KEY_GOOGLE_NAME: &str = "google.name";
const KEY_GOOGLE_PICTURE: &str = "google.picture";

/// Environment variable name for the Google OAuth client ID.
pub const ENV_GOOGLE_CLIENT_ID: &str = "NOCTANE_GOOGLE_CLIENT_ID";

const ENV_GOOGLE_CLIENT_SECRET: &str = "NOCTANE_GOOGLE_CLIENT_SECRET";

/// State returned by `start_auth`: the authorization URL to open plus the PKCE
/// code verifier that must be presented to `complete_auth`.
pub struct AuthStart {
    pub auth_url: String,
    /// Opaque PKCE verifier. The frontend must pass this back unchanged to
    /// `complete_auth` so the authorization code can be exchanged.
    pub code_verifier: String,
    pub redirect_uri: String,
}

/// Result of `complete_auth`: the connected Google account profile.
pub struct AuthResult {
    pub google_id: String,
    pub email: String,
    pub name: Option<String>,
    pub picture: Option<String>,
}

/// Status of the Google account connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleAuthStatus {
    pub connected: bool,
    pub google_id: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
    pub picture: Option<String>,
    pub expires_at: Option<i64>,
}

/// Token response from Google's token endpoint.
#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
    token_type: String,
    #[allow(dead_code)]
    id_token: Option<String>,
}

/// Error response from Google's token endpoint.
#[derive(Deserialize)]
struct TokenErrorResponse {
    error: String,
    error_description: Option<String>,
}

/// User info from Google's userinfo endpoint.
#[derive(Deserialize)]
struct UserInfo {
    #[serde(rename = "sub", alias = "id")]
    id: String,
    email: String,
    #[allow(dead_code)]
    #[serde(default, alias = "email_verified")]
    verified_email: bool,
    name: Option<String>,
    given_name: Option<String>,
    family_name: Option<String>,
    picture: Option<String>,
    locale: Option<String>,
}

/// Generate a PKCE code verifier: 96 random bytes encoded as base64url (no padding).
/// This yields 128 characters, within the 43–128 character range required by RFC 7636.
fn generate_code_verifier() -> String {
    let mut bytes = [0u8; 96];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Generate a PKCE code challenge from a verifier: SHA256(verifier) encoded as base64url.
fn generate_code_challenge(code_verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    let hash = hasher.finalize();
    URL_SAFE_NO_PAD.encode(hash)
}

/// Build the Google authorization URL.
fn build_auth_url(client_id: &str, code_challenge: &str, redirect: &str, state: &str) -> String {
    let scopes = SCOPES.join(" ");
    format!(
        "{AUTH_URL}?client_id={id}&redirect_uri={redirect_uri}&state={state}&response_type=code&scope={scopes}&code_challenge={code_challenge}&code_challenge_method=S256&access_type=offline&prompt=consent",
        id = urlencoding::encode(client_id),
        redirect_uri = urlencoding::encode(redirect),
        scopes = urlencoding::encode(&scopes),
    )
}

/// Exchange an authorization code for access + refresh tokens.
async fn exchange_code(
    client: &Client,
    client_id: &str,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
    client_secret: Option<String>,
) -> AppResult<TokenResponse> {
    let mut params = HashMap::new();
    params.insert("code", code.to_string());
    params.insert("client_id", client_id.to_string());
    params.insert("redirect_uri", redirect_uri.to_owned());
    params.insert("code_verifier", code_verifier.to_string());
    params.insert("grant_type", "authorization_code".to_string());
    if let Some(secret) = client_secret {
        params.insert("client_secret", secret);
    }

    let response = client
        .post(TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("Google token request failed: {e}")))?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| AppError::Network(format!("Google token response unreadable: {e}")))?;

    if !status.is_success() {
        let err: Option<TokenErrorResponse> = serde_json::from_str(&body).ok();
        return Err(AppError::Provider(format!(
            "Google token exchange failed (HTTP {status}): {}",
            err.map(|e| e.error_description.unwrap_or(e.error))
                .unwrap_or_else(|| body.clone())
        )));
    }

    serde_json::from_str::<TokenResponse>(&body)
        .map_err(|e| AppError::Provider(format!("Google returned invalid token response: {e}")))
}

/// Refresh an access token using a refresh token.
async fn refresh_access_token(
    client: &Client,
    client_id: &str,
    refresh_token: &str,
    client_secret: Option<String>,
) -> AppResult<TokenResponse> {
    let mut params = HashMap::new();
    params.insert("client_id", client_id.to_string());
    params.insert("refresh_token", refresh_token.to_string());
    params.insert("grant_type", "refresh_token".to_string());
    if let Some(secret) = client_secret {
        params.insert("client_secret", secret);
    }

    let response = client
        .post(TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("Google token refresh failed: {e}")))?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| AppError::Network(format!("Google token refresh response unreadable: {e}")))?;

    if !status.is_success() {
        let err: Option<TokenErrorResponse> = serde_json::from_str(&body).ok();
        return Err(AppError::Provider(format!(
            "Google token refresh failed (HTTP {status}): {}",
            err.map(|e| e.error_description.unwrap_or(e.error))
                .unwrap_or_else(|| body.clone())
        )));
    }

    serde_json::from_str::<TokenResponse>(&body)
        .map_err(|e| AppError::Provider(format!("Google returned invalid refresh response: {e}")))
}

/// Fetch the authenticated user's profile from Google.
async fn fetch_user_info(client: &Client, access_token: &str) -> AppResult<UserInfo> {
    let response = client
        .get(USERINFO_URL)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("Google userinfo request failed: {e}")))?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| AppError::Network(format!("Google userinfo response unreadable: {e}")))?;

    if !status.is_success() {
        return Err(AppError::Provider(format!(
            "Google userinfo failed (HTTP {status}): {body}"
        )));
    }

    serde_json::from_str::<UserInfo>(&body)
        .map_err(|e| AppError::Provider(format!("Google returned invalid userinfo: {e}")))
}

/// Revoke an access or refresh token with Google.
async fn revoke_token(client: &Client, token: &str) -> AppResult<()> {
    let response = client
        .post(REVOKE_URL)
        .form(&[("token", token)])
        .send()
        .await
        .map_err(|error| {
            AppError::Network(format!("Could not revoke the Google token: {error}"))
        })?;
    if !response.status().is_success() {
        return Err(AppError::Provider(format!(
            "Google token revocation returned HTTP {}.",
            response.status()
        )));
    }
    Ok(())
}

/// The Google OAuth client. Holds the HTTP client and a reference to the config
/// for reading/writing tokens.
pub struct GoogleAuth {
    client: Client,
    config: ProviderConfig,
}

impl GoogleAuth {
    pub fn new(client: Client, config: ProviderConfig) -> Self {
        GoogleAuth { client, config }
    }

    /// Read the Google OAuth client ID from environment or stored credentials.
    fn client_id(&self) -> AppResult<String> {
        std::env::var(ENV_GOOGLE_CLIENT_ID)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .or_else(|| self.config.get_credential(KEY_GOOGLE_CLIENT_ID))
            .ok_or_else(|| {
                AppError::Provider(
                    "Google OAuth client ID not configured. Set NOCTANE_GOOGLE_CLIENT_ID or enter it in Settings."
                        .to_string(),
                )
            })
    }

    /// Set the Google OAuth client ID in stored credentials.
    pub fn set_client_id(&self, client_id: String) -> AppResult<()> {
        self.config
            .set_credential(KEY_GOOGLE_CLIENT_ID, Some(client_id))
    }

    pub fn set_client_secret(&self, secret: String) -> AppResult<()> {
        self.config
            .set_credential(KEY_GOOGLE_CLIENT_SECRET, Some(secret))
    }

    fn client_secret(&self) -> Option<String> {
        std::env::var(ENV_GOOGLE_CLIENT_SECRET)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| self.config.get_credential(KEY_GOOGLE_CLIENT_SECRET))
    }

    pub fn start_auth(&self, redirect_uri: String, state: &str) -> AppResult<AuthStart> {
        let client_id = self.client_id()?;
        let code_verifier = generate_code_verifier();
        let code_challenge = generate_code_challenge(&code_verifier);
        let auth_url = build_auth_url(&client_id, &code_challenge, &redirect_uri, state);
        Ok(AuthStart {
            auth_url,
            code_verifier,
            redirect_uri,
        })
    }

    pub async fn complete_auth(&self, code: String, start: AuthStart) -> AppResult<AuthResult> {
        let client_id = self.client_id()?;
        let token_response = exchange_code(
            &self.client,
            &client_id,
            &code,
            &start.code_verifier,
            &start.redirect_uri,
            self.client_secret(),
        )
        .await?;

        let access_token = &token_response.access_token;
        let user_info = fetch_user_info(&self.client, access_token).await?;

        let expires_at = chrono::Utc::now()
            .timestamp()
            .checked_add(token_response.expires_in as i64)
            .ok_or_else(|| AppError::Provider("Invalid token expiry from Google".to_string()))?;

        // Store tokens and profile in the credential store.
        self.config
            .set_credential(KEY_ACCESS_TOKEN, Some(access_token.clone()))?;
        if let Some(rt) = token_response.refresh_token {
            self.config.set_credential(KEY_REFRESH_TOKEN, Some(rt))?;
        }
        self.config
            .set_credential(KEY_ACCESS_TOKEN_EXPIRES_AT, Some(expires_at.to_string()))?;
        self.config
            .set_credential(KEY_GOOGLE_CLIENT_ID, Some(client_id))?;
        self.config
            .set_credential(KEY_GOOGLE_ID, Some(user_info.id.clone()))?;
        self.config
            .set_credential(KEY_GOOGLE_EMAIL, Some(user_info.email.clone()))?;
        self.config
            .set_credential(KEY_GOOGLE_NAME, user_info.name.clone())?;
        self.config
            .set_credential(KEY_GOOGLE_PICTURE, user_info.picture.clone())?;

        Ok(AuthResult {
            google_id: user_info.id,
            email: user_info.email,
            name: user_info.name,
            picture: user_info.picture,
        })
    }

    /// Get the current connection status, refreshing the access token if needed.
    pub async fn status(&self) -> AppResult<GoogleAuthStatus> {
        let client_id = match self.client_id() {
            Ok(id) => id,
            Err(_) => {
                return Ok(GoogleAuthStatus {
                    connected: false,
                    google_id: None,
                    email: None,
                    name: None,
                    picture: None,
                    expires_at: None,
                });
            }
        };

        let access_token = self.config.get_credential(KEY_ACCESS_TOKEN);
        let refresh_token = self.config.get_credential(KEY_REFRESH_TOKEN);
        let expires_at_str = self.config.get_credential(KEY_ACCESS_TOKEN_EXPIRES_AT);

        let (access_token_result, expires_at) = match (access_token, expires_at_str) {
            (Some(at), Some(eat)) => {
                let expires_at: i64 = eat.parse().unwrap_or(0);
                let now = chrono::Utc::now().timestamp();
                if now < expires_at - 60 {
                    // Token still valid (with 60s safety margin).
                    (Some(at), Some(expires_at))
                } else {
                    let rt = refresh_token.unwrap_or_default();
                    if rt.is_empty() {
                        (None, None)
                    } else {
                        match refresh_access_token(
                            &self.client,
                            &client_id,
                            &rt,
                            self.client_secret(),
                        )
                        .await
                        {
                            Ok(new_tokens) => {
                                let new_at = new_tokens.access_token;
                                let new_expires = chrono::Utc::now()
                                    .timestamp()
                                    .checked_add(new_tokens.expires_in as i64)
                                    .ok_or_else(|| {
                                        AppError::Provider(
                                            "Invalid token expiry from Google".to_string(),
                                        )
                                    })?;
                                self.config
                                    .set_credential(KEY_ACCESS_TOKEN, Some(new_at.clone()))?;
                                self.config.set_credential(
                                    KEY_ACCESS_TOKEN_EXPIRES_AT,
                                    Some(new_expires.to_string()),
                                )?;
                                if let Some(rt) = new_tokens.refresh_token {
                                    self.config.set_credential(KEY_REFRESH_TOKEN, Some(rt))?;
                                }
                                (Some(new_at), Some(new_expires))
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
            }
            _ => (None, None),
        };

        Ok(GoogleAuthStatus {
            connected: access_token_result.is_some(),
            google_id: self.config.get_credential(KEY_GOOGLE_ID),
            email: self.config.get_credential(KEY_GOOGLE_EMAIL),
            name: self.config.get_credential(KEY_GOOGLE_NAME),
            picture: self.config.get_credential(KEY_GOOGLE_PICTURE),
            expires_at,
        })
    }

    /// Disconnect: revoke tokens with Google and clear local storage.
    pub async fn disconnect(&self) -> AppResult<()> {
        self.disconnect_inner().await
    }

    async fn disconnect_inner(&self) -> AppResult<()> {
        let token = self
            .config
            .get_credential(KEY_REFRESH_TOKEN)
            .or_else(|| self.config.get_credential(KEY_ACCESS_TOKEN));
        let mut errors = Vec::new();
        if let Some(token) = token {
            if let Err(error) = revoke_token(&self.client, &token).await {
                errors.push(error.to_string());
            }
        }
        for key in [
            KEY_ACCESS_TOKEN,
            KEY_REFRESH_TOKEN,
            KEY_ACCESS_TOKEN_EXPIRES_AT,
            KEY_GOOGLE_ID,
            KEY_GOOGLE_EMAIL,
            KEY_GOOGLE_NAME,
            KEY_GOOGLE_PICTURE,
        ] {
            if let Err(error) = self.config.set_credential(key, None) {
                errors.push(error.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(AppError::Provider(errors.join(" ")))
        }
    }

    /// Get a valid access token, refreshing if necessary. Returns None if not connected.
    pub async fn access_token(&self) -> AppResult<Option<String>> {
        let status = self.status().await?;
        Ok(if status.connected {
            self.config.get_credential(KEY_ACCESS_TOKEN)
        } else {
            None
        })
    }
}

pub fn oauth_state() -> String {
    generate_code_verifier()
}

pub async fn receive_code(listener: TcpListener, state: &str) -> AppResult<String> {
    use std::time::Duration;
    tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            let (mut stream, _) = listener.accept().await?;
            let result = tokio::time::timeout(Duration::from_secs(3), async {
                let mut buf = [0; 8192];
                let mut read = 0;
                loop {
                    let bytes = stream.read(&mut buf[read..]).await?;
                    if bytes == 0 { return Ok::<_, std::io::Error>(None); }
                    read += bytes;
                    if buf[..read].contains(&b'\n') || read == buf.len() { break; }
                }
                Ok(callback_code(&String::from_utf8_lossy(&buf[..read]), state))
            }).await;
            let response = match result {
                Ok(Ok(Some(result))) => result,
                _ => continue,
            };
            let message = if response.is_ok() {
                "Google responded. Return to Noctane to finish signing in."
            } else {
                "Google sign-in was not completed. Return to Noctane for details."
            };
            let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}", message.len());
            let _ = tokio::time::timeout(Duration::from_secs(1), stream.write_all(reply.as_bytes())).await;
            return response;
        }
    }).await.map_err(|_| AppError::Provider("Google sign-in timed out. Start a new connection.".into()))?
}

fn callback_code(request: &str, expected_state: &str) -> Option<AppResult<String>> {
    let path = request
        .lines()
        .next()?
        .strip_prefix("GET ")?
        .split_whitespace()
        .next()?;
    let (path, query) = path.split_once('?')?;
    if path != "/callback" {
        return None;
    }
    let params: HashMap<_, _> = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .collect();
    if params.get("state").copied() != Some(expected_state) {
        return None;
    }
    Some(
        params
            .get("code")
            .and_then(|code| urlencoding::decode(code).ok())
            .filter(|code| !code.is_empty())
            .map(|code| code.into_owned())
            .ok_or_else(|| AppError::Provider("Google did not authorize this sign-in.".into())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_code_verifier_and_challenge() {
        let verifier = generate_code_verifier();
        assert!(verifier.len() >= 43);
        assert!(verifier.len() <= 128);
        assert!(verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~')));

        let challenge = generate_code_challenge(&verifier);
        assert_eq!(challenge.len(), 43); // SHA256 = 32 bytes -> 43 base64url chars
        assert!(challenge
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~')));
    }

    #[test]
    fn builds_auth_url_with_required_params() {
        let url = build_auth_url(
            "test_client_id",
            "test_challenge",
            "http://127.0.0.1:1234/callback",
            "example-state",
        );
        assert!(url.contains(AUTH_URL));
        assert!(url.contains("client_id=test_client_id"));
        assert!(url.contains("redirect_uri="));
        assert!(url.contains("state=example-state"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("scope="));
        assert!(url.contains("code_challenge=test_challenge"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("access_type=offline"));
        assert!(url.contains("prompt=consent"));
    }

    #[test]
    fn rejects_callbacks_with_the_wrong_state() {
        let request = "GET /callback?code=4%2F0Ax4XwAbcdef&state=xyz HTTP/1.1\r\n";
        assert_eq!(
            callback_code(request, "xyz").unwrap().unwrap(),
            "4/0Ax4XwAbcdef"
        );
        assert!(callback_code(request, "other").is_none());
        assert!(callback_code(
            "GET /callback?state=xyz&error=access_denied HTTP/1.1",
            "xyz"
        )
        .unwrap()
        .is_err());
    }
}

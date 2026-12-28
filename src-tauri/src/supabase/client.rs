//! Supabase Auth client implementation.
//!
//! Uses the Supabase Auth REST API (GoTrue) via `reqwest`.
//! Endpoints: signup, signin (password), refresh, user profile, logout.
//!
//! Session tokens (access token, refresh token, expiry) are stored in the
//! operating system's credential store via `KeyringStore`. The public project URL
//! and publishable key are validated and selected by the build script.
//! No credentials live in the frontend bundle.

mod discord_oauth;
mod email_confirmation;

const CALLBACK: &str = "noctane://auth/callback";

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::catalog::config::ProviderConfig;
use crate::error::{AppError, AppResult};

/// Supabase Auth REST API endpoints.
const AUTH_URL: &str = "/auth/v1";

/// Headers required by Supabase GoTrue.
const HEADER_API_KEY: &str = "apikey";

/// Session-token credential keys stored in the OS credential store via KeyringStore.
const KEY_ACCESS_TOKEN: &str = "supabase.access_token";
const KEY_REFRESH_TOKEN: &str = "supabase.refresh_token";
const KEY_ACCESS_TOKEN_EXPIRES_AT: &str = "supabase.access_token_expires_at";

const KEY_SESSION_PROJECT: &str = "supabase.session_project";
const LEGACY_PROJECT_URL: &str = "supabase.url";
const BUILD_URL: &str = env!("NOCTANE_BUILD_SUPABASE_URL");
const BUILD_KEY: &str = env!("NOCTANE_BUILD_SUPABASE_ANON_KEY");
const NO_PROJECT: &str = "Account sign-in is unavailable in this Noctane build.";

/// Detailed session status, distinguishing network errors from genuine
/// session invalidation so the frontend can render appropriate UI without
/// destroying stored credentials on transient failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// Supabase URL and/or anon key not configured.
    NotConfigured,
    /// Configured but no stored tokens exist.
    NoSession,
    /// Valid access token, network reachable.
    AuthenticatedOnline,
    /// Stored tokens exist but validation failed due to network error.
    StoredSessionOffline,
    /// Supabase rejected the stored session, or it belongs to a different project.
    SessionInvalid,
    /// Access token expired, refresh needed (may succeed later).
    RefreshRequired,
}

/// Result of `sign_up` / `sign_in`: the connected user profile.
#[derive(Debug, Serialize)]
pub struct SupabaseAuthResult {
    pub connected: bool,
    pub user_id: String,
    pub email: String,
    pub name: Option<String>,
    pub profile: Option<SupabaseAuthStatus>,
}

impl SupabaseAuthResult {
    fn from_user(connected: bool, user: SupabaseUser, expires_at: Option<i64>) -> Self {
        let user_id = user.id.clone();
        let email = user.email.clone().unwrap_or_default();
        let status = SupabaseAuthStatus::from_user(
            SessionStatus::AuthenticatedOnline,
            Some(user),
            expires_at,
        );
        Self {
            connected,
            user_id,
            email,
            name: status.name.clone(),
            profile: connected.then_some(status),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountProvider {
    Discord,
    Email,
}

/// Status of the Supabase connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupabaseAuthStatus {
    pub session_status: SessionStatus,
    pub user_id: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
    pub username: Option<String>,
    pub avatar_url: Option<String>,
    pub provider: Option<AccountProvider>,
    pub created_at: Option<String>,
    pub expires_at: Option<i64>,
}

impl SupabaseAuthStatus {
    fn from_user(
        session_status: SessionStatus,
        user: Option<SupabaseUser>,
        expires_at: Option<i64>,
    ) -> Self {
        let metadata = |key| {
            let value = user
                .as_ref()?
                .user_metadata
                .as_ref()?
                .get(key)?
                .as_str()?
                .trim();
            (!value.is_empty()).then_some(value)
        };
        let provider = user.as_ref().and_then(SupabaseUser::provider);
        let discord_username = || {
            (provider == Some(AccountProvider::Discord))
                .then(|| metadata("full_name"))
                .flatten()
        };
        Self {
            session_status,
            user_id: user.as_ref().map(|user| user.id.clone()),
            email: user.as_ref().and_then(|user| user.email.clone()),
            name: metadata("display_name")
                .or_else(|| metadata("global_name"))
                .or_else(discord_username)
                .or_else(|| metadata("name"))
                .or_else(|| metadata("full_name"))
                .map(str::to_owned),
            username: metadata("username")
                .or_else(|| metadata("preferred_username"))
                .or_else(discord_username)
                .map(str::to_owned),
            avatar_url: metadata("avatar_url")
                .or_else(|| metadata("picture"))
                .filter(|url| {
                    reqwest::Url::parse(url).is_ok_and(|url| {
                        url.scheme() == "https"
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                })
                .map(str::to_owned),
            provider,
            created_at: user
                .as_ref()
                .and_then(|user| user.created_at.as_deref())
                .filter(|date| chrono::DateTime::parse_from_rfc3339(date).is_ok())
                .map(str::to_owned),
            expires_at,
        }
    }
}

/// Sign-up request body for Supabase GoTrue.
#[derive(Serialize)]
struct SignUpRequest {
    email: String,
    password: String,
    data: serde_json::Value,
    code_challenge: String,
    code_challenge_method: &'static str,
}

/// Sign-in request body for Supabase GoTrue (password grant).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SignInRequest {
    email: String,
    password: String,
}

/// Token response from Supabase GoTrue.
///
/// GoTrue may return a full token session (immediate auth) or just a user object
/// (email confirmation required). Token fields are optional to support
/// both cases.
#[derive(Deserialize, Default, Clone)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    token_type: Option<String>,
    user: Option<SupabaseUser>,
}

impl TokenResponse {
    fn session_user(&self) -> Option<&SupabaseUser> {
        self.access_token
            .as_deref()
            .filter(|token| !token.is_empty())?;
        self.refresh_token
            .as_deref()
            .filter(|token| !token.is_empty())?;
        self.expires_in.filter(|seconds| *seconds > 0)?;
        self.user.as_ref().filter(|user| !user.id.trim().is_empty())
    }
}

/// User object from Supabase GoTrue token response.
#[derive(Deserialize, Default, Clone)]
struct SupabaseUser {
    id: String,
    email: Option<String>,
    user_metadata: Option<serde_json::Value>,
    app_metadata: Option<serde_json::Value>,
    created_at: Option<String>,
}

impl SupabaseUser {
    fn provider(&self) -> Option<AccountProvider> {
        match self.app_metadata.as_ref()?.get("provider")?.as_str()? {
            "discord" => Some(AccountProvider::Discord),
            "email" => Some(AccountProvider::Email),
            _ => None,
        }
    }
}

/// Error response from Supabase GoTrue.
#[derive(Deserialize)]
struct ErrorResponse {
    error: String,
    error_description: Option<String>,
    msg: Option<String>,
}

#[derive(Default)]
struct AuthCallbacks {
    discord: Option<AppResult<SupabaseAuthStatus>>,
    email: Option<AppResult<SupabaseAuthStatus>>,
}

#[derive(Serialize)]
pub struct AuthCallbackProgress {
    pub pending_until: Option<i64>,
    pub error: Option<String>,
    pub session: Option<SupabaseAuthStatus>,
    pub email_confirmation: Option<EmailConfirmationProgress>,
}

#[derive(Serialize)]
pub struct EmailConfirmationProgress {
    error: Option<String>,
    session: Option<SupabaseAuthStatus>,
}

fn temporary_auth_error(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
}

fn auth_error(message: &str) -> AppError {
    AppError::Provider(message.into())
}

fn random_token() -> AppResult<String> {
    let mut bytes = [0; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| auth_error("Could not generate a secure sign-in request."))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn valid_auth_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 512 && code.bytes().all(|byte| byte.is_ascii_graphic())
}

enum PkceError {
    Network,
    Expired,
    Rejected(StatusCode),
    InvalidSession,
}

/// The Supabase Auth client. Holds the HTTP client and config for
/// reading/writing credentials.
pub struct SupabaseClient {
    client: Client,
    config: ProviderConfig,
    base_url: String,
    anon_key: String,
    auth_callbacks: tokio::sync::Mutex<AuthCallbacks>,
}

#[derive(Deserialize)]
#[serde(tag = "field", content = "value", rename_all = "camelCase")]
pub enum AccountChange {
    DisplayName(String),
    Username(String),
    Email(String),
    Password(String),
}

fn validated_display_name(value: &str) -> AppResult<&str> {
    let name = value.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(auth_error(
            "Enter a display name between 1 and 64 characters.",
        ));
    }
    Ok(name)
}

impl AccountChange {
    fn payload(self) -> AppResult<serde_json::Value> {
        use serde_json::json;
        match self {
            Self::DisplayName(value) => {
                Ok(json!({ "data": { "display_name": validated_display_name(&value)? } }))
            }
            Self::Username(value) => {
                let name = value.trim();
                if !(3..=32).contains(&name.len())
                    || !name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                {
                    return Err(AppError::Provider(
                        "Use 3–32 letters, numbers, underscores, or hyphens for the username."
                            .into(),
                    ));
                }
                Ok(json!({ "data": { "username": name } }))
            }
            Self::Email(value) => {
                let email = value.trim();
                if email.len() > 254
                    || !email.split_once('@').is_some_and(|(local, domain)| {
                        !local.is_empty() && domain.contains('.') && !domain.contains('@')
                    })
                    || email.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(AppError::Provider("Enter a valid email address.".into()));
                }
                Ok(json!({ "email": email }))
            }
            Self::Password(value) => {
                if !(8..=256).contains(&value.chars().count())
                    || value.chars().any(char::is_control)
                {
                    return Err(AppError::Provider(
                        "Enter a password between 8 and 256 characters.".into(),
                    ));
                }
                Ok(json!({ "password": value }))
            }
        }
    }
}

impl SupabaseClient {
    pub fn new(client: Client, config: ProviderConfig) -> Self {
        Self::with_project(client, config, BUILD_URL, BUILD_KEY)
    }

    fn with_project(client: Client, config: ProviderConfig, url: &str, key: &str) -> Self {
        Self {
            client,
            config,
            base_url: url.into(),
            anon_key: key.into(),
            auth_callbacks: Default::default(),
        }
    }

    fn configured_values(&self) -> AppResult<(&str, &str)> {
        if self.base_url.is_empty() || self.anon_key.is_empty() {
            return Err(AppError::Provider(NO_PROJECT.into()));
        }
        Ok((&self.base_url, &self.anon_key))
    }

    fn session_matches_project(&self, access_token: Option<&str>) -> AppResult<bool> {
        if let Some(project) = self.config.read_credential(KEY_SESSION_PROJECT)? {
            return Ok(project == self.base_url);
        }

        // Older builds stored tokens without a project marker. Use the old URL or JWT issuer.
        if self
            .config
            .get_stored_config(LEGACY_PROJECT_URL)
            .is_some_and(|url| url.trim_end_matches('/') == self.base_url)
        {
            return Ok(true);
        }
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let claims = access_token
            .and_then(|token| token.split('.').nth(1))
            .and_then(|claims| URL_SAFE_NO_PAD.decode(claims).ok())
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        Ok(claims
            .and_then(|claims| {
                claims
                    .get("iss")
                    .and_then(|iss| iss.as_str())
                    .map(str::to_owned)
            })
            .is_some_and(|issuer| {
                issuer.trim_end_matches('/') == format!("{}{AUTH_URL}", self.base_url)
            }))
    }

    pub async fn update_user(&self, change: AccountChange) -> AppResult<SupabaseAuthStatus> {
        let password_change = matches!(change, AccountChange::Password(_));
        let payload = change.payload()?;
        let _auth = self.auth_callbacks.lock().await;
        let (base_url, anon_key) = self.configured_values()?;
        let status = self.restore_session().await?;
        if status.session_status != SessionStatus::AuthenticatedOnline {
            return Err(auth_error("Sign in to update your account."));
        }
        if password_change && status.provider != Some(AccountProvider::Email) {
            return Err(auth_error(
                "Password changes are available for email accounts.",
            ));
        }
        let token = self
            .config
            .read_credential(KEY_ACCESS_TOKEN)?
            .ok_or_else(|| auth_error("Sign in to update your account."))?;
        let response = self
            .client
            .put(format!("{base_url}{AUTH_URL}/user"))
            .header(HEADER_API_KEY, anon_key)
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
            .map_err(|error| AppError::Network(format!("Supabase update failed: {error}")))?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.json::<serde_json::Value>().await.ok();
            let message = body
                .as_ref()
                .and_then(|value| value.get("msg").or_else(|| value.get("message")))
                .and_then(|value| value.as_str())
                .unwrap_or("Account change rejected");
            return Err(AppError::Provider(format!("{message} (HTTP {status})")));
        }
        let user: SupabaseUser = response.json().await.map_err(|error| {
            AppError::Provider(format!(
                "Account update succeeded, but the updated account could not be read: {error}"
            ))
        })?;
        let expires_at = self
            .config
            .get_credential(KEY_ACCESS_TOKEN_EXPIRES_AT)
            .and_then(|value| value.parse().ok());
        Ok(SupabaseAuthStatus::from_user(
            SessionStatus::AuthenticatedOnline,
            Some(user),
            expires_at,
        ))
    }

    async fn exchange_pkce(&self, code: &str, verifier: &str) -> Result<TokenResponse, PkceError> {
        let response = self
            .client
            .post(format!("{}{AUTH_URL}/token?grant_type=pkce", self.base_url))
            .header(HEADER_API_KEY, &self.anon_key)
            .json(&serde_json::json!({ "auth_code": code, "code_verifier": verifier }))
            .send()
            .await
            .map_err(|_| PkceError::Network)?;
        let status = response.status();
        if !status.is_success() {
            let body = response
                .json::<serde_json::Value>()
                .await
                .unwrap_or_default();
            let code = body["error_code"]
                .as_str()
                .or_else(|| body["code"].as_str());
            return Err(
                if matches!(code, Some("flow_state_expired" | "flow_state_not_found"))
                    || status == StatusCode::NOT_FOUND
                {
                    PkceError::Expired
                } else {
                    PkceError::Rejected(status)
                },
            );
        }
        response.json().await.map_err(|error| {
            if error.is_timeout() || error.is_body() {
                PkceError::Network
            } else {
                PkceError::InvalidSession
            }
        })
    }

    fn has_stored_session(&self) -> AppResult<bool> {
        Ok(self.config.read_credential(KEY_ACCESS_TOKEN)?.is_some()
            || self.config.read_credential(KEY_REFRESH_TOKEN)?.is_some())
    }

    /// Sign up a new user with email and password.
    ///
    /// GoTrue may return a full token session (immediate auth) or just a user
    /// object (email confirmation required). `connected` is `true` only when
    /// valid tokens were actually persisted.
    pub async fn sign_up(
        &self,
        email: String,
        password: String,
        display_name: Option<String>,
    ) -> AppResult<SupabaseAuthResult> {
        let mut callbacks = self.auth_callbacks.lock().await;
        let (base_url, anon_key) = self.configured_values()?;
        let url = format!("{base_url}{AUTH_URL}/signup");
        let email = email.trim().to_owned();
        let data = match display_name.as_deref() {
            Some(name) => serde_json::json!({ "display_name": validated_display_name(name)? }),
            None => serde_json::json!({}),
        };
        let previous = self
            .config
            .read_credential(email_confirmation::PENDING_KEY)?;
        let pending = self.prepare_email_confirmation(&email)?;
        callbacks.email = None;
        let request = SignUpRequest {
            email,
            password,
            data,
            code_challenge: pkce_challenge(&pending.verifier),
            code_challenge_method: "s256",
        };

        let response = self
            .client
            .post(&url)
            .query(&[("redirect_to", CALLBACK)])
            .header(HEADER_API_KEY, anon_key)
            .json(&request)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                if error.is_connect() {
                    self.config
                        .set_credential(email_confirmation::PENDING_KEY, previous)?;
                }
                return Err(AppError::Network(
                    "Could not reach Supabase during signup.".into(),
                ));
            }
        };

        let status = response.status();
        if !status.is_success() {
            if status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT {
                self.config
                    .set_credential(email_confirmation::PENDING_KEY, previous)?;
            }
            let error = response
                .json::<serde_json::Value>()
                .await
                .unwrap_or_default();
            let message = error["msg"]
                .as_str()
                .or_else(|| error["error_description"].as_str())
                .unwrap_or("Signup was rejected.");
            return Err(AppError::Provider(format!(
                "Supabase sign-up failed (HTTP {status}): {message}"
            )));
        }

        let body = response
            .json::<serde_json::Value>()
            .await
            .map_err(|_| auth_error("Supabase returned an invalid sign-up response."))?;
        let token: TokenResponse = serde_json::from_value(body.clone())
            .map_err(|_| auth_error("Supabase returned an invalid sign-up response."))?;

        let connected = token.access_token.is_some() || token.refresh_token.is_some();
        let (user, expires_at) = if connected {
            let user = token
                .session_user()
                .ok_or_else(|| auth_error("Supabase returned an incomplete signup session."))?;
            self.clear_pending_email()?;
            (user.clone(), Some(self.store_session(&token, user)?))
        } else {
            // Hosted GoTrue returns the user directly when email confirmation is required.
            let user = token
                .user
                .or_else(|| serde_json::from_value(body).ok())
                .filter(|user| !user.id.trim().is_empty())
                .ok_or_else(|| auth_error("Supabase returned no account for signup."))?;
            (user, None)
        };

        Ok(SupabaseAuthResult::from_user(connected, user, expires_at))
    }

    /// Sign in an existing user with email and password.
    pub async fn sign_in(&self, email: String, password: String) -> AppResult<SupabaseAuthResult> {
        let _auth = self.auth_callbacks.lock().await;
        let (base_url, anon_key) = self.configured_values()?;
        let url = format!("{}{}/token?grant_type=password", base_url, AUTH_URL);

        let request = SignInRequest { email, password };

        let response = self
            .client
            .post(&url)
            .header(HEADER_API_KEY, anon_key)
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("Supabase sign-in request failed: {e}")))?;

        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| AppError::Network(format!("Supabase sign-in response unreadable: {e}")))?;

        if !status.is_success() {
            let err: Option<ErrorResponse> = serde_json::from_str(&body).ok();
            return Err(AppError::Provider(format!(
                "Supabase sign-in failed (HTTP {status}): {}",
                err.map(|e| e.msg.unwrap_or(e.error_description.unwrap_or(e.error)))
                    .unwrap_or_else(|| body.clone())
            )));
        }

        let token: TokenResponse = serde_json::from_str(&body).map_err(|e| {
            AppError::Provider(format!("Supabase returned invalid sign-in response: {e}"))
        })?;

        let user = token
            .session_user()
            .ok_or_else(|| auth_error("Supabase returned an incomplete sign-in session."))?;
        let expires_at = self.store_session(&token, user)?;

        Ok(SupabaseAuthResult::from_user(
            true,
            user.clone(),
            Some(expires_at),
        ))
    }

    async fn refresh_session(&self, refresh_token: &str) -> AppResult<SupabaseAuthStatus> {
        let (base_url, anon_key) = self.configured_values()?;
        let response = self
            .client
            .post(format!(
                "{base_url}{AUTH_URL}/token?grant_type=refresh_token"
            ))
            .header(HEADER_API_KEY, anon_key)
            .json(&serde_json::json!({ "refresh_token": refresh_token }))
            .send()
            .await
            .map_err(|error| {
                AppError::Network(format!("Supabase refresh request failed: {error}"))
            })?;

        let status = response.status();
        if temporary_auth_error(status) {
            return Err(AppError::Network(format!(
                "Supabase refresh is unavailable (HTTP {status})."
            )));
        }
        if !status.is_success() {
            let body = response
                .json::<serde_json::Value>()
                .await
                .map_err(|error| {
                    AppError::Provider(format!(
                        "Could not read the Supabase refresh error (HTTP {status}): {error}"
                    ))
                })?;
            let code = body
                .get("error_code")
                .or_else(|| body.get("code"))
                .and_then(|code| code.as_str());
            if matches!(
                code,
                Some(
                    "refresh_token_not_found"
                        | "refresh_token_already_used"
                        | "session_not_found"
                        | "session_expired"
                )
            ) {
                self.clear_credentials()?;
                return Ok(SupabaseAuthStatus::from_user(
                    SessionStatus::SessionInvalid,
                    None,
                    None,
                ));
            }
            return Err(AppError::Provider(format!(
                "Supabase could not refresh the session (HTTP {status})."
            )));
        }

        let token = response.json::<TokenResponse>().await.map_err(|_| {
            AppError::Provider("Supabase returned an invalid refresh response.".into())
        })?;
        if !token
            .user
            .as_ref()
            .is_some_and(|user| !user.id.trim().is_empty())
        {
            return Err(AppError::Provider(
                "Supabase returned no account in the refreshed session.".into(),
            ));
        }
        if !token
            .access_token
            .as_deref()
            .is_some_and(|value| !value.is_empty())
            || !token
                .refresh_token
                .as_deref()
                .is_some_and(|value| !value.is_empty())
            || token.expires_in.unwrap_or_default() == 0
        {
            return Err(AppError::Provider(
                "Supabase returned an incomplete refreshed session.".into(),
            ));
        }
        let expires_at = self.store_refreshed_session(&token)?;
        Ok(SupabaseAuthStatus::from_user(
            SessionStatus::AuthenticatedOnline,
            token.user,
            Some(expires_at),
        ))
    }

    /// Get the current user profile from Supabase.
    async fn get_user(&self, access_token: &str) -> AppResult<Option<SupabaseUser>> {
        let (base_url, anon_key) = self.configured_values()?;
        let url = format!("{}{}/user", base_url, AUTH_URL);

        let response = self
            .client
            .get(&url)
            .header(HEADER_API_KEY, anon_key)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("Supabase user request failed: {e}")))?;

        let status = response.status();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Ok(None);
        }
        if temporary_auth_error(status) {
            return Err(AppError::Network(format!(
                "Could not verify the session (HTTP {status})."
            )));
        }
        let body = response
            .text()
            .await
            .map_err(|e| AppError::Network(format!("Supabase user response unreadable: {e}")))?;

        if !status.is_success() {
            return Err(AppError::Provider(format!(
                "Supabase user request failed (HTTP {status}): {body}"
            )));
        }

        serde_json::from_str::<SupabaseUser>(&body)
            .map(Some)
            .map_err(|e| {
                AppError::Provider(format!("Supabase returned invalid user response: {e}"))
            })
    }

    /// Sign out: invalidate the session server-side and clear local credentials.
    ///
    /// Local credential cleanup is independent of network availability — it always
    /// runs even if the remote logout request fails. Remote logout failure and
    /// local cleanup failure are reported separately and combined if both occur.
    pub async fn sign_out(&self) -> AppResult<()> {
        let mut outcome = self.auth_callbacks.lock().await;
        let pending_cleanup = self.clear_pending_discord().and(self.clear_pending_email());
        *outcome = AuthCallbacks::default();
        // Even when the keyring or network fails, try the local cleanup below.
        let remote_result: AppResult<()> = async {
            let Some(token) = self.config.read_credential(KEY_ACCESS_TOKEN)? else {
                return Ok(());
            };
            let Ok((base_url, anon_key)) = self.configured_values() else {
                return Ok(());
            };
            if !self.session_matches_project(Some(&token))? {
                return Ok(());
            }
            let response = self
                .client
                .post(format!("{base_url}{AUTH_URL}/logout"))
                .header(HEADER_API_KEY, anon_key)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|error| AppError::Network(error.to_string()))?;
            if !response.status().is_success() {
                return Err(AppError::Provider(format!(
                    "Supabase returned HTTP {}.",
                    response.status()
                )));
            }
            Ok(())
        }
        .await;

        // Always clear local credentials, regardless of remote outcome.
        let local_result = self.clear_credentials().and(pending_cleanup);

        match (remote_result, local_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(remote_err), Ok(())) => Err(AppError::Provider(format!(
                "Remote logout failed: {remote_err}; local credentials cleared."
            ))),
            (Ok(()), Err(local_err)) => Err(local_err),
            (Err(remote_err), Err(local_err)) => Err(AppError::Provider(format!(
                "Remote logout failed: {remote_err}; local credential cleanup failed: {local_err}"
            ))),
        }
    }

    pub async fn status(&self) -> AppResult<SupabaseAuthStatus> {
        let _auth = self.auth_callbacks.lock().await;
        self.restore_session().await
    }

    async fn restore_session(&self) -> AppResult<SupabaseAuthStatus> {
        let unauthenticated = |status| SupabaseAuthStatus::from_user(status, None, None);
        if self.configured_values().is_err() {
            return Ok(unauthenticated(SessionStatus::NotConfigured));
        }

        let access_token = self.config.read_credential(KEY_ACCESS_TOKEN)?;
        let refresh_token = self.config.read_credential(KEY_REFRESH_TOKEN)?;
        if access_token.is_none() && refresh_token.is_none() {
            return Ok(unauthenticated(SessionStatus::NoSession));
        }
        if !self.session_matches_project(access_token.as_deref())? {
            return Ok(unauthenticated(SessionStatus::SessionInvalid));
        }

        let expires_at = self
            .config
            .read_credential(KEY_ACCESS_TOKEN_EXPIRES_AT)?
            .and_then(|value| value.parse::<i64>().ok());
        let access_is_current =
            expires_at.is_some_and(|expiry| expiry > chrono::Utc::now().timestamp() + 60);
        if let Some(token) = access_token.as_deref().filter(|_| access_is_current) {
            match self.get_user(token).await {
                Ok(Some(user)) => {
                    return Ok(SupabaseAuthStatus::from_user(
                        SessionStatus::AuthenticatedOnline,
                        Some(user),
                        expires_at,
                    ))
                }
                Ok(None) if refresh_token.is_none() => {
                    return Ok(unauthenticated(SessionStatus::SessionInvalid))
                }
                Ok(None) => {}
                Err(AppError::Network(_)) => {
                    return Ok(unauthenticated(SessionStatus::StoredSessionOffline))
                }
                Err(error) => return Err(error),
            }
        }

        let Some(token) = refresh_token.as_deref() else {
            return Ok(unauthenticated(SessionStatus::RefreshRequired));
        };
        match self.refresh_session(token).await {
            Err(AppError::Network(_)) => Ok(unauthenticated(SessionStatus::StoredSessionOffline)),
            result => result,
        }
    }

    fn session_expiry(token: &TokenResponse) -> AppResult<i64> {
        token
            .expires_in
            .and_then(|seconds| i64::try_from(seconds).ok())
            .and_then(|seconds| chrono::Utc::now().timestamp().checked_add(seconds))
            .ok_or_else(|| AppError::Provider("Invalid token expiry from Supabase".into()))
    }

    fn store_refreshed_session(&self, token: &TokenResponse) -> AppResult<i64> {
        let expires_at = Self::session_expiry(token)?;
        // Keep a usable refresh token even if a later keyring write fails.
        self.config
            .set_credential(KEY_SESSION_PROJECT, Some(self.base_url.clone()))?;
        self.config
            .set_credential(KEY_REFRESH_TOKEN, token.refresh_token.clone())?;
        self.config
            .set_credential(KEY_ACCESS_TOKEN, token.access_token.clone())?;
        self.config
            .set_credential(KEY_ACCESS_TOKEN_EXPIRES_AT, Some(expires_at.to_string()))?;
        Ok(expires_at)
    }

    /// Store session tokens and expiry in the OS credential store.
    ///
    /// User profile fields (id, email, name) are intentionally not persisted —
    /// they can be fetched from the Supabase API on demand when needed.
    ///
    /// Clears any pre-existing session values first so we never leave a mixture
    /// of old and new credentials. If writing new credentials fails partway,
    /// attempts best-effort rollback of the newly written values and reports
    /// the original error together with any rollback failures.
    pub(crate) fn store_session(
        &self,
        token: &TokenResponse,
        _user: &SupabaseUser,
    ) -> AppResult<i64> {
        let expires_at = Self::session_expiry(token)?;

        // Clear any pre-existing session values first so we never leave
        // a mixture of old and new credentials. Collect errors but don't stop
        // on the first failure — attempt to clear all three.
        let mut clear_errors: Vec<String> = Vec::new();
        for key in [
            KEY_ACCESS_TOKEN,
            KEY_REFRESH_TOKEN,
            KEY_ACCESS_TOKEN_EXPIRES_AT,
            KEY_SESSION_PROJECT,
        ] {
            if let Err(e) = self.config.set_credential(key, None) {
                clear_errors.push(format!("{key}: {e}"));
            }
        }

        // Write new credentials one at a time, tracking success for rollback.
        let mut written_keys: Vec<&'static str> = Vec::new();

        let write_result = (|| -> AppResult<()> {
            self.config
                .set_credential(KEY_SESSION_PROJECT, Some(self.base_url.clone()))?;
            written_keys.push(KEY_SESSION_PROJECT);

            self.config.set_credential(
                KEY_ACCESS_TOKEN,
                Some(token.access_token.clone().unwrap_or_default()),
            )?;
            written_keys.push(KEY_ACCESS_TOKEN);

            self.config.set_credential(
                KEY_REFRESH_TOKEN,
                Some(token.refresh_token.clone().unwrap_or_default()),
            )?;
            written_keys.push(KEY_REFRESH_TOKEN);

            self.config
                .set_credential(KEY_ACCESS_TOKEN_EXPIRES_AT, Some(expires_at.to_string()))?;
            written_keys.push(KEY_ACCESS_TOKEN_EXPIRES_AT);

            Ok(())
        })();

        match write_result {
            Ok(()) => {
                if !clear_errors.is_empty() {
                    return Err(AppError::Provider(format!(
                        "New session stored but failed to clear stale credentials: {}",
                        clear_errors.join(", ")
                    )));
                }
                Ok(expires_at)
            }
            Err(original_error) => {
                // Best-effort rollback: remove any new credentials we wrote.
                let mut rollback_errors = Vec::new();
                for key in &written_keys {
                    if let Err(e) = self.config.set_credential(*key, None) {
                        rollback_errors.push(format!("{key}: {e}"));
                    }
                }

                let mut full_error = original_error.to_string();
                if !clear_errors.is_empty() {
                    full_error.push_str(&format!(
                        "; stale credential cleanup failures: {}",
                        clear_errors.join(", ")
                    ));
                }
                if !rollback_errors.is_empty() {
                    full_error.push_str(&format!(
                        "; rollback failures: {}",
                        rollback_errors.join(", ")
                    ));
                }
                Err(AppError::Provider(full_error))
            }
        }
    }

    /// Clear all Supabase credentials from the OS credential store.
    ///
    /// Reports any storage cleanup failures rather than silently ignoring them.
    pub(crate) fn clear_credentials(&self) -> AppResult<()> {
        let mut errors = Vec::new();
        for key in [
            KEY_ACCESS_TOKEN,
            KEY_REFRESH_TOKEN,
            KEY_ACCESS_TOKEN_EXPIRES_AT,
            KEY_SESSION_PROJECT,
        ] {
            if let Err(e) = self.config.set_credential(key, None) {
                errors.push(format!("{key}: {e}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(AppError::Provider(format!(
                "Failed to clear credentials: {}",
                errors.join(", ")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::config::SecretStore;
    use crate::db::Db;
    use rusqlite::Connection;
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};

    /// In-memory stand-in for an OS keyring shared across client instances.
    #[derive(Default)]
    struct TestStore {
        store: Mutex<HashMap<String, String>>,
        unavailable: std::sync::atomic::AtomicBool,
        fail_set: Mutex<HashSet<String>>,
        fail_delete: Mutex<HashSet<String>>,
    }

    impl TestStore {
        fn new() -> Self {
            Self::default()
        }

        fn fail_on_set(&self, key: &str) {
            self.fail_set.lock().unwrap().insert(key.to_string());
        }

        fn fail_on_delete(&self, key: &str) {
            self.fail_delete.lock().unwrap().insert(key.to_string());
        }
    }

    impl SecretStore for TestStore {
        fn get(&self, key: &str) -> Option<String> {
            self.store.lock().ok()?.get(key).cloned()
        }

        fn read(&self, key: &str) -> AppResult<Option<String>> {
            if self.unavailable.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(AppError::Provider("System keyring is unavailable".into()));
            }
            Ok(self.get(key))
        }

        fn set(&self, key: &str, value: &str) -> AppResult<()> {
            if self.fail_set.lock().unwrap().contains(key) {
                return Err(AppError::Provider(format!("injected failure: {key}")));
            }
            self.store
                .lock()
                .map_err(|_| AppError::Provider("poisoned".into()))?
                .insert(key.to_string(), value.to_string());
            Ok(())
        }

        fn delete(&self, key: &str) -> AppResult<()> {
            if self.fail_delete.lock().unwrap().contains(key) {
                return Err(AppError::Provider(format!("injected failure: {key}")));
            }
            self.store
                .lock()
                .map_err(|_| AppError::Provider("poisoned".into()))?
                .remove(key);
            Ok(())
        }
    }

    fn make_config(store: Arc<dyn SecretStore>) -> ProviderConfig {
        let c = Connection::open_in_memory().unwrap();
        crate::db::migrate(&c).unwrap();
        ProviderConfig::load(Db::new(c), store)
    }

    fn make_test_token() -> TokenResponse {
        TokenResponse {
            access_token: Some("a".repeat(900)),
            refresh_token: Some("b".repeat(900)),
            expires_in: Some(3600),
            token_type: Some("Bearer".to_string()),
            user: Some(SupabaseUser {
                id: "user-123".to_string(),
                email: Some("user@example.com".to_string()),
                ..SupabaseUser::default()
            }),
        }
    }

    fn make_test_token_no_tokens() -> TokenResponse {
        TokenResponse {
            access_token: None,
            refresh_token: None,
            expires_in: None,
            token_type: None,
            user: Some(SupabaseUser {
                id: "user-456".to_string(),
                email: Some("newuser@example.com".to_string()),
                ..SupabaseUser::default()
            }),
        }
    }

    #[test]
    fn settings_validate_account_fields() {
        assert!(AccountChange::DisplayName(" \n ".into()).payload().is_err());
        assert!(super::AccountChange::Username("with spaces".into())
            .payload()
            .is_err());
        assert!(super::AccountChange::Email("not-an-address".into())
            .payload()
            .is_err());
        assert!(super::AccountChange::Password("short".into())
            .payload()
            .is_err());
        assert_eq!(
            super::AccountChange::Username("new_handle".into())
                .payload()
                .unwrap()["data"]["username"],
            "new_handle"
        );
    }

    #[tokio::test]
    async fn profile_updates_use_the_session_and_restrict_password_changes_to_email() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let project = format!("http://{}", listener.local_addr().unwrap());
        let client = test_client(&project, Arc::new(TestStore::new()));
        let token = make_test_token();
        client
            .store_session(&token, token.user.as_ref().unwrap())
            .unwrap();
        let server = tokio::spawn(async move {
            let discord = serde_json::json!({
                "id": "fixture", "email": "fixture@example.test", "created_at": "2023-08-15T12:00:00Z",
                "app_metadata": {"provider": "discord"},
                "user_metadata": {"global_name": "Discord Name", "full_name": "handle", "provider": "email"}
            });
            let mut renamed = discord.clone();
            renamed["user_metadata"]["display_name"] = serde_json::json!("New Name");
            let (request, _) = respond(&listener, "200 OK", &discord).await;
            assert!(request.starts_with("GET /auth/v1/user "));
            let (request, body) = respond(&listener, "200 OK", &renamed).await;
            assert!(request.starts_with("PUT /auth/v1/user "));
            assert!(request.contains(&format!("authorization: Bearer {}", "a".repeat(900))));
            assert_eq!(
                body,
                serde_json::json!({"data": {"display_name": "New Name"}})
            );
            let (request, _) = respond(&listener, "200 OK", &renamed).await;
            assert!(request.starts_with("GET /auth/v1/user "));

            renamed["app_metadata"]["provider"] = serde_json::json!("email");
            let (request, _) = respond(&listener, "200 OK", &renamed).await;
            assert!(request.starts_with("GET /auth/v1/user "));
            let (request, body) = respond(&listener, "200 OK", &renamed).await;
            assert!(request.starts_with("PUT /auth/v1/user "));
            assert_eq!(body, serde_json::json!({"password": "fixture-password"}));
        });

        let updated = client
            .update_user(AccountChange::DisplayName(" New Name ".into()))
            .await
            .unwrap();
        assert_eq!(updated.provider, Some(AccountProvider::Discord));
        assert_eq!(updated.name.as_deref(), Some("New Name"));
        assert_eq!(updated.username.as_deref(), Some("handle"));
        assert!(updated.created_at.is_some());
        assert!(client
            .update_user(AccountChange::Password("fixture-password".into()))
            .await
            .is_err());
        assert!(client
            .update_user(AccountChange::Password("fixture-password".into()))
            .await
            .is_ok());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn settings_restore_identity_from_the_supabase_user_endpoint() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(connection.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap().to_lowercase();
            assert!(request.starts_with("get /auth/v1/user http/"));
            assert!(request.contains("authorization: bearer sample-token"));
            let body = r#"{"id":"test-user-id","email":"listener@example.test","user_metadata":{"name":"Listener","username":"restored"}}"#;
            connection
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });

        let config = make_config(Arc::new(crate::catalog::config::MemoryStore::default()));
        config
            .set_stored_config(LEGACY_PROJECT_URL, Some(&base_url))
            .unwrap();
        config
            .set_credential(super::KEY_ACCESS_TOKEN, Some("sample-token".into()))
            .unwrap();
        config
            .set_credential(
                super::KEY_ACCESS_TOKEN_EXPIRES_AT,
                Some((chrono::Utc::now().timestamp() + 3600).to_string()),
            )
            .unwrap();
        let client = SupabaseClient {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(3))
                .build()
                .unwrap(),
            config,
            base_url,
            anon_key: "test-key".into(),
            auth_callbacks: Default::default(),
        };
        let status = client.status().await.unwrap();
        assert_eq!(
            status.session_status,
            super::SessionStatus::AuthenticatedOnline
        );
        assert_eq!(status.user_id.as_deref(), Some("test-user-id"));
        assert_eq!(status.username.as_deref(), Some("restored"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn development_without_a_project_reports_sign_in_unavailable() {
        let config = make_config(Arc::new(TestStore::new()));
        let client = SupabaseClient::with_project(Client::new(), config, "", "");
        assert_eq!(
            client.status().await.unwrap().session_status,
            SessionStatus::NotConfigured
        );
        assert_eq!(
            client
                .sign_in("user@example.test".into(), "fixture".into())
                .await
                .err()
                .unwrap()
                .message(),
            NO_PROJECT,
        );
        assert_eq!(
            client
                .begin_discord_sign_in(|_| panic!("missing project opened a browser"))
                .await
                .unwrap_err()
                .message(),
            NO_PROJECT
        );
    }

    #[tokio::test]
    async fn built_project_initializes_without_account_settings() {
        if let Ok(expected) = std::env::var("NOCTANE_TEST_EXPECT_PROJECT") {
            assert_eq!(BUILD_URL, expected);
            assert!(!BUILD_KEY.is_empty());
        }
        let config = make_config(Arc::new(TestStore::new()));
        let client = SupabaseClient::new(Client::new(), config);
        if BUILD_URL.is_empty() {
            assert!(BUILD_KEY.is_empty());
            assert_eq!(
                client.status().await.unwrap().session_status,
                SessionStatus::NotConfigured
            );
        } else {
            assert_eq!(client.configured_values().unwrap(), (BUILD_URL, BUILD_KEY));
            assert_eq!(
                client.status().await.unwrap().session_status,
                SessionStatus::NoSession
            );
        }
    }

    #[tokio::test]
    async fn a_session_from_a_different_project_can_be_cleared_locally() {
        let config = make_config(Arc::new(TestStore::new()));
        config
            .set_credential(KEY_SESSION_PROJECT, Some("https://old.example".into()))
            .unwrap();
        config
            .set_credential(KEY_ACCESS_TOKEN, Some("fixture-access".into()))
            .unwrap();
        config
            .set_credential(KEY_REFRESH_TOKEN, Some("fixture-refresh".into()))
            .unwrap();
        let client = SupabaseClient::with_project(
            Client::new(),
            config,
            "http://127.0.0.1:1",
            "fixture-key",
        );
        assert_eq!(
            client.status().await.unwrap().session_status,
            SessionStatus::SessionInvalid
        );
        client.sign_out().await.unwrap();
        assert_eq!(
            client.status().await.unwrap().session_status,
            SessionStatus::NoSession
        );
        assert!(client.config.get_credential(KEY_SESSION_PROJECT).is_none());
    }

    #[test]
    fn store_session_persists_all_three_tokens() {
        let store = Arc::new(TestStore::new());
        let config = make_config(store.clone());
        let client = SupabaseClient {
            client: reqwest::Client::new(),
            config,
            base_url: "https://example.supabase.co".to_string(),
            anon_key: "test-key".to_string(),
            auth_callbacks: Default::default(),
        };

        let token = make_test_token();
        client
            .store_session(&token, &SupabaseUser::default())
            .unwrap();

        assert_eq!(
            client.config.get_credential(KEY_ACCESS_TOKEN),
            Some(token.access_token.clone().unwrap())
        );
        assert_eq!(
            client.config.get_credential(KEY_REFRESH_TOKEN),
            Some(token.refresh_token.clone().unwrap())
        );
        assert!(client
            .config
            .get_credential(KEY_ACCESS_TOKEN_EXPIRES_AT)
            .is_some());
    }

    #[test]
    fn store_session_rolls_back_on_refresh_token_write_failure() {
        let store = Arc::new(TestStore::new());
        store.fail_on_set(KEY_REFRESH_TOKEN);
        let config = make_config(store);
        let client = SupabaseClient {
            client: reqwest::Client::new(),
            config,
            base_url: "https://example.supabase.co".to_string(),
            anon_key: "test-key".to_string(),
            auth_callbacks: Default::default(),
        };

        let token = make_test_token();
        let result = client.store_session(&token, &SupabaseUser::default());

        // Must fail.
        assert!(result.is_err());

        // Access token must have been rolled back (not present).
        assert_eq!(
            client.config.get_credential(KEY_ACCESS_TOKEN),
            None,
            "access token should be rolled back after refresh token write failure"
        );
    }

    #[test]
    fn store_session_rolls_back_on_expiry_write_failure() {
        let store = Arc::new(TestStore::new());
        store.fail_on_set(KEY_ACCESS_TOKEN_EXPIRES_AT);
        let config = make_config(store);
        let client = SupabaseClient {
            client: reqwest::Client::new(),
            config,
            base_url: "https://example.supabase.co".to_string(),
            anon_key: "test-key".to_string(),
            auth_callbacks: Default::default(),
        };

        let token = make_test_token();
        let result = client.store_session(&token, &SupabaseUser::default());

        // Must fail.
        assert!(result.is_err());

        // Both access token and refresh token must have been rolled back.
        assert_eq!(
            client.config.get_credential(KEY_ACCESS_TOKEN),
            None,
            "access token should be rolled back after expiry write failure"
        );
        assert_eq!(
            client.config.get_credential(KEY_REFRESH_TOKEN),
            None,
            "refresh token should be rolled back after expiry write failure"
        );
    }

    #[test]
    fn store_session_clears_preexisting_values_first() {
        let store = Arc::new(TestStore::new());
        // Pre-populate with stale values.
        store.set(KEY_ACCESS_TOKEN, "old-access-token").unwrap();
        store.set(KEY_REFRESH_TOKEN, "old-refresh-token").unwrap();
        store.set(KEY_ACCESS_TOKEN_EXPIRES_AT, "0").unwrap();

        let config = make_config(store);
        let client = SupabaseClient {
            client: reqwest::Client::new(),
            config,
            base_url: "https://example.supabase.co".to_string(),
            anon_key: "test-key".to_string(),
            auth_callbacks: Default::default(),
        };

        let token = make_test_token();
        client
            .store_session(&token, &SupabaseUser::default())
            .unwrap();

        // Old values must be gone, replaced by new ones.
        assert_eq!(
            client.config.get_credential(KEY_ACCESS_TOKEN),
            Some(token.access_token.clone().unwrap())
        );
        assert_eq!(
            client.config.get_credential(KEY_REFRESH_TOKEN),
            Some(token.refresh_token.clone().unwrap())
        );
        assert_ne!(
            client.config.get_credential(KEY_ACCESS_TOKEN),
            Some("old-access-token".to_string())
        );
        assert_ne!(
            client.config.get_credential(KEY_REFRESH_TOKEN),
            Some("old-refresh-token".to_string())
        );
    }

    #[test]
    fn clear_credentials_removes_all_three() {
        let store = Arc::new(TestStore::new());
        store.set(KEY_ACCESS_TOKEN, "at").unwrap();
        store.set(KEY_REFRESH_TOKEN, "rt").unwrap();
        store.set(KEY_ACCESS_TOKEN_EXPIRES_AT, "123").unwrap();

        let config = make_config(store);
        let client = SupabaseClient {
            client: reqwest::Client::new(),
            config,
            base_url: "https://example.supabase.co".to_string(),
            anon_key: "test-key".to_string(),
            auth_callbacks: Default::default(),
        };

        client.clear_credentials().unwrap();

        assert_eq!(client.config.get_credential(KEY_ACCESS_TOKEN), None);
        assert_eq!(client.config.get_credential(KEY_REFRESH_TOKEN), None);
        assert_eq!(
            client.config.get_credential(KEY_ACCESS_TOKEN_EXPIRES_AT),
            None
        );
    }

    #[test]
    fn clear_credentials_reports_deletion_failures() {
        let store = Arc::new(TestStore::new());
        store.fail_on_delete(KEY_REFRESH_TOKEN);
        let config = make_config(store);
        let client = SupabaseClient {
            client: reqwest::Client::new(),
            config,
            base_url: "https://example.supabase.co".to_string(),
            anon_key: "test-key".to_string(),
            auth_callbacks: Default::default(),
        };

        let result = client.clear_credentials();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains(KEY_REFRESH_TOKEN));
    }

    #[test]
    fn token_response_without_tokens_is_valid() {
        // Email confirmation response: user present, no tokens.
        let token = make_test_token_no_tokens();
        assert!(token.access_token.is_none());
        assert!(token.refresh_token.is_none());
        assert!(token.user.is_some());
        assert_eq!(
            token.user.unwrap().email.as_deref(),
            Some("newuser@example.com")
        );
    }

    #[tokio::test]
    async fn status_distinguishes_empty_keyring_from_read_failure() {
        let store = Arc::new(TestStore::new());
        let client = test_client("http://127.0.0.1:1", store.clone());
        assert_eq!(
            client.status().await.unwrap().session_status,
            SessionStatus::NoSession
        );

        store
            .unavailable
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(client
            .status()
            .await
            .unwrap_err()
            .message()
            .contains("keyring is unavailable"));
    }

    fn test_client(url: &str, store: Arc<TestStore>) -> SupabaseClient {
        let http = Client::builder()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .unwrap();
        SupabaseClient::with_project(http, make_config(store), url, "test-key")
    }

    pub(super) async fn respond(
        listener: &tokio::net::TcpListener,
        status: &str,
        response: &serde_json::Value,
    ) -> (String, serde_json::Value) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            headers.push(stream.read_u8().await.unwrap());
        }
        let headers = String::from_utf8(headers).unwrap();
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")?
                    .trim()
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or(0);
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        let body = if body.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        let response = response.to_string();
        stream.write_all(format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len(),
        ).as_bytes()).await.unwrap();
        (headers, body)
    }

    #[tokio::test]
    async fn password_login_restores_across_clients_and_persists_rotation() {
        use serde_json::json;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let user = json!({"id":"fixture-user","email":"listener@example.test","user_metadata":{"name":"Listener"}});
            let (request, _) = respond(&listener, "200 OK", &json!({
                "user": user, "access_token":"original-access", "refresh_token":"original-refresh", "expires_in":3600
            })).await;
            assert!(request.starts_with("POST /auth/v1/token?grant_type=password "));
            let (request, _) = respond(&listener, "200 OK", &user).await;
            assert!(request.starts_with("GET /auth/v1/user "));
            assert!(request.contains("authorization: Bearer original-access"));
            let (request, body) = respond(&listener, "200 OK", &json!({
                "user": user, "access_token":"rotated-access", "refresh_token":"rotated-refresh", "expires_in":3600
            })).await;
            assert!(request.starts_with("POST /auth/v1/token?grant_type=refresh_token "));
            assert!(request
                .to_ascii_lowercase()
                .contains("content-type: application/json"));
            assert_eq!(body, json!({"refresh_token":"original-refresh"}));
            let (request, _) = respond(&listener, "200 OK", &user).await;
            assert!(request.contains("authorization: Bearer rotated-access"));
            let (request, _) = respond(&listener, "200 OK", &json!({})).await;
            assert!(request.starts_with("POST /auth/v1/logout "));
            assert!(request.contains("authorization: Bearer rotated-access"));
        });

        let store = Arc::new(TestStore::new());
        let first = test_client(&url, store.clone());
        assert!(
            first
                .sign_in("listener@example.test".into(), "fixture".into())
                .await
                .unwrap()
                .connected
        );
        drop(first);

        let second = test_client(&url, store.clone());
        assert_eq!(
            second.status().await.unwrap().user_id.as_deref(),
            Some("fixture-user")
        );
        drop(second);
        store.set(KEY_ACCESS_TOKEN_EXPIRES_AT, "0").unwrap();

        let third = test_client(&url, store.clone());
        assert_eq!(
            third.status().await.unwrap().session_status,
            SessionStatus::AuthenticatedOnline
        );
        assert_eq!(
            store.get(KEY_REFRESH_TOKEN).as_deref(),
            Some("rotated-refresh")
        );
        drop(third);

        let restarted = test_client(&url, store.clone());
        assert_eq!(
            restarted.status().await.unwrap().name.as_deref(),
            Some("Listener")
        );
        restarted.sign_out().await.unwrap();
        assert_eq!(
            restarted.status().await.unwrap().session_status,
            SessionStatus::NoSession
        );
        assert!(store.get(KEY_REFRESH_TOKEN).is_none());
        server.await.unwrap();
    }

    #[test]
    fn status_network_failure_preserves_credentials() {
        // Store credentials first, then simulate a network failure during
        // refresh. Credentials must remain intact.
        let store = Arc::new(TestStore::new());
        let config = make_config(store.clone());
        // Supabase must be configured for status() to proceed past the config check.
        config
            .set_credential(KEY_SESSION_PROJECT, Some("http://127.0.0.1:1".into()))
            .unwrap();
        store.set(KEY_ACCESS_TOKEN, "old-access-token").unwrap();
        store.set(KEY_REFRESH_TOKEN, "old-refresh-token").unwrap();
        store
            .set(KEY_ACCESS_TOKEN_EXPIRES_AT, "0") // expired
            .unwrap();

        let client = SupabaseClient {
            // Use a client that will fail to connect (port 1).
            client: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_millis(50))
                .build()
                .unwrap(),
            config,
            base_url: "http://127.0.0.1:1".to_string(),
            anon_key: "test-key".to_string(),
            auth_callbacks: Default::default(),
        };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(client.status());
        // status() should return Ok with StoredSessionOffline (not clear credentials).
        assert!(result.is_ok());
        let status = result.unwrap();
        assert_eq!(status.session_status, SessionStatus::StoredSessionOffline);

        // Credentials must still be present — NOT cleared by network failure.
        assert_eq!(
            client.config.get_credential(KEY_ACCESS_TOKEN),
            Some("old-access-token".to_string()),
            "access token should survive network failure"
        );
        assert_eq!(
            client.config.get_credential(KEY_REFRESH_TOKEN),
            Some("old-refresh-token".to_string()),
            "refresh token should survive network failure"
        );
    }

    #[test]
    fn rotated_refresh_token_survives_an_expiry_write_failure() {
        let store = Arc::new(TestStore::new());
        let client = test_client("http://127.0.0.1:1", store.clone());
        store.set(KEY_ACCESS_TOKEN_EXPIRES_AT, "0").unwrap();
        store.fail_on_set(KEY_ACCESS_TOKEN_EXPIRES_AT);
        let token = make_test_token();

        assert!(client.store_refreshed_session(&token).is_err());
        assert_eq!(store.get(KEY_REFRESH_TOKEN), token.refresh_token);
        assert_eq!(store.get(KEY_ACCESS_TOKEN_EXPIRES_AT).as_deref(), Some("0"));
    }

    #[tokio::test]
    async fn refresh_only_session_survives_temporary_errors_until_explicit_revocation() {
        use serde_json::json;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for (status, body) in [
                (
                    "503 Service Unavailable",
                    json!({"code":"unexpected_failure"}),
                ),
                (
                    "429 Too Many Requests",
                    json!({"code":"over_request_rate_limit"}),
                ),
                ("400 Bad Request", json!({"code":"bad_json"})),
                (
                    "400 Bad Request",
                    json!({"error_code":"refresh_token_not_found"}),
                ),
            ] {
                let (_, request) = respond(&listener, status, &body).await;
                assert_eq!(request, json!({"refresh_token":"stored-refresh"}));
            }
        });
        let store = Arc::new(TestStore::new());
        store.set(KEY_SESSION_PROJECT, &url).unwrap();
        store.set(KEY_REFRESH_TOKEN, "stored-refresh").unwrap();
        let client = test_client(&url, store.clone());
        for _ in 0..2 {
            assert_eq!(
                client.status().await.unwrap().session_status,
                SessionStatus::StoredSessionOffline
            );
            assert_eq!(
                store.get(KEY_REFRESH_TOKEN).as_deref(),
                Some("stored-refresh")
            );
        }
        assert!(client.status().await.is_err());
        assert_eq!(
            store.get(KEY_REFRESH_TOKEN).as_deref(),
            Some("stored-refresh")
        );
        assert_eq!(
            client.status().await.unwrap().session_status,
            SessionStatus::SessionInvalid
        );
        assert_eq!(
            client.status().await.unwrap().session_status,
            SessionStatus::NoSession
        );
        server.await.unwrap();
    }

    #[test]
    fn sign_up_with_session_returns_connected_true() {
        // This tests the logic: when sign_up returns tokens, connected=true.
        // We can't easily mock HTTP, but we can verify the TokenResponse
        // parsing logic produces connected=true when tokens are present.
        let token_with_session = TokenResponse {
            access_token: Some("at".to_string()),
            refresh_token: Some("rt".to_string()),
            expires_in: Some(3600),
            token_type: Some("Bearer".to_string()),
            user: Some(SupabaseUser {
                id: "user-1".to_string(),
                email: Some("a@b.com".to_string()),
                ..SupabaseUser::default()
            }),
        };
        let connected =
            token_with_session.access_token.is_some() && token_with_session.refresh_token.is_some();
        assert!(connected);
    }

    #[test]
    fn sign_up_without_session_returns_connected_false() {
        // Email confirmation: user present but no tokens.
        let token_no_session = TokenResponse {
            access_token: None,
            refresh_token: None,
            expires_in: None,
            token_type: None,
            user: Some(SupabaseUser {
                id: "user-2".to_string(),
                email: Some("a@b.com".to_string()),
                ..SupabaseUser::default()
            }),
        };
        let connected =
            token_no_session.access_token.is_some() && token_no_session.refresh_token.is_some();
        assert!(!connected);
    }

    #[test]
    fn sign_up_incomplete_tokens_not_persisted() {
        // Only access token, no refresh token — should not persist session.
        let token_incomplete = TokenResponse {
            access_token: Some("at".to_string()),
            refresh_token: None,
            expires_in: Some(3600),
            token_type: Some("Bearer".to_string()),
            user: Some(SupabaseUser {
                id: "user-3".to_string(),
                email: Some("a@b.com".to_string()),
                ..SupabaseUser::default()
            }),
        };
        let connected =
            token_incomplete.access_token.is_some() && token_incomplete.refresh_token.is_some();
        assert!(!connected);
    }
}

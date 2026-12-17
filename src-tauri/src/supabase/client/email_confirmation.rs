use reqwest::Url;
use serde::{Deserialize, Serialize};

use super::{
    auth_error, random_token, temporary_auth_error, valid_auth_code, PkceError, SessionStatus,
    SupabaseAuthStatus, SupabaseClient, CALLBACK,
};
use crate::error::{AppError, AppResult};

pub(super) const PENDING_KEY: &str = "supabase.email_pending";
const ATTEMPT_SECONDS: i64 = 24 * 60 * 60;
const EXPIRED_LINK: &str =
    "This confirmation link expired or was already used. Try signing in with your password.";

#[derive(Deserialize, Serialize)]
pub(super) struct PendingEmailConfirmation {
    pub(super) verifier: String,
    email: String,
    project: String,
    expires_at: i64,
}

fn is_email_link_error(value: &str) -> bool {
    matches!(value, "otp_expired" | "otp_disabled")
}

fn parse_email_code(url: &Url) -> AppResult<String> {
    let pairs = url.query_pairs().collect::<Vec<_>>();
    if let [(key, code)] = pairs.as_slice() {
        if key == "code" && url.fragment().is_none() && valid_auth_code(code) {
            return Ok(code.to_string());
        }
    }
    // Supabase can put errors in the query, the fragment, or both.
    let fragment = url.fragment().unwrap_or_default().split('&');
    if pairs
        .iter()
        .any(|(key, value)| key == "error_code" && is_email_link_error(value))
        || fragment.clone().any(|part| {
            part.strip_prefix("error_code=")
                .is_some_and(is_email_link_error)
        })
    {
        return Err(auth_error(EXPIRED_LINK));
    }
    if pairs
        .iter()
        .any(|(key, _)| key == "error" || key == "error_code")
        || fragment
            .clone()
            .any(|part| part.starts_with("error=") || part.starts_with("error_code="))
    {
        return Err(auth_error("Supabase could not confirm this link. Try signing in or request a new confirmation email."));
    }
    Err(auth_error(
        "Noctane received an invalid email confirmation link.",
    ))
}

impl SupabaseClient {
    pub(super) fn prepare_email_confirmation(
        &self,
        email: &str,
    ) -> AppResult<PendingEmailConfirmation> {
        let pending = PendingEmailConfirmation {
            verifier: random_token()?,
            email: email.to_owned(),
            project: self.base_url.clone(),
            expires_at: chrono::Utc::now().timestamp() + ATTEMPT_SECONDS,
        };
        let value = serde_json::to_string(&pending)
            .map_err(|_| auth_error("Could not prepare email confirmation."))?;
        self.config.set_credential(PENDING_KEY, Some(value))?;
        Ok(pending)
    }

    pub(super) fn clear_pending_email(&self) -> AppResult<()> {
        self.config.set_credential(PENDING_KEY, None)
    }

    pub async fn receive_auth_callback(&self, url: &Url) -> bool {
        if url.as_str().split(['?', '#']).next() != Some(CALLBACK) {
            return false;
        }
        let fragment = url.fragment().unwrap_or_default();
        if fragment.starts_with("state=") {
            return self.receive_discord_callback(url).await;
        }

        let mut outcomes = self.auth_callbacks.lock().await;
        let pending = self.config.read_credential(PENDING_KEY);
        // GoTrue strips Discord's state from browser errors. Keep the existing
        // Discord behavior when it is the only pending flow and this is not an OTP error.
        let has_code = url.query_pairs().any(|(key, _)| key == "code");
        let email_error = url
            .query_pairs()
            .any(|(key, value)| key == "error_code" && is_email_link_error(&value))
            || fragment.split('&').any(|part| {
                part.strip_prefix("error_code=")
                    .is_some_and(is_email_link_error)
            });
        if !has_code && !email_error && matches!(pending, Ok(None)) {
            drop(outcomes);
            if self.receive_discord_callback(url).await {
                return true;
            }
            outcomes = self.auth_callbacks.lock().await;
        }

        if outcomes.email.as_ref().is_some_and(Result::is_ok) {
            return false;
        }
        outcomes.email = Some(match parse_email_code(url) {
            Ok(code) => self.finish_email_confirmation(&code, pending).await,
            Err(error) => Err(error),
        });
        true
    }

    async fn finish_email_confirmation(
        &self,
        code: &str,
        pending: AppResult<Option<String>>,
    ) -> AppResult<SupabaseAuthStatus> {
        let (project, _) = self.configured_values()?;
        let Some(pending) = pending? else {
            return Err(auth_error("This confirmation link has no pending signup on this device. Try signing in with your password."));
        };
        let pending: PendingEmailConfirmation = serde_json::from_str(&pending).map_err(|_| {
            auth_error(
                "Saved email confirmation details are invalid. Try signing in with your password.",
            )
        })?;
        if pending.project != project || pending.expires_at <= chrono::Utc::now().timestamp() {
            self.clear_pending_email()?;
            return Err(auth_error(EXPIRED_LINK));
        }
        if self.has_stored_session()? {
            return Err(auth_error(
                "Noctane is already signed in. Your current session is still active.",
            ));
        }

        let token = self.exchange_pkce(code, &pending.verifier).await.map_err(|error| match error {
            PkceError::Network => AppError::Network("Could not reach Supabase to finish confirmation. Check your connection and try signing in with your password.".into()),
            PkceError::Expired => auth_error(EXPIRED_LINK),
            PkceError::Rejected(status) if temporary_auth_error(status) => {
                auth_error("Supabase is temporarily unavailable. Try signing in again in a moment.")
            }
            PkceError::Rejected(_) => auth_error("Supabase rejected this confirmation link. Open the latest link on the device where you signed up, or try signing in with your password."),
            PkceError::InvalidSession => auth_error("Supabase returned an invalid email session. Try signing in with your password."),
        })?;
        let user = token.session_user()
            .filter(|user| user.email.as_deref().is_some_and(|email| email.eq_ignore_ascii_case(&pending.email)))
            .ok_or_else(|| auth_error("Supabase did not return a valid session for this signup. Try signing in with your password."))?;
        // The auth lock serializes callbacks. A successful exchange consumes the
        // code, so remove the verifier before publishing or persisting the session.
        self.clear_pending_email()?;
        let expires_at = self.store_session(&token, user)?;
        Ok(SupabaseAuthStatus::from_user(
            SessionStatus::AuthenticatedOnline,
            Some(user.clone()),
            Some(expires_at),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{pkce_challenge, tests::respond, KEY_REFRESH_TOKEN};
    use super::*;
    use crate::{
        catalog::config::{MemoryStore, ProviderConfig},
        db::Db,
    };
    use serde_json::json;
    use std::{sync::Arc, time::Duration};
    use tokio::net::TcpListener;

    const EMAIL: &str = "listener@example.test";

    fn config() -> ProviderConfig {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn).unwrap();
        ProviderConfig::load(Db::new(conn), Arc::new(MemoryStore::default()))
    }

    fn client(project: &str, config: ProviderConfig) -> SupabaseClient {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        SupabaseClient::with_project(http, config, project, "test-key")
    }

    fn url(suffix: &str) -> Url {
        Url::parse(&format!("{CALLBACK}{suffix}")).unwrap()
    }

    fn user(email: &str) -> serde_json::Value {
        json!({"id": "test-account", "email": email})
    }

    fn tokens(email: &str) -> serde_json::Value {
        json!({"access_token": "fixture-access", "refresh_token": "fixture-refresh",
            "expires_in": 3600, "user": user(email)})
    }

    #[tokio::test]
    async fn signup_sends_exact_redirect_and_confirmation_establishes_a_restorable_session() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let project = format!("http://{}", listener.local_addr().unwrap());
        let registration = client(&project, config());
        let server = tokio::spawn(async move {
            let (request, signup) = respond(&listener, "200 OK", &user(EMAIL)).await;
            let path = request.split_whitespace().nth(1).unwrap();
            let request_url = Url::parse(&format!("http://fixture{path}")).unwrap();
            assert_eq!(request_url.path(), "/auth/v1/signup");
            assert_eq!(
                request_url.query_pairs().collect::<Vec<_>>(),
                vec![("redirect_to".into(), CALLBACK.into())]
            );
            assert_eq!(signup["email"], EMAIL);
            assert_eq!(signup["password"], "FixturePass!");
            assert_eq!(signup["code_challenge_method"], "s256");
            assert!(signup.get("code_verifier").is_none());

            let (request, exchange) = respond(&listener, "200 OK", &tokens(EMAIL)).await;
            assert!(request.starts_with("POST /auth/v1/token?grant_type=pkce "));
            assert_eq!(exchange["auth_code"], "email-code");
            let verifier = exchange["code_verifier"].as_str().unwrap();
            assert_eq!(verifier.len(), 43);
            assert_eq!(signup["code_challenge"], pkce_challenge(verifier));

            let (request, _) = respond(&listener, "200 OK", &user(EMAIL)).await;
            assert!(request.starts_with("GET /auth/v1/user "));
            assert!(request.contains("authorization: Bearer fixture-access"));
        });
        let result = registration
            .sign_up(EMAIL.into(), "FixturePass!".into(), None)
            .await
            .unwrap();
        assert!(!result.connected);
        assert_eq!(result.user_id, "test-account");
        assert!(!registration.has_stored_session().unwrap());

        let reopened = client(&project, registration.config);
        let callback = url("?code=email-code");
        let (first, duplicate) = tokio::join!(
            reopened.receive_auth_callback(&callback),
            reopened.receive_auth_callback(&callback)
        );
        assert_ne!(first, duplicate);
        let progress = reopened.auth_progress().await;
        assert!(progress.session.is_none());
        let email = progress.email_confirmation.unwrap();
        assert!(email.error.is_none());
        assert_eq!(
            email.session.unwrap().session_status,
            SessionStatus::AuthenticatedOnline
        );
        assert!(reopened
            .config
            .read_credential(PENDING_KEY)
            .unwrap()
            .is_none());
        assert_eq!(
            reopened
                .config
                .read_credential(KEY_REFRESH_TOKEN)
                .unwrap()
                .as_deref(),
            Some("fixture-refresh")
        );
        let restarted = client(&project, reopened.config);
        assert_eq!(
            restarted.status().await.unwrap().user_id.as_deref(),
            Some("test-account")
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn browser_errors_and_legacy_links_do_not_consume_email_or_discord_attempts() {
        let client = client("https://example.test", config());
        client.prepare_email_confirmation(EMAIL).unwrap();
        client.begin_discord_sign_in(|_| Ok(())).await.unwrap();
        for suffix in [
            "?error=access_denied&error_code=otp_expired#error=access_denied&error_code=otp_expired&sb=",
            "#error_code=otp_expired&sb=",
            "?error=access_denied",
            "?code=one&code=two",
            "?code=one&error=access_denied",
            "?code=%0A",
            "#access_token=untrusted&refresh_token=untrusted&type=signup",
        ] {
            assert!(client.receive_auth_callback(&url(suffix)).await, "{suffix}");
            let progress = client.auth_progress().await;
            let email = progress.email_confirmation.unwrap();
            assert!(email.error.is_some(), "{suffix}");
            assert!(email.session.is_none());
            assert!(progress.error.is_none());
            assert!(progress.pending_until.is_some());
            assert!(client.config.read_credential(PENDING_KEY).unwrap().is_some());
            assert!(!client.has_stored_session().unwrap());
        }
        let other_host = Url::parse("noctane://other/callback?code=one").unwrap();
        assert!(!client.receive_auth_callback(&other_host).await);
        assert!(
            client
                .receive_auth_callback(&url("?code=one#state=wrong"))
                .await
        );
        let progress = client.auth_progress().await;
        assert!(progress.email_confirmation.is_none());
        assert!(progress.error.unwrap().contains("invalid state"));
        client.sign_out().await.unwrap();
        assert!(client
            .config
            .read_credential(PENDING_KEY)
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn exchange_failures_never_persist_a_session_or_consume_the_pending_signup() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let project = format!("http://{}", listener.local_addr().unwrap());
        let client = client(&project, config());
        client.prepare_email_confirmation(EMAIL).unwrap();
        let server = tokio::spawn(async move {
            respond(
                &listener,
                "404 Not Found",
                &json!({"error_code":"flow_state_not_found"}),
            )
            .await;
            respond(&listener, "200 OK", &tokens("another@example.test")).await;
            respond(&listener, "200 OK", &json!({"user": user(EMAIL)})).await;
        });
        for expected in [
            "expired or was already used",
            "valid session",
            "valid session",
        ] {
            assert!(client.receive_auth_callback(&url("?code=test-code")).await);
            let failure = client.auth_progress().await.email_confirmation.unwrap();
            assert!(failure.error.unwrap().contains(expected));
            assert!(failure.session.is_none());
            assert!(client
                .config
                .read_credential(PENDING_KEY)
                .unwrap()
                .is_some());
            assert!(!client.has_stored_session().unwrap());
        }
        server.await.unwrap();
        assert!(client.receive_auth_callback(&url("?code=offline")).await);
        let failure = client.auth_progress().await.email_confirmation.unwrap();
        assert!(failure.error.unwrap().contains("Could not reach Supabase"));
        assert!(!client.has_stored_session().unwrap());
    }

    #[tokio::test]
    async fn rejected_signup_keeps_the_verifier_for_the_email_already_sent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let project = format!("http://{}", listener.local_addr().unwrap());
        let client = client(&project, config());
        client.prepare_email_confirmation(EMAIL).unwrap();
        let before = client.config.read_credential(PENDING_KEY).unwrap();
        let server = tokio::spawn(async move {
            respond(
                &listener,
                "429 Too Many Requests",
                &json!({"error_code": "over_email_send_rate_limit"}),
            )
            .await;
        });
        assert!(client
            .sign_up(EMAIL.into(), "FixturePass!".into(), None)
            .await
            .is_err());
        assert_eq!(client.config.read_credential(PENDING_KEY).unwrap(), before);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn signup_with_auto_confirmation_still_persists_the_server_session() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let project = format!("http://{}", listener.local_addr().unwrap());
        let client = client(&project, config());
        let server = tokio::spawn(async move {
            respond(&listener, "200 OK", &tokens(EMAIL)).await;
        });
        let result = client
            .sign_up(EMAIL.into(), "FixturePass!".into(), None)
            .await
            .unwrap();
        assert!(result.connected);
        assert!(client.has_stored_session().unwrap());
        assert!(client
            .config
            .read_credential(PENDING_KEY)
            .unwrap()
            .is_none());
        server.await.unwrap();
    }
}

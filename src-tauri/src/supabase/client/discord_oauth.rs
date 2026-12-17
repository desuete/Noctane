use reqwest::Url;
use serde::{Deserialize, Serialize};

use super::{
    auth_error, pkce_challenge, random_token, valid_auth_code, AuthCallbackProgress,
    EmailConfirmationProgress, PkceError, SessionStatus, SupabaseAuthStatus, SupabaseClient,
    AUTH_URL, CALLBACK,
};
use crate::error::{AppError, AppResult};

const PENDING_KEY: &str = "supabase.discord_pending";
const ATTEMPT_SECONDS: i64 = 5 * 60;

#[derive(Deserialize, Serialize)]
struct PendingSignIn {
    state: String,
    verifier: String,
    project: String,
    expires_at: i64,
}

enum Callback<'a> {
    Code(String, &'a str),
    Error {
        denied: bool,
        state: Option<&'a str>,
    },
}

fn parse_callback(url: &Url) -> Option<AppResult<Callback<'_>>> {
    if url.as_str().split(['?', '#']).next() != Some(CALLBACK) {
        return None;
    }

    let mut code = None;
    let mut error = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" if code.is_none() => code = Some(value),
            "error" if error.is_none() => error = Some(value),
            "error_description" | "error_code" => {}
            _ => return Some(Err(auth_error("Discord returned an invalid sign-in link."))),
        }
    }

    let state = url.fragment().and_then(|part| part.strip_prefix("state="));
    Some(match (code, error, state) {
        (Some(code), None, Some(state)) if valid_auth_code(&code) => {
            Ok(Callback::Code(code.into_owned(), state))
        }
        (None, Some(error), state) if !error.is_empty() => Ok(Callback::Error {
            denied: error == "access_denied",
            state,
        }),
        (Some(_), None, None) => Err(auth_error(
            "Discord sign-in returned without the expected state.",
        )),
        _ => Err(auth_error("Discord returned an invalid sign-in link.")),
    })
}

impl PendingSignIn {
    fn authorization_url(&self) -> AppResult<Url> {
        // GoTrue owns Discord's state and preserves the app redirect fragment on success.
        let redirect = format!("{CALLBACK}#state={}", self.state);
        let challenge = pkce_challenge(&self.verifier);
        Url::parse_with_params(
            &format!("{}{AUTH_URL}/authorize", self.project),
            [
                ("provider", "discord"),
                ("redirect_to", redirect.as_str()),
                ("code_challenge", challenge.as_str()),
                ("code_challenge_method", "s256"),
            ],
        )
        .map_err(|_| auth_error("Could not create the Discord sign-in URL."))
    }
}

impl SupabaseClient {
    fn pending_discord(&self) -> AppResult<Option<PendingSignIn>> {
        let Some(value) = self.config.read_credential(PENDING_KEY)? else {
            return Ok(None);
        };
        match serde_json::from_str(&value) {
            Ok(pending) => Ok(Some(pending)),
            Err(_) => {
                self.clear_pending_discord()?;
                Err(auth_error(
                    "The saved Discord sign-in was invalid. Start a new sign-in.",
                ))
            }
        }
    }

    pub(super) fn clear_pending_discord(&self) -> AppResult<()> {
        self.config.set_credential(PENDING_KEY, None)
    }

    pub async fn begin_discord_sign_in(
        &self,
        open: impl FnOnce(&str) -> AppResult<()>,
    ) -> AppResult<()> {
        let mut outcome = self.auth_callbacks.lock().await;
        let (project, _) = self.configured_values()?;
        if self.has_stored_session()? {
            return Err(auth_error(
                "Sign out of your Noctane account before continuing with Discord.",
            ));
        }
        let now = chrono::Utc::now().timestamp();
        if self
            .pending_discord()?
            .is_some_and(|pending| pending.expires_at > now)
        {
            return Err(auth_error(
                "Discord sign-in is already open in your browser.",
            ));
        }

        let pending = PendingSignIn {
            state: random_token()?,
            verifier: random_token()?,
            project: project.to_owned(),
            expires_at: now + ATTEMPT_SECONDS,
        };
        let url = pending.authorization_url()?;
        let value = serde_json::to_string(&pending)
            .map_err(|_| auth_error("Could not prepare Discord sign-in."))?;
        self.config.set_credential(PENDING_KEY, Some(value))?;
        outcome.discord = None;
        if let Err(error) = open(url.as_str()) {
            self.clear_pending_discord()?;
            return Err(error);
        }
        Ok(())
    }

    pub async fn cancel_discord_sign_in(&self) -> AppResult<()> {
        let _auth = self.auth_callbacks.lock().await;
        self.clear_pending_discord()
    }

    pub async fn auth_progress(&self) -> AuthCallbackProgress {
        let mut outcome = self.auth_callbacks.lock().await;
        let mut progress = AuthCallbackProgress {
            pending_until: None,
            error: None,
            session: None,
            email_confirmation: outcome.email.take().map(|result| match result {
                Ok(session) => EmailConfirmationProgress {
                    error: None,
                    session: Some(session),
                },
                Err(error) => EmailConfirmationProgress {
                    error: Some(error.message().to_owned()),
                    session: None,
                },
            }),
        };
        match self.pending_discord() {
            Ok(Some(pending)) if pending.expires_at > chrono::Utc::now().timestamp() => {
                progress.pending_until = Some(pending.expires_at);
            }
            Ok(Some(_)) => {
                outcome.discord = Some(self.clear_pending_discord().and(Err(auth_error(
                    "Discord sign-in expired. Start a new sign-in.",
                ))));
            }
            Ok(None) => {}
            Err(error) => outcome.discord = Some(Err(error)),
        }
        match outcome.discord.take() {
            Some(Ok(session)) => progress.session = Some(session),
            Some(Err(error)) => progress.error = Some(error.message().to_owned()),
            None => {}
        }
        progress
    }

    /// The persisted attempt is removed before the exchange, including across relaunches.
    pub(super) async fn receive_discord_callback(&self, url: &Url) -> bool {
        let Some(callback) = parse_callback(url) else {
            return false;
        };
        let mut outcome = self.auth_callbacks.lock().await;
        let pending = match self.pending_discord() {
            Ok(Some(pending)) => pending,
            Ok(None) => return false,
            Err(error) => {
                outcome.discord = Some(Err(error));
                return true;
            }
        };
        outcome.discord = Some(self.finish_discord_sign_in(pending, callback).await);
        true
    }

    async fn finish_discord_sign_in(
        &self,
        pending: PendingSignIn,
        callback: AppResult<Callback<'_>>,
    ) -> AppResult<SupabaseAuthStatus> {
        if pending.expires_at <= chrono::Utc::now().timestamp() {
            self.clear_pending_discord()?;
            return Err(auth_error("Discord sign-in expired. Start a new sign-in."));
        }

        let callback = callback?;
        let state = match &callback {
            Callback::Code(_, state) => Some(*state),
            Callback::Error { state, .. } => *state,
        };
        if state.is_some_and(|state| state != pending.state) {
            return Err(auth_error(
                "Discord sign-in returned with an invalid state.",
            ));
        }
        // GoTrue may replace the state fragment on errors. Report those without consuming the attempt.
        if state.is_some() {
            self.clear_pending_discord()?;
        }
        let code = match callback {
            Callback::Code(code, _) => code,
            Callback::Error { denied: true, .. } => {
                return Err(auth_error("Discord sign-in was denied or cancelled."));
            }
            Callback::Error { .. } => {
                return Err(auth_error("Discord sign-in failed in the browser."));
            }
        };

        let (project, _) = self.configured_values()?;
        if project != pending.project || self.has_stored_session()? {
            return Err(auth_error(
                "Your account settings changed. Start a new Discord sign-in.",
            ));
        }
        let token =
            self.exchange_pkce(&code, &pending.verifier)
                .await
                .map_err(|error| match error {
                    PkceError::Network => AppError::Network(
                        "Could not reach Supabase. Start a new Discord sign-in.".into(),
                    ),
                    PkceError::Expired => auth_error(
                        "Discord sign-in expired or was already used. Start a new sign-in.",
                    ),
                    PkceError::Rejected(status) => AppError::Provider(format!(
                    "Supabase could not complete Discord sign-in (HTTP {}). Start a new sign-in.",
                    status.as_u16()
                )),
                    PkceError::InvalidSession => {
                        auth_error("Supabase returned an invalid Discord session.")
                    }
                })?;
        let user = token
            .session_user()
            .ok_or_else(|| auth_error("Supabase returned an incomplete Discord session."))?;
        let expires_at = self.store_session(&token, user)?;
        Ok(SupabaseAuthStatus::from_user(
            SessionStatus::AuthenticatedOnline,
            token.user,
            Some(expires_at),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::KEY_REFRESH_TOKEN;
    use super::*;
    use crate::{
        catalog::config::{MemoryStore, ProviderConfig},
        db::Db,
    };
    use serde_json::json;
    use std::{sync::Arc, time::Duration};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    const PUBLIC_KEY: &str = "sb_publishable_test_key_only";

    fn test_client(project: String, config: ProviderConfig) -> SupabaseClient {
        SupabaseClient {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            config,
            base_url: project,
            anon_key: PUBLIC_KEY.into(),
            auth_callbacks: Default::default(),
        }
    }

    fn config() -> ProviderConfig {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn).unwrap();
        ProviderConfig::load(Db::new(conn), Arc::new(MemoryStore::default()))
    }

    #[test]
    fn only_accepts_the_exact_callback_and_an_unambiguous_result() {
        for input in [
            "https://auth/callback?code=one#state=s",
            "noctane://other/callback?code=one#state=s",
            "noctane://auth/callback/extra?code=one#state=s",
            "noctane://user@auth/callback?code=one#state=s",
            "noctane://auth:42/callback?code=one#state=s",
        ] {
            assert!(
                parse_callback(&Url::parse(input).unwrap()).is_none(),
                "{input}"
            );
        }
        for suffix in [
            "?code=one",
            "?code=one&code=two#state=s",
            "?code=one&error=access_denied#state=s",
            "?code=one&access_token=value#state=s",
            "?code=%0A#state=s",
            "?code=#state=s",
        ] {
            let url = Url::parse(&format!("{CALLBACK}{suffix}")).unwrap();
            assert!(parse_callback(&url).unwrap().is_err(), "{suffix}");
        }
        let url = Url::parse(&format!("{CALLBACK}?code=one#state=s")).unwrap();
        assert!(
            matches!(parse_callback(&url), Some(Ok(Callback::Code(code, "s"))) if code == "one")
        );
    }

    #[tokio::test]
    async fn exchanges_once_across_clients_and_only_persists_after_success() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let project = format!("http://{}", listener.local_addr().unwrap());
        let client = test_client(project.clone(), config());
        client
            .begin_discord_sign_in(|authorization| {
                let url = Url::parse(authorization).unwrap();
                let pending = client.pending_discord().unwrap().unwrap();
                let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(url.path(), "/auth/v1/authorize");
                assert_eq!(params["provider"], "discord");
                assert_eq!(
                    params["redirect_to"],
                    format!("{CALLBACK}#state={}", pending.state)
                );
                assert_eq!(params["code_challenge_method"], "s256");
                assert_eq!(params["code_challenge"], pkce_challenge(&pending.verifier));
                assert_ne!(pending.state, pending.verifier);
                assert!(!authorization.contains(&pending.verifier));
                Ok(())
            })
            .await
            .unwrap();
        assert!(client
            .begin_discord_sign_in(|_| panic!("duplicate browser launch"))
            .await
            .is_err());
        let pending = client.pending_discord().unwrap().unwrap();
        let client = test_client(project, client.config);
        assert!(
            client
                .receive_discord_callback(
                    &Url::parse(&format!("{CALLBACK}?code=one#state=wrong")).unwrap()
                )
                .await
        );
        let invalid = client.auth_progress().await;
        assert!(invalid.error.unwrap().contains("invalid state"));
        assert!(invalid.pending_until.is_some());
        assert!(!client.has_stored_session().unwrap());

        let server = tokio::spawn(async move {
            use super::super::tests::respond;
            let user = json!({
                "id": "test-user",
                "email": "listener@example.test",
                "user_metadata": {
                    "global_name": "Listener",
                    "avatar_url": "https://cdn.discordapp.com/avatar.png"
                }
            });
            let (head, body) = respond(
                &listener,
                "200 OK",
                &json!({
                    "access_token": "local-test-access", "refresh_token": "local-test-refresh",
                    "expires_in": 3600, "user": user
                }),
            )
            .await;
            assert!(head.starts_with("POST /auth/v1/token?grant_type=pkce HTTP/1.1"));
            assert!(head.contains(&format!("apikey: {PUBLIC_KEY}")));
            assert_eq!(
                body,
                json!({ "auth_code": "one", "code_verifier": pending.verifier })
            );

            let (head, _) = respond(&listener, "200 OK", &user).await;
            assert!(head.starts_with("GET /auth/v1/user "));
            assert!(head.contains("authorization: Bearer local-test-access"));
        });

        let callback = Url::parse(&format!("{CALLBACK}?code=one#state={}", pending.state)).unwrap();
        let (first, duplicate) = tokio::join!(
            client.receive_discord_callback(&callback),
            client.receive_discord_callback(&callback),
        );
        assert_ne!(first, duplicate);
        let progress = client.auth_progress().await;
        assert!(progress.error.is_none());
        assert!(progress.pending_until.is_none());
        let session = progress.session.unwrap();
        assert_eq!(session.session_status, SessionStatus::AuthenticatedOnline);
        assert_eq!(session.name.as_deref(), Some("Listener"));
        assert!(session.avatar_url.is_some());
        assert_eq!(
            client.config.get_credential(KEY_REFRESH_TOKEN).as_deref(),
            Some("local-test-refresh")
        );
        let restarted = test_client(client.base_url.clone(), client.config);
        let status = restarted.status().await.unwrap();
        assert_eq!(status.session_status, SessionStatus::AuthenticatedOnline);
        assert_eq!(status.user_id.as_deref(), Some("test-user"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn handles_denial_cancel_expiry_and_network_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = test_client(
            format!("http://{}", listener.local_addr().unwrap()),
            config(),
        );
        client.begin_discord_sign_in(|_| Ok(())).await.unwrap();
        let denial = Url::parse(&format!(
            "{CALLBACK}?error=access_denied#error=access_denied&sb="
        ))
        .unwrap();
        assert!(client.receive_discord_callback(&denial).await);
        let denied = client.auth_progress().await;
        assert!(denied.error.unwrap().contains("denied"));
        assert!(denied.pending_until.is_some());
        assert!(!client.has_stored_session().unwrap());
        client.cancel_discord_sign_in().await.unwrap();
        assert!(client.auth_progress().await.pending_until.is_none());

        client.begin_discord_sign_in(|_| Ok(())).await.unwrap();
        let mut pending = client.pending_discord().unwrap().unwrap();
        pending.expires_at = 0;
        client
            .config
            .set_credential(PENDING_KEY, Some(serde_json::to_string(&pending).unwrap()))
            .unwrap();
        assert!(client
            .auth_progress()
            .await
            .error
            .unwrap()
            .contains("expired"));
        assert!(client.pending_discord().unwrap().is_none());

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            let body = r#"{"code":"flow_state_expired"}"#;
            let response = format!(
                "HTTP/1.1 422 Unprocessable Entity\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        client.begin_discord_sign_in(|_| Ok(())).await.unwrap();
        let pending = client.pending_discord().unwrap().unwrap();
        let callback = Url::parse(&format!("{CALLBACK}?code=one#state={}", pending.state)).unwrap();
        assert!(client.receive_discord_callback(&callback).await);
        assert!(client
            .auth_progress()
            .await
            .error
            .unwrap()
            .contains("expired or was already used"));
        assert!(!client.has_stored_session().unwrap());
        server.await.unwrap();

        client.begin_discord_sign_in(|_| Ok(())).await.unwrap();
        let pending = client.pending_discord().unwrap().unwrap();
        let callback = Url::parse(&format!("{CALLBACK}?code=one#state={}", pending.state)).unwrap();
        assert!(client.receive_discord_callback(&callback).await);
        let failed = client.auth_progress().await;
        assert!(failed.error.unwrap().contains("Could not reach Supabase"));
        assert!(failed.pending_until.is_none());
        assert!(!client.has_stored_session().unwrap());
        assert!(!client.receive_discord_callback(&callback).await);
    }
}

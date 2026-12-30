//! ListenBrainz credential verification for settings checks and account linking.

use crate::RequestPriority;
use crate::client::header_safe_token;
use crate::error::{ProviderError, TransportKind};

use super::client::{ListenBrainzClient, decode};
use super::models::{ListenCountAnswer, ValidateTokenAnswer};
use super::types::ListenBrainzCredentials;

impl ListenBrainzClient {
    /// Check one username and token pair: with a token, the token
    /// (`GET /1/validate-token`); without one, that the username exists
    /// (`GET /1/user/{user}/listen-count`). 401 and 403 mean an invalid
    /// token, 404 an unknown user, and a rate limit asks the caller to back
    /// off. An answer that does not decode gives no verdict.
    pub async fn verify(
        &self,
        username: &str,
        token: &str,
        priority: RequestPriority,
    ) -> VerifyOutcome {
        if token.is_empty() {
            self.verify_username(username, priority).await
        } else {
            self.verify_token(token, username, priority).await
        }
    }

    async fn verify_token(
        &self,
        token: &str,
        username: &str,
        priority: RequestPriority,
    ) -> VerifyOutcome {
        let invalid_token = || VerifyOutcome::invalid("Token invalid or expired".to_owned());
        if !header_safe_token(token) {
            return invalid_token();
        }
        let creds = ListenBrainzCredentials {
            username: None,
            user_token: Some(token.to_owned()),
        };
        let reply = match self.get(&["1", "validate-token"], &[], &creds) {
            Ok(request) => self.send(request, priority).await,
            Err(error) => Err(error),
        };
        let answer = match reply.and_then(|reply| decode::<ValidateTokenAnswer>(&reply)) {
            Ok(answer) => answer,
            Err(ProviderError::Unauthorized { .. } | ProviderError::Forbidden { .. }) => {
                return invalid_token();
            }
            Err(error) => return VerifyOutcome::failed(&error),
        };
        if !answer.valid {
            return invalid_token();
        }
        let who = answer.user_name.as_deref().unwrap_or(username);
        VerifyOutcome {
            valid: true,
            message: format!("Successfully connected as '{who}'"),
            rate_limited: false,
        }
    }

    async fn verify_username(&self, username: &str, priority: RequestPriority) -> VerifyOutcome {
        if username.is_empty() {
            return VerifyOutcome::invalid("No username provided".to_owned());
        }
        let reply = match self.get(
            &["1", "user", username, "listen-count"],
            &[],
            &ListenBrainzCredentials::default(),
        ) {
            Ok(request) => self.send(request, priority).await,
            Err(error) => Err(error),
        };
        let count = match reply.and_then(|reply| decode::<ListenCountAnswer>(&reply)) {
            Ok(answer) => answer.payload.count,
            Err(ProviderError::NotFound { .. }) => {
                return VerifyOutcome::invalid(format!("User '{username}' not found"));
            }
            Err(error) => return VerifyOutcome::failed(&error),
        };
        VerifyOutcome {
            valid: true,
            message: format!("User found with {} listens", grouped_count(count)),
            rate_limited: false,
        }
    }
}

// --- credential verification ---------------------------------------------------
//
// The settings Verify button and the per-user link flow both check a
// username/token pair against the live API, through the one client.

/// Answer from a ListenBrainz credential check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOutcome {
    /// Whether the credential checked out.
    pub valid: bool,
    /// Short human-readable detail.
    pub message: String,
    /// The upstream is rate-limiting; the caller should answer 429.
    pub rate_limited: bool,
}

impl VerifyOutcome {
    fn invalid(message: String) -> Self {
        Self {
            valid: false,
            message,
            rate_limited: false,
        }
    }

    /// A check that got no verdict: rate limited, unreachable or failing.
    fn failed(error: &ProviderError) -> Self {
        match error {
            ProviderError::RateLimited { .. } => Self {
                valid: false,
                message:
                    "ListenBrainz is temporarily rate-limiting this server. Try again shortly."
                        .to_owned(),
                rate_limited: true,
            },
            ProviderError::Transport {
                kind: TransportKind::Timeout,
                ..
            } => Self::invalid("Connection timed out".to_owned()),
            ProviderError::Transport {
                kind: TransportKind::Connect,
                ..
            } => Self::invalid("Could not connect to ListenBrainz".to_owned()),
            _ => Self::invalid(
                "ListenBrainz is temporarily unavailable. Try again shortly.".to_owned(),
            ),
        }
    }
}

/// Credential checks against ListenBrainz. With a token this validates the
/// token; without one it validates that the username exists.
pub trait ListenBrainzVerifier: Send + Sync {
    /// Check one username/token pair.
    fn verify<'a>(
        &'a self,
        username: &'a str,
        token: &'a str,
    ) -> futures_util::future::BoxFuture<'a, VerifyOutcome>;
}

/// A person waits on every check: linking an account or the Settings
/// Verify button.
impl ListenBrainzVerifier for ListenBrainzClient {
    fn verify<'a>(
        &'a self,
        username: &'a str,
        token: &'a str,
    ) -> futures_util::future::BoxFuture<'a, VerifyOutcome> {
        Box::pin(ListenBrainzClient::verify(
            self,
            username,
            token,
            RequestPriority::UserInitiated,
        ))
    }
}

/// Render a count with thousands separators.
fn grouped_count(count: i64) -> String {
    let digits = count.max(0).to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out.chars().rev().collect()
}

//! ntfy, the push service a phone subscribes to: one short notice
//! published to a topic on the server the admin chose (ntfy.sh unless they
//! run their own).
//!
//! A publish is a JSON POST to the server's root carrying `topic`,
//! `title`, `message` and `tags` (the fields of `publishMessage` in ntfy's
//! `server/types.go`, read 2026-12-06), with the admin's access token as
//! `Authorization: Bearer` when one is set. A topic is 1 to 64 of
//! `[-_A-Za-z0-9]` (<https://docs.ntfy.sh/publish/>, read 2026-12-06).
//! Every publish goes through the executor at the `ntfy` rate row and is
//! sent once: the caller's job decides whether to try again.

use std::time::Duration;

use serde::Serialize;

use crate::RequestPriority;
use crate::client::{parse_base, unusable_base};
use crate::error::ProviderError;
use crate::executor::{Backoff, Executor, Request, Spec, standard_classify};

/// The provider name errors carry, and its rate row.
pub const SOURCE: &str = "ntfy";
/// Largest answer read; a publish answers with the stored message.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// A publish on the wire: the standard rules with a ten second deadline.
/// A 429 that names no wait rests the row five seconds (the bucket
/// refills one request every five).
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(10),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Fixed(Duration::from_secs(5)),
    retry_after_cap: Duration::from_secs(300),
    classify: standard_classify,
};

/// A topic name ntfy accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topic(String);

impl Topic {
    /// `name` when it is 1 to 64 letters, digits, `-` or `_`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let valid = (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
        valid.then(|| Self(name.to_owned()))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The publish body.
#[derive(Serialize)]
struct Publish<'a> {
    topic: &'a str,
    title: &'a str,
    message: &'a str,
    tags: [&'a str; 1],
}

/// The ntfy client. Cheap to clone; clones share the row.
#[derive(Debug, Clone)]
pub struct NtfyClient {
    executor: Executor,
}

impl NtfyClient {
    /// Publishes through `executor`, on the `ntfy` row.
    #[must_use]
    pub fn new(executor: Executor) -> Self {
        Self { executor }
    }

    /// Publish `title` and `message` to `topic` on `server`, with `token`
    /// when it is not empty.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] when `server` is not an http or https
    /// address, else the executor's typed failure.
    pub async fn publish(
        &self,
        server: &str,
        token: &str,
        topic: &Topic,
        title: &str,
        message: &str,
        priority: RequestPriority,
    ) -> Result<(), ProviderError> {
        let base = parse_base(server, SOURCE).ok_or_else(|| unusable_base(SOURCE))?;
        let body = Publish {
            topic: topic.as_str(),
            title,
            message,
            tags: ["musical_note"],
        };
        let json = serde_json::to_vec(&body).map_err(|_| ProviderError::Invalid {
            provider: SOURCE,
            reason: "the notice did not encode",
        })?;
        let mut request =
            Request::post_json(&base, &[], json).map_err(|_| unusable_base(SOURCE))?;
        if !token.is_empty() {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        self.executor.send(request, priority).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Topic;

    #[test]
    fn a_topic_is_one_to_sixty_four_letters_digits_dashes_or_underscores() {
        assert!(Topic::parse("dn-alerts_2").is_some());
        assert!(Topic::parse(&"a".repeat(64)).is_some());
        for refused in ["", "has space", "slash/topic", "dots.no", "émoji"] {
            assert!(Topic::parse(refused).is_none(), "{refused}");
        }
        assert!(Topic::parse(&"a".repeat(65)).is_none());
    }
}

//! Discord webhooks: one message to the channel a person's webhook posts
//! in.
//!
//! A person pastes the webhook address Discord shows them. Only its id and
//! token are kept ([`Webhook`]), and every request is built under the one
//! fixed webhooks base, so a pasted address can never send the server
//! anywhere but Discord. Executing a webhook is a JSON POST to
//! `/webhooks/{id}/{token}` with `content` (2000 characters at most) that
//! answers 204 (<https://docs.discord.com/developers/resources/webhook>,
//! read 2026-12-06). Mentions are switched off, so a title can never ping
//! anyone, and links unfold into no preview (`SUPPRESS_EMBEDS`). A 404 means the webhook was deleted and must not be tried again
//! (<https://docs.discord.com/developers/topics/rate-limits>, read
//! 2026-12-06). Every message goes through the executor at the `discord`
//! rate row and is sent once: the caller's job decides whether to try
//! again.

use std::time::Duration;

use serde::Serialize;

use crate::RequestPriority;
use crate::client::{parse_base, unusable_base};
use crate::error::ProviderError;
use crate::executor::{Backoff, Executor, Request, Spec, Url, standard_classify};

/// The provider name errors carry, and its rate row.
pub const SOURCE: &str = "discord";
/// Where every webhook is executed.
pub const WEBHOOKS_BASE: &str = "https://discord.com/api/webhooks";
/// The hosts a pasted webhook address may name.
const HOSTS: [&str; 4] = [
    "discord.com",
    "discordapp.com",
    "ptb.discord.com",
    "canary.discord.com",
];
/// Longest message Discord takes, in characters.
pub const MAX_CONTENT_CHARS: usize = 2000;
/// Largest answer read; an executed webhook answers 204.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// A webhook execute on the wire: the standard rules with a ten second
/// deadline. A 429 names its wait (`Retry-After`); one that does not rests
/// the row five seconds.
pub static SPEC: Spec = Spec {
    source: SOURCE,
    health_key: SOURCE,
    timeout: Duration::from_secs(10),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Fixed(Duration::from_secs(5)),
    retry_after_cap: Duration::from_secs(300),
    classify: standard_classify,
};

/// A webhook, reduced to its id and token.
#[derive(Clone, PartialEq, Eq)]
pub struct Webhook {
    id: String,
    token: String,
}

impl std::fmt::Debug for Webhook {
    // The token is the webhook's only credential.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Webhook")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Webhook {
    /// Read a webhook address as Discord shows it,
    /// `https://discord.com/api/webhooks/{id}/{token}`, on one of Discord's
    /// hosts, with or without an API version.
    #[must_use]
    pub fn parse(address: &str) -> Option<Self> {
        let url = Url::parse(address.trim()).ok()?;
        let plain = url.scheme() == "https"
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none();
        if !plain || !HOSTS.contains(&url.host_str()?) {
            return None;
        }
        let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
        let rest = match segments.as_slice() {
            ["api", "webhooks", rest @ ..] => rest,
            ["api", version, "webhooks", rest @ ..] if is_version(version) => rest,
            _ => return None,
        };
        let [id, token] = rest else {
            return None;
        };
        Self::from_parts(id, token)
    }

    /// The stored form, `{id}/{token}`.
    #[must_use]
    pub fn stored(&self) -> String {
        format!("{}/{}", self.id, self.token)
    }

    /// A webhook from its [`Self::stored`] form.
    #[must_use]
    pub fn from_stored(stored: &str) -> Option<Self> {
        let (id, token) = stored.split_once('/')?;
        Self::from_parts(id, token)
    }

    fn from_parts(id: &str, token: &str) -> Option<Self> {
        let id_ok = (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
        let token_ok = (1..=128).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        (id_ok && token_ok).then(|| Self {
            id: id.to_owned(),
            token: token.to_owned(),
        })
    }
}

/// `v` and a number, as in `/api/v10/webhooks`.
fn is_version(segment: &str) -> bool {
    segment
        .strip_prefix('v')
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// `SUPPRESS_EMBEDS`: no link in a message unfolds into a preview.
const SUPPRESS_EMBEDS: u32 = 1 << 2;

/// The execute body.
#[derive(Serialize)]
struct Execute<'a> {
    content: &'a str,
    allowed_mentions: NoMentions,
    flags: u32,
}

/// `text` with every character Discord reads as markdown escaped, for a
/// name from elsewhere (an album title) that must show as written.
#[must_use]
pub fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for (at, character) in text.chars().enumerate() {
        // A heading's `#` and a list's `-` count only where a line starts.
        let markup = "\\*_~`|[]()<>".contains(character) || (at == 0 && "#-".contains(character));
        if markup {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// `{"parse": []}`: nothing in the message pings anyone.
#[derive(Serialize)]
struct NoMentions {
    parse: [&'static str; 0],
}

/// The Discord webhook client. Cheap to clone; clones share the row.
#[derive(Debug, Clone)]
pub struct DiscordClient {
    executor: Executor,
    base: Option<Url>,
}

impl DiscordClient {
    /// Executes through `executor`, on the `discord` row, under `base`.
    #[must_use]
    pub fn new(executor: Executor, base: &str) -> Self {
        Self {
            executor,
            base: parse_base(base, SOURCE),
        }
    }

    /// Post `content`, cut to [`MAX_CONTENT_CHARS`], through `webhook`.
    ///
    /// # Errors
    ///
    /// The executor's typed failure; [`ProviderError::NotFound`] when the
    /// webhook was deleted.
    pub async fn execute(
        &self,
        webhook: &Webhook,
        content: &str,
        priority: RequestPriority,
    ) -> Result<(), ProviderError> {
        let base = self.base.as_ref().ok_or_else(|| unusable_base(SOURCE))?;
        let content: String = content.chars().take(MAX_CONTENT_CHARS).collect();
        let body = Execute {
            content: &content,
            allowed_mentions: NoMentions { parse: [] },
            flags: SUPPRESS_EMBEDS,
        };
        let json = serde_json::to_vec(&body).map_err(|_| ProviderError::Invalid {
            provider: SOURCE,
            reason: "the message did not encode",
        })?;
        let request = Request::post_json(base, &[&webhook.id, &webhook.token], json)
            .map_err(|_| unusable_base(SOURCE))?;
        self.executor.send(request, priority).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Webhook;

    const TOKEN: &str = "AbC_d-123";

    #[test]
    fn a_webhook_address_from_any_discord_host_keeps_only_its_id_and_token() {
        for address in [
            "https://discord.com/api/webhooks/123456789012345678/AbC_d-123",
            "https://discordapp.com/api/webhooks/123456789012345678/AbC_d-123",
            "https://canary.discord.com/api/v10/webhooks/123456789012345678/AbC_d-123/",
            "  https://ptb.discord.com/api/webhooks/123456789012345678/AbC_d-123?wait=true ",
        ] {
            let webhook = Webhook::parse(address).unwrap_or_else(|| panic!("{address}"));
            assert_eq!(webhook.stored(), format!("123456789012345678/{TOKEN}"));
        }
    }

    #[test]
    fn an_address_anywhere_else_or_of_another_shape_is_refused() {
        for address in [
            "http://discord.com/api/webhooks/1/AbC",
            "https://discord.com.example.test/api/webhooks/1/AbC",
            "https://example.test/api/webhooks/1/AbC",
            "https://discord.com:8443/api/webhooks/1/AbC",
            "https://user@discord.com/api/webhooks/1/AbC",
            "https://discord.com/api/webhooks/1",
            "https://discord.com/api/webhooks/1/AbC/github",
            "https://discord.com/api/webhooks/abc/AbC",
            "https://discord.com/api/webhooks/1/A.b",
            "https://discord.com/api/channels/1/AbC",
            "discord.com/api/webhooks/1/AbC",
        ] {
            assert!(Webhook::parse(address).is_none(), "{address}");
        }
    }

    #[test]
    fn the_stored_form_reads_back_and_a_bad_one_does_not() {
        let webhook = Webhook::parse("https://discord.com/api/webhooks/42/tok_en").unwrap();
        assert_eq!(Webhook::from_stored(&webhook.stored()), Some(webhook));
        assert!(Webhook::from_stored("42").is_none());
        assert!(Webhook::from_stored("42/to/ken").is_none());
    }

    #[test]
    fn a_name_shows_as_written_not_as_markdown() {
        assert_eq!(
            super::escape_markdown("[A](https://x.test) *B* #1 `c`"),
            r"\[A\]\(https://x.test\) \*B\* #1 \`c\`"
        );
        assert_eq!(super::escape_markdown("# Big-Name"), r"\# Big-Name");
        assert_eq!(super::escape_markdown("Plain Name"), "Plain Name");
    }

    #[test]
    fn its_debug_form_hides_the_token() {
        let webhook = Webhook::parse("https://discord.com/api/webhooks/42/secret_token").unwrap();
        assert!(!format!("{webhook:?}").contains("secret_token"));
    }
}

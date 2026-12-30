//! Last.fm wire shapes for authentication and scrobbling.
//!
//! Every answer is tolerant of unknown fields and of numbers sent as text.
//! The fields a caller keys on are required: an answer without them fails
//! decoding.

use serde::Deserialize;
use serde::de::IgnoredAny;

/// Last.fm's error envelope, `{"error": n, "message": ...}`, sent in a 200
/// as often as not. Verified against ws.audioscrobbler.com/2.0/ on
/// 2026-10-26 and re-verified 2026-12-01: tests/fixtures/lastfm/invalid_key.json
/// (403, error 10) and pro_required.json (403, error 33).
#[derive(Debug, Deserialize)]
pub(crate) struct WireError {
    /// The error code.
    pub error: WireErrorCode,
}

/// An error code: a number, or anything else (no usable code).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum WireErrorCode {
    /// A numeric code.
    Code(i64),
    /// Anything else.
    Other(IgnoredAny),
}

/// `auth.getToken`.
#[derive(Deserialize)]
pub(crate) struct WireToken {
    /// The token to approve.
    pub token: String,
}

impl std::fmt::Debug for WireToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireToken")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// `auth.getSession`: the session under `session`, or at the top level as
/// v2 also accepted.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum WireSessionReply {
    /// Under `session`, as documented.
    Nested {
        /// The session.
        session: WireSession,
    },
    /// At the top level.
    Flat(WireSession),
}

/// One linked session.
#[derive(Deserialize)]
pub(crate) struct WireSession {
    /// Linked username.
    pub name: String,
    /// Session key.
    pub key: String,
    /// Subscriber flag.
    #[serde(default)]
    pub subscriber: Option<Lenient>,
}

impl std::fmt::Debug for WireSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireSession")
            .field("name", &self.name)
            .field("key", &"[REDACTED]")
            .field("subscriber", &self.subscriber)
            .finish()
    }
}

/// The whole `track.scrobble` answer.
///
/// Checked 2026-10-21 against https://www.last.fm/api/show/track.scrobble
/// and https://www.last.fm/api/scrobbling: a scrobble Last.fm turns away
/// still comes back as a success, with `accepted` and `ignored` counts on
/// `scrobbles` and an `ignoredMessage` code on each `scrobble` (0 none,
/// 1 artist ignored, 2 track ignored, 3 timestamp too old, 4 timestamp too
/// new, 5 daily scrobble limit exceeded). The docs show the XML form; the
/// JSON form carries the counts under `@attr` and the message text under
/// `#text`, as every other Last.fm JSON answer does. No live answer was
/// read: a scrobble needs a user's session. The `scrobbles` element and its
/// `accepted` count are required: an answer without them says nothing
/// about the play and fails decoding.
#[derive(Debug, Deserialize)]
pub(crate) struct WireScrobbleReply {
    /// The batch's result.
    pub scrobbles: WireScrobbles,
}

/// The batch's counts and its scrobbles.
#[derive(Debug, Deserialize)]
pub(crate) struct WireScrobbles {
    /// How many were accepted and ignored.
    #[serde(rename = "@attr")]
    pub counts: WireCounts,
    /// One scrobble, or a list of them.
    #[serde(default)]
    pub scrobble: Option<OneOrMany<WireScrobble>>,
}

/// The batch's counts.
#[derive(Debug, Deserialize)]
pub(crate) struct WireCounts {
    /// Scrobbles Last.fm kept.
    pub accepted: Lenient,
}

/// A single element or a list of them; Last.fm sends a lone item bare.
/// The list is tried first: a struct also decodes from a JSON array.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum OneOrMany<T> {
    /// Several items.
    Many(Vec<T>),
    /// One item.
    One(T),
}

impl<T> OneOrMany<T> {
    /// The first item, if any.
    pub fn first(&self) -> Option<&T> {
        match self {
            Self::Many(items) => items.first(),
            Self::One(item) => Some(item),
        }
    }
}

/// One scrobble's outcome.
#[derive(Debug, Deserialize)]
pub(crate) struct WireScrobble {
    /// Why it was turned away, when it was.
    #[serde(rename = "ignoredMessage", default)]
    pub ignored_message: Option<WireIgnored>,
}

/// The reason a scrobble was turned away.
#[derive(Debug, Deserialize)]
pub(crate) struct WireIgnored {
    /// The ignored code; 0 means it was not.
    #[serde(default)]
    pub code: Option<Lenient>,
}

/// A number sent as a number or as text.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum Lenient {
    /// A whole number.
    Number(i64),
    /// A fraction.
    Fraction(f64),
    /// Sent as text.
    Text(String),
}

impl Lenient {
    /// The whole number, when there is one; a fraction is cut short.
    pub fn value(&self) -> Option<i64> {
        match self {
            Self::Number(number) => Some(*number),
            #[allow(clippy::cast_possible_truncation)]
            Self::Fraction(fraction) => Some(*fraction as i64),
            Self::Text(text) => text.trim().parse().ok(),
        }
    }
}

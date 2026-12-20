//! Request and response shapes for admin-listed scrobble servers and each
//! person's links to them. Tokens are write-only: no shape here carries one
//! back.

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The delivery problem last recorded for a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScrobblerProblem {
    /// The server refused the token on a listen.
    TokenRefused,
    /// The sealed token could not be opened (for example after a key reset).
    TokenUnreadable,
    /// The admin changed the server's address; the token was cleared.
    AddressChanged,
    /// The server answered a redirect, 404 or 405 where its API should be.
    AddressWrong,
    /// The server did not answer, timed out, or answered 5xx.
    Unreachable,
    /// The server asked us to slow down.
    RateLimited,
    /// The server answered with a web page instead of its API.
    PageAnswer,
    /// The server refused one listen itself (another 4xx).
    ListenRefused,
}

droppedneedle_kernel::spelled!(ScrobblerProblem {
    TokenRefused => "token_refused",
    TokenUnreadable => "token_unreadable",
    AddressChanged => "address_changed",
    AddressWrong => "address_wrong",
    Unreachable => "unreachable",
    RateLimited => "rate_limited",
    PageAnswer => "page_answer",
    ListenRefused => "listen_refused",
});

/// How a tokenless probe of an admin-saved server answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerCheck {
    /// The server answered its validate-token endpoint like an API (2xx,
    /// 400 or 401, JSON).
    Answers,
    /// The server answered 404 or 405: it has no token check.
    NoTokenCheck,
    /// The server answered a web page, a redirect or something else.
    NotListenbrainz,
    /// The server did not answer.
    Unreachable,
}

/// What a link's token check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenCheck {
    /// The server answered `valid: true`.
    Verified,
    /// The server has no token check (404/405); the first play confirms it.
    Unchecked,
}

/// Request body for creating or replacing an admin-listed server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScrobbleServerInput {
    /// Display name, 1 to 48 characters.
    pub name: String,
    /// Server base address, before endpoint paths.
    pub base_url: String,
    /// Whether people may send plays to it.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// Admin view of one configured scrobble server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScrobbleServerView {
    /// Server id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Normalized base address.
    pub base_url: String,
    /// Whether the server is on.
    pub enabled: bool,
    /// People whose link holds a token.
    pub linked_users: u32,
    /// Most recent successful send by any linked person, unix seconds.
    pub last_sent_at: Option<i64>,
    /// When the server row last changed, unix milliseconds.
    pub updated_at: i64,
}

/// Answer to creating or updating an admin-listed server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScrobbleServerSaved {
    /// The saved server.
    pub server: ScrobbleServerView,
    /// Tokenless probe answer after a create or address change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<ServerCheck>,
    /// Links whose tokens were cleared by an address change.
    pub links_reset: u32,
}

/// One admin-listed server as a person's Scrobbling roster shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MyScrobbleServer {
    /// Server id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Whether the server is on.
    pub server_on: bool,
    /// Whether the caller has a link holding a token.
    pub linked: bool,
    /// Whether the caller's link is switched on.
    pub scrobbling: bool,
    /// Whether a listen has been delivered (or the token verified).
    pub confirmed: bool,
    /// Most recent successful send for this link, unix seconds.
    pub last_sent_at: Option<i64>,
    /// The current problem, if any.
    pub problem: Option<ScrobblerProblem>,
    /// Plays queued to send to this server.
    pub waiting: u32,
}

/// Request body for linking a server with the caller's own token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScrobbleServerLink {
    /// The server's API token.
    pub user_token: String,
}

impl fmt::Debug for ScrobbleServerLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrobbleServerLink")
            .field("user_token", &"<redacted>")
            .finish()
    }
}

/// Answer to linking a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ScrobbleServerLinked {
    /// The link's roster row.
    pub server: MyScrobbleServer,
    /// What the server's token check found.
    pub token_check: TokenCheck,
}

/// Request body for switching one link on or off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScrobbleServerToggle {
    /// Whether the link sends plays.
    pub scrobbling: bool,
}

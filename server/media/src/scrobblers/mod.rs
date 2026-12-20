//! Admin-listed ListenBrainz-compatible scrobble servers (Koito, Maloja and
//! the like), each person's link to them, and counted plays waiting to reach
//! each link.
//!
//! Strictly scrobbling and Now Playing: nothing here is read by Discover,
//! history import or sync, Weekly Mix, Wrapped, or MetaBrainz rate limits.
//! Every outbound call uses the kernel factory's `card_feed()` client (no
//! proxy, no redirects, always-blocked addresses dropped on lookup and peer
//! check, capped answers) and never names `droppedneedle_providers`.
//!
//! Tokens are sealed with the instance's data key. A token sealed under an
//! old key after `reset-key` reads as `token_unreadable` on roster load and
//! is nulled by its owner job on the next run, never sent. A server address
//! change clears linked tokens and waiting sends so a token is never sent to
//! an address it was not linked against.
//!
//! Invariant I1: a `media_scrobbler_sends` row exists only while its link has
//! `enabled = 1` and a token, and its server is `enabled = 1`.

pub mod client;
pub(crate) mod courier;
pub mod models;
pub mod routes;
pub(crate) mod sql;
pub(crate) mod store;

use std::time::Duration;

use droppedneedle_kernel::jobs::queue::{JobKind, KindSpec};

use crate::playback::forwarding::{BACKOFF_CAP, BACKOFF_FIRST, MAX_ATTEMPTS};

/// The durable job kind that drains one link's waiting sends.
pub const KIND: JobKind = JobKind::new("scrobble.server");

/// How [`KIND`] runs: the scrobble window's tries, an hour's cap, one
/// minute's run timeout and a day's kept done rows.
pub const SPEC: KindSpec = KindSpec::new(KIND)
    .max_attempts(MAX_ATTEMPTS)
    .backoff(BACKOFF_FIRST, BACKOFF_CAP)
    .run_timeout(Duration::from_secs(60))
    .keep_done(Duration::from_secs(24 * 3600));

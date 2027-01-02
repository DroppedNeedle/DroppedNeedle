//! Bounded, identity-aware rate limiting for the compat APIs.
//!
//! The compat rate limiter: a public-IP bucket
//! (5/s, burst 20) for unauthenticated routes only (login, public probes),
//! per-principal browse (30/s, burst 120) and mutation (5/s, burst 20)
//! buckets for signed-in callers ([`is_mutation_request`] picks one), and
//! per-IP auth-failure backoff (5 failures in 60s locks out for 10s,
//! doubling to 5min). A repeat of one
//! refused credential from one address counts once a minute, so a stale
//! device sending the same wrong password does not lock its address out,
//! while every new guess still counts. Those repeats take a bucket of
//! their own per address (5/s, burst 20) before they are checked again,
//! so they stay cheap without the lockout. Media, artwork, the Subsonic
//! album and lyrics reads of a library sync and the share page's fonts
//! skip the buckets (a cover grid is dozens of requests at once, a sync
//! some per album and per track); every 429 carries `Retry-After`. Jam
//! guest pages (`/share/jam/`) skip this layer and hold their own locked
//! tables inside `jam_guests`.
//! Buckets and the bounded TTL maps are the native limiter's
//! ([`droppedneedle_auth::session::rate_limit`]).
//!
//! Clients are keyed as the native limiter keys them ([`client_key`]), so
//! an IPv6 client hopping addresses inside its /64 gets no fresh bucket
//! and no fresh backoff.
//!
//! Time is an explicit `now` (monotonic seconds) so tests pin behavior
//! without sleeping; production passes its monotonic clock.

use std::collections::VecDeque;
use std::hash::{BuildHasher as _, RandomState};
use std::net::IpAddr;

use droppedneedle_auth::session::rate_limit::{BoundedMap, TokenBucket, address_key};

/// Failures inside the window that trigger a lockout.
pub const AUTH_FAILURE_LIMIT: usize = 5;
/// Window those failures are counted in, seconds.
pub const AUTH_FAILURE_WINDOW_SECONDS: f64 = 60.0;
/// First lockout length, seconds.
pub const AUTH_INITIAL_COOLDOWN_SECONDS: f64 = 10.0;
/// Longest lockout, seconds.
pub const AUTH_MAX_COOLDOWN_SECONDS: f64 = 5.0 * 60.0;
/// How long a refused credential, once counted for an address, is not
/// counted again when the same address repeats it, seconds.
pub const AUTH_REPEAT_WINDOW_SECONDS: f64 = 60.0;
/// Refused credentials remembered per address. When more arrive inside the
/// window the oldest is forgotten, and it counts again if it comes back.
const REMEMBERED_CREDENTIALS: usize = 16;

#[derive(Debug, Clone, Default)]
struct AuthFailureState {
    events: VecDeque<f64>,
    blocked_until: f64,
    strikes: u32,
    /// Keyed hashes of the refused credentials counted inside the repeat
    /// window, with when each was counted.
    counted: VecDeque<(u64, f64)>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BucketSpec {
    pub(crate) rate: f64,
    pub(crate) capacity: u32,
}

const PUBLIC_SPEC: BucketSpec = BucketSpec {
    rate: 5.0,
    capacity: 20,
};
const BROWSE_SPEC: BucketSpec = BucketSpec {
    rate: 30.0,
    capacity: 120,
};
const MUTATION_SPEC: BucketSpec = BucketSpec {
    rate: 5.0,
    capacity: 20,
};
const REPEAT_SPEC: BucketSpec = PUBLIC_SPEC;

pub(crate) fn acquire(
    table: &mut BoundedMap<TokenBucket>,
    key: &str,
    spec: BucketSpec,
    now: f64,
) -> Option<u64> {
    table.access(
        key,
        now,
        || TokenBucket::new(spec.rate, spec.capacity, now),
        |bucket| {
            if bucket.try_acquire(now) {
                None
            } else {
                Some(bucket.retry_after(now))
            }
        },
    )
}

/// The bucket and backoff key for the client at `ip`: an IPv4 address or
/// the /64 an IPv6 address sits in, as the native limiter keys it.
/// `unknown` when served without connect info.
pub fn client_key(ip: Option<IpAddr>) -> String {
    ip.map_or_else(|| "unknown".to_owned(), address_key)
}

/// The bucket families plus auth-failure state.
#[derive(Debug, Default)]
pub struct CompatRateLimits {
    public_by_ip: BoundedMap<TokenBucket>,
    browse_by_principal: BoundedMap<TokenBucket>,
    mutation_by_principal: BoundedMap<TokenBucket>,
    auth_failures_by_ip: BoundedMap<AuthFailureState>,
    repeats_by_ip: BoundedMap<TokenBucket>,
    /// Random per-process keys for the credential hashes, so a remembered
    /// credential is never held in clear and cannot be worked back.
    credential_keys: RandomState,
}

impl CompatRateLimits {
    /// Empty state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Public-IP check; `Some(retry_after)` means reject with 429.
    pub fn public_retry_after(&mut self, ip: &str, now: f64) -> Option<u64> {
        acquire(&mut self.public_by_ip, ip, PUBLIC_SPEC, now)
    }

    /// Per-principal check; `mutation` selects the tighter bucket.
    pub fn principal_retry_after(
        &mut self,
        principal: &str,
        mutation: bool,
        now: f64,
    ) -> Option<u64> {
        let (table, spec) = if mutation {
            (&mut self.mutation_by_principal, MUTATION_SPEC)
        } else {
            (&mut self.browse_by_principal, BROWSE_SPEC)
        };
        acquire(table, principal, spec, now)
    }

    /// Active lockout remaining for an IP, if any. Quirk (v2): rounds up.
    pub fn auth_failure_retry_after(&self, ip: &str, now: f64) -> Option<u64> {
        let state = self.auth_failures_by_ip.get(ip, now)?;
        let remaining = state.blocked_until - now;
        if remaining > 0.0 {
            Some((remaining + 0.999).max(1.0) as u64)
        } else {
            None
        }
    }

    /// The keyed hash a presented credential is remembered by: its parts,
    /// a scheme tag first, together. Taken when the request arrives, so no
    /// clear copy is kept while it is answered.
    pub fn fingerprint(&self, parts: &[&[u8]]) -> u64 {
        self.credential_keys.hash_one(parts)
    }

    /// For a credential this address had refused and counted inside the
    /// repeat window, the address's repeat bucket: `Some(retry_after)`
    /// means reject with 429 before checking it again. Any other
    /// credential answers `None` and takes nothing.
    pub fn repeat_retry_after(&mut self, ip: &str, fingerprint: u64, now: f64) -> Option<u64> {
        let state = self.auth_failures_by_ip.get(ip, now)?;
        let cutoff = now - AUTH_REPEAT_WINDOW_SECONDS;
        let refused = state
            .counted
            .iter()
            .any(|(seen, at)| *seen == fingerprint && *at > cutoff);
        if !refused {
            return None;
        }
        acquire(&mut self.repeats_by_ip, ip, REPEAT_SPEC, now)
    }

    /// Record one auth failure; returns the fresh lockout length when
    /// this failure trips it. `fingerprint` is the refused credential's
    /// ([`fingerprint`](Self::fingerprint)); when the same address had the
    /// same one counted inside the repeat window, this failure is not
    /// counted. `None` always counts.
    pub fn record_auth_failure(
        &mut self,
        ip: &str,
        fingerprint: Option<u64>,
        now: f64,
    ) -> Option<u64> {
        self.auth_failures_by_ip
            .access(ip, now, AuthFailureState::default, |state| {
                if let Some(fingerprint) = fingerprint {
                    let cutoff = now - AUTH_REPEAT_WINDOW_SECONDS;
                    state.counted.retain(|(_, at)| *at > cutoff);
                    if state.counted.iter().any(|(seen, _)| *seen == fingerprint) {
                        return None;
                    }
                    if state.counted.len() >= REMEMBERED_CREDENTIALS {
                        state.counted.pop_front();
                    }
                    state.counted.push_back((fingerprint, now));
                }
                let cutoff = now - AUTH_FAILURE_WINDOW_SECONDS;
                while state.events.front().is_some_and(|first| *first <= cutoff) {
                    state.events.pop_front();
                }
                state.events.push_back(now);
                if state.events.len() < AUTH_FAILURE_LIMIT {
                    return None;
                }
                state.events.clear();
                state.strikes += 1;
                let cooldown = (AUTH_INITIAL_COOLDOWN_SECONDS
                    * f64::from(1u32 << state.strikes.saturating_sub(1).min(30)))
                .min(AUTH_MAX_COOLDOWN_SECONDS);
                state.blocked_until = now + cooldown;
                Some(cooldown as u64)
            })
    }

    /// Empty all state (tests).
    pub fn reset(&mut self) {
        self.public_by_ip.clear();
        self.browse_by_principal.clear();
        self.mutation_by_principal.clear();
        self.auth_failures_by_ip.clear();
        self.repeats_by_ip.clear();
    }
}

/// Normalized Subsonic endpoint of a `/subsonic/rest/...` path.
fn subsonic_endpoint(low: &str) -> Option<&str> {
    let rest = low.strip_prefix("/subsonic/rest/")?;
    let endpoint = rest.rsplit('/').next().unwrap_or(rest);
    Some(endpoint.strip_suffix(".view").unwrap_or(endpoint))
}

fn is_share_song_lower(low: &str) -> bool {
    let Some(rest) = low.strip_prefix("/share/") else {
        return false;
    };
    let Some((token, index)) = rest.split_once('/') else {
        return false;
    };
    !token.is_empty() && !index.contains('/') && index.parse::<usize>().is_ok()
}

fn is_jellyfin_file_lower(low: &str) -> bool {
    let Some(rest) = low.strip_prefix("/jellyfin/items/") else {
        return false;
    };
    let Some((id, tail)) = rest.split_once('/') else {
        return false;
    };
    !id.is_empty() && matches!(tail, "file" | "download")
}

fn is_share_cover_lower(low: &str) -> bool {
    let Some(rest) = low.strip_prefix("/share/") else {
        return false;
    };
    let Some((token, rest)) = rest.split_once('/') else {
        return false;
    };
    let Some((_index, tail)) = rest.split_once('/') else {
        return false;
    };
    !token.is_empty() && tail == "cover"
}

fn is_media_request_lower(low: &str) -> bool {
    if let Some(endpoint) = subsonic_endpoint(low) {
        return matches!(endpoint, "stream" | "download");
    }
    low.starts_with("/jellyfin/audio/") || is_share_song_lower(low) || is_jellyfin_file_lower(low)
}

fn is_artwork_request_lower(low: &str) -> bool {
    if low == crate::subsonic::picture::PATH || is_share_cover_lower(low) {
        return true;
    }
    if let Some(endpoint) = subsonic_endpoint(low) {
        return matches!(endpoint, "getcoverart" | "getavatar");
    }
    super::auth::is_image_route(low)
}

/// The Subsonic reads a library sync makes once per album or track skip
/// the token buckets as well. Music Assistant asks `getAlbum` then
/// `getAlbumInfo2` for each album (2.10 also `getLyricsBySongId` for each
/// track) with no pause between them, and one refusal ends its sync;
/// metering them would also throttle the person's other apps. The album
/// reads answer from the database alone, and the lyrics' online lookups
/// have their own cap in the lyrics service. All need a signed-in caller.
fn is_library_sync_read_lower(low: &str) -> bool {
    matches!(
        subsonic_endpoint(low),
        Some("getalbum" | "getalbuminfo2" | "getlyricsbysongid")
    )
}

/// Media paths skip the token buckets: Subsonic
/// `stream`/`download`, Jellyfin `/audio/*`, `/items/{id}/file` and
/// `/items/{id}/download`, and a share's songs.
/// Matched case-insensitively on the canonical path.
pub fn is_media_request(path: &str) -> bool {
    is_media_request_lower(&path.to_lowercase())
}

/// Artwork paths skip the token buckets too: Subsonic `getCoverArt`,
/// `getAvatar`, the open picture address and a share's covers, Jellyfin
/// `/items/{id}/images/*`. A client paints a grid of covers at once, so a
/// request budget would only produce blank tiles.
pub fn is_artwork_request(path: &str) -> bool {
    is_artwork_request_lower(&path.to_lowercase())
}

/// [`skips_buckets`] over a path already lowercased by the caller. The
/// share page's fonts are fixed bytes built into the server, cheaper than
/// a cover, so a page's first visit costs one public token, not five.
pub(crate) fn skips_buckets_lower(low: &str) -> bool {
    is_media_request_lower(low)
        || is_artwork_request_lower(low)
        || is_library_sync_read_lower(low)
        || low.starts_with("/share/fonts/")
}

/// Whether `path` skips the token buckets: media, artwork, the albums and
/// lyrics an app syncs and the share page's fonts.
pub fn skips_buckets(path: &str) -> bool {
    skips_buckets_lower(&path.to_lowercase())
}

/// The Subsonic endpoints that change something, as the endpoint table
/// names them.
pub const SUBSONIC_WRITES: &[&str] = &[
    "createplaylist",
    "updateplaylist",
    "deleteplaylist",
    "star",
    "unstar",
    "setrating",
    "scrobble",
    "reportplayback",
    "saveplayqueue",
    "saveplayqueuebyindex",
    "createbookmark",
    "deletebookmark",
    "createshare",
    "updateshare",
    "deleteshare",
    "startscan",
];

/// [`is_mutation_request`] over a path already lowercased by the caller.
pub(crate) fn is_mutation_request_lower(method: &str, low: &str) -> bool {
    if method.eq_ignore_ascii_case("POST")
        && let Some(endpoint) = subsonic_endpoint(low)
    {
        return SUBSONIC_WRITES.contains(&endpoint);
    }
    if method.eq_ignore_ascii_case("DELETE")
        || method.eq_ignore_ascii_case("PATCH")
        || method.eq_ignore_ascii_case("PUT")
    {
        return true;
    }
    if !method.eq_ignore_ascii_case("POST") {
        return false;
    }
    !low.ends_with("/authenticatebyname") && !low.contains("/playbackinfo")
}

/// Mutation classification: DELETE/PATCH/PUT always; POST except the
/// login and PlaybackInfo reads. A Subsonic POST is one only for an
/// endpoint in [`SUBSONIC_WRITES`], since an app that uses `formPost`
/// sends its reads as POSTs too.
pub fn is_mutation_request(method: &str, path: &str) -> bool {
    is_mutation_request_lower(method, &path.to_lowercase())
}

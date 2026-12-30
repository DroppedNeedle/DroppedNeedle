//! Isolated bounded rate limits for `/sonos/*` speaker routes.
//!
//! Uses the shared [`TokenBucket`], [`BoundedMap`], and [`address_key`]
//! primitives from `droppedneedle-auth`, completely isolated from
//! `CompatRateLimits` so speaker probes or stalls never starve Subsonic,
//! Jellyfin, or native API callers.

use std::net::IpAddr;

use droppedneedle_auth::session::rate_limit::{BoundedMap, TokenBucket, address_key};

use crate::shared::ratelimit::{BucketSpec, acquire};

const IP_REQUEST_SPEC: BucketSpec = BucketSpec {
    rate: 40.0,
    capacity: 200,
};

const UNKNOWN_IP_SPEC: BucketSpec = BucketSpec {
    rate: 5.0,
    capacity: 20,
};

const SESSION_MEDIA_SPEC: BucketSpec = BucketSpec {
    rate: 30.0,
    capacity: 120,
};

const WEBHOOK_IP_SPEC: BucketSpec = BucketSpec {
    rate: 10.0,
    capacity: 40,
};

/// Isolated rate-limit tables for speaker media and webhook routes.
#[derive(Debug, Default)]
pub struct SpeakerRateLimits {
    requests_by_ip: BoundedMap<TokenBucket>,
    unknown_by_ip: BoundedMap<TokenBucket>,
    media_by_session: BoundedMap<TokenBucket>,
    webhook_by_ip: BoundedMap<TokenBucket>,
}

impl SpeakerRateLimits {
    /// Empty rate-limit state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Bucket key for an IP address (IPv4 or IPv6 /64 prefix).
    #[must_use]
    pub fn ip_key(ip: Option<IpAddr>) -> String {
        ip.map_or_else(|| "unknown".to_owned(), address_key)
    }

    /// Charge the overall per-IP bucket before peer/token inspection. Returns
    /// `Some(retry_after_secs)` when throttled.
    pub fn ip_request_retry_after(&mut self, ip: &str, now: f64) -> Option<u64> {
        acquire(&mut self.requests_by_ip, ip, IP_REQUEST_SPEC, now)
    }

    /// Charge the unknown/invalid-session bucket for `ip`. Returns
    /// `Some(retry_after_secs)` when throttled.
    pub fn unknown_retry_after(&mut self, ip: &str, now: f64) -> Option<u64> {
        acquire(&mut self.unknown_by_ip, ip, UNKNOWN_IP_SPEC, now)
    }

    /// Charge the authenticated session media/cover bucket. Returns
    /// `Some(retry_after_secs)` when throttled.
    pub fn session_retry_after(&mut self, session_id: &str, now: f64) -> Option<u64> {
        acquire(
            &mut self.media_by_session,
            session_id,
            SESSION_MEDIA_SPEC,
            now,
        )
    }

    /// Charge the webhook bucket for `ip` (Phase 2 `/sonos/events`).
    pub fn webhook_retry_after(&mut self, ip: &str, now: f64) -> Option<u64> {
        acquire(&mut self.webhook_by_ip, ip, WEBHOOK_IP_SPEC, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_buckets_enforce_caps_and_stay_isolated() {
        let mut limits = SpeakerRateLimits::new();
        for _ in 0..20 {
            assert_eq!(limits.unknown_retry_after("192.168.1.40", 0.0), None);
        }
        assert!(limits.unknown_retry_after("192.168.1.40", 0.0).is_some());
        // Valid session bucket is completely unaffected by IP unknown bucket.
        assert_eq!(limits.session_retry_after("sess-1", 0.0), None);
        for _ in 0..119 {
            assert_eq!(limits.session_retry_after("sess-1", 0.0), None);
        }
        assert!(limits.session_retry_after("sess-1", 0.0).is_some());
        // Webhook bucket is independent too.
        for _ in 0..40 {
            assert_eq!(limits.webhook_retry_after("192.168.1.40", 0.0), None);
        }
        assert!(limits.webhook_retry_after("192.168.1.40", 0.0).is_some());
    }
}

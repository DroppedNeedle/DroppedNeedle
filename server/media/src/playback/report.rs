//! Counted plays and external forwarding: the session-driven scrobble,
//! the native submit and now-playing forward, and the dedup caches both
//! consult.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use super::{
    PlaybackDeps,
    events::PlaySource,
    forwarding::Service,
    listening::ScrobblePrefs,
    models::{ScrobbleNowPlayingRequest, ScrobbleResponse, ScrobbleSubmitRequest, ServiceResult},
    ports::{PlayRecord, ReportTrack, ScrobbleTargets, TrackInfo},
    rules::ServiceError,
};

/// Scrobble name-dedup window in seconds: one hour.
pub const DEDUP_TTL_SECS: i64 = 3_600;
/// Scrobble name-dedup table cap.
pub const DEDUP_MAX_ENTRIES: usize = 200;
/// Tracks shorter than this record locally but never forward (30s).
pub const MIN_TRACK_DURATION_MS: i64 = 30_000;
/// Scrobble timestamps older than 14 days are rejected.
pub const SCROBBLE_TIMESTAMP_MAX_AGE_SECS: i64 = 14 * 24 * 60 * 60;
/// Clock skew tolerated for future scrobble timestamps (60s).
pub const SCROBBLE_FUTURE_SKEW_SECS: i64 = 60;

/// Name-and-timestamp scrobble dedup: user-, artist-, track-, and
/// timestamp-scoped keys, 1h TTL, 200-entry cap with expired-then-oldest
/// eviction.
#[derive(Debug, Clone)]
pub struct ScrobbleDedup {
    inner: Arc<Mutex<HashMap<String, i64>>>,
}

impl ScrobbleDedup {
    /// Build an empty cache.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Key for one scrobble. User-scoped, so two users scrobbling the same
    /// track never cross-dedup.
    pub fn key(user_id: &str, artist: &str, track: &str, timestamp: i64) -> String {
        format!(
            "{user_id}::{}::{}::{timestamp}",
            artist.to_lowercase(),
            track.to_lowercase()
        )
    }

    /// True when the key landed within the window.
    pub fn is_duplicate(&self, key: &str, now: i64) -> bool {
        self.inner
            .lock()
            .map(|entries| {
                entries
                    .get(key)
                    .is_some_and(|seen| now - *seen < DEDUP_TTL_SECS)
            })
            .unwrap_or(false)
    }

    /// Record a submission, holding the cap: expired entries go first, then
    /// the oldest survivors.
    pub fn record(&self, key: String, now: i64) {
        if let Ok(mut entries) = self.inner.lock() {
            entries.insert(key, now);
            if entries.len() > DEDUP_MAX_ENTRIES {
                let cutoff = now - DEDUP_TTL_SECS;
                entries.retain(|_, seen| *seen >= cutoff);
            }
            while entries.len() > DEDUP_MAX_ENTRIES {
                let oldest = entries
                    .iter()
                    .min_by_key(|(_, seen)| **seen)
                    .map(|(key, _)| key.clone());
                match oldest {
                    Some(key) => {
                        entries.remove(&key);
                    }
                    None => break,
                }
            }
        }
    }
}

impl Default for ScrobbleDedup {
    fn default() -> Self {
        Self::new()
    }
}

/// Count one session play at the time it started; presence clears either
/// way because the track is over.
pub fn submit_session_scrobble(
    deps: &PlaybackDeps,
    user_id: &str,
    presence: &str,
    track: &TrackInfo,
    source: Option<&str>,
    played_at: i64,
    now: i64,
) -> ScrobbleResponse {
    let report = ReportTrack {
        track_name: track.title.clone(),
        artist_name: track.artist_name.clone(),
        album_name: Some(track.album_title.clone()).filter(|name| !name.is_empty()),
        duration_ms: track.duration_ms,
        mbid: track.recording_mbid.clone(),
        release_group_mbid: track.rg_mbid.clone(),
        source: source.map(str::to_owned),
        played_at: Some(played_at),
    };
    let response = submit_counted_play(
        deps,
        user_id,
        &report,
        Some(&track.track_id),
        played_at.min(now),
        now,
    );
    deps.presence.remove(presence);
    response
}

/// Submit one native scrobble: validate, name-dedup, short-track gate,
/// Navidrome delegation, then the play recorded with its forwards; accepted
/// once recorded.
///
/// A play from the library may name its track. The play is then filed
/// under the track that id names now, with that track's recording and
/// release group; names, length, time and source stay as sent. An id the
/// library does not know keeps the play by name with no ids: a play is
/// never lost to a lookup. A track id on a play from anywhere else is
/// refused, as such a play is filed only by its recording id.
pub fn submit_scrobble(
    deps: &PlaybackDeps,
    user_id: &str,
    request: &ScrobbleSubmitRequest,
) -> Result<ScrobbleResponse, ServiceError> {
    let Some(track_id) = request.track_id.as_deref().filter(|id| !id.is_empty()) else {
        return submit_named(deps, user_id, request, None);
    };
    if request
        .source
        .is_some_and(|source| source != PlaySource::Local)
    {
        return Err(ServiceError::InvalidInput(
            "track_id is only for a play from the library".to_owned(),
        ));
    }
    match deps.store.get_track(track_id) {
        Some(track) => {
            let filed = ScrobbleSubmitRequest {
                mbid: track.recording_mbid.clone(),
                release_group_mbid: track.rg_mbid.clone(),
                ..request.clone()
            };
            submit_named(deps, user_id, &filed, Some(&track.track_id))
        }
        None => {
            tracing::info!(track_id, "scrobble names no library track; kept by name");
            let by_name = ScrobbleSubmitRequest {
                mbid: None,
                release_group_mbid: None,
                ..request.clone()
            };
            submit_named(deps, user_id, &by_name, None)
        }
    }
}

/// [`submit_scrobble`] for a play of a library track the server looked up
/// itself (the player-app paths): history files the play under that track.
pub fn submit_track_scrobble(
    deps: &PlaybackDeps,
    user_id: &str,
    track_id: &str,
    request: &ScrobbleSubmitRequest,
) -> Result<ScrobbleResponse, ServiceError> {
    submit_named(deps, user_id, request, Some(track_id))
}

fn submit_named(
    deps: &PlaybackDeps,
    user_id: &str,
    request: &ScrobbleSubmitRequest,
    track_id: Option<&str>,
) -> Result<ScrobbleResponse, ServiceError> {
    let now_ms = deps.clock.now_ms();
    let now = now_ms.div_euclid(1000);
    let played_at = start_by_our_clock(request.timestamp, request.sent_at_ms, now_ms);
    validate_timestamp(played_at, now)?;
    let duration_ms = request.duration_ms.unwrap_or(0);
    if duration_ms < 0 {
        return Err(ServiceError::InvalidInput(
            "duration_ms must be >= 0".to_owned(),
        ));
    }
    let report = ReportTrack {
        track_name: request.track_name.clone(),
        artist_name: request.artist_name.clone(),
        album_name: request.album_name.clone(),
        duration_ms,
        mbid: request.mbid.clone(),
        release_group_mbid: request.release_group_mbid.clone(),
        source: request.source.map(|source| source.as_str().to_owned()),
        played_at: Some(played_at),
    };
    // Each try of a play names the same start, while the difference between
    // the two clocks is read anew.
    let named_at = request
        .sent_at_ms
        .map_or(played_at.min(now), |_| request.timestamp);
    Ok(submit_counted_play(
        deps, user_id, &report, track_id, named_at, now,
    ))
}

/// When a play started by this server's clock, unix seconds, for a sender
/// whose clock put it at `started_at` and said `sent_at_ms` as it sent the
/// report. That is never ahead of now, also when the sender's clock was set
/// in between. A sender that does not say its time is taken at its word.
///
/// A report on its way for a while reads as a clock that is slow, so up to
/// the skew allowed the start stays as sent, and that much stays off any
/// more: a clock slower than that files its plays a minute early. Putting
/// those right in full would let two plays in a row, either side of the
/// limit, change places.
pub(super) fn start_by_our_clock(started_at: i64, sent_at_ms: Option<i64>, now_ms: i64) -> i64 {
    let Some(sent_at_ms) = sent_at_ms else {
        return started_at;
    };
    let late = now_ms.saturating_sub(sent_at_ms);
    let off = late
        .saturating_sub(SCROBBLE_FUTURE_SKEW_SECS * 1000)
        .max(late.min(0));
    started_at
        .saturating_add(off.saturating_add(500).div_euclid(1000))
        .min(now_ms.div_euclid(1000))
}

/// Forward one native now-playing report: Navidrome delegation first, then
/// per-preference forwarding; accepted is true only when at least one
/// service took it, and false with no linked account at all.
pub fn forward_sink_now_playing(
    deps: &PlaybackDeps,
    user_id: &str,
    request: &ScrobbleNowPlayingRequest,
) -> Result<ScrobbleResponse, ServiceError> {
    let duration_ms = request.duration_ms.unwrap_or(0);
    if duration_ms < 0 {
        return Err(ServiceError::InvalidInput(
            "duration_ms must be >= 0".to_owned(),
        ));
    }
    let source = request.source.map(|source| source.as_str().to_owned());
    let prefs = deps.store.scrobble_prefs(user_id);
    if source.as_deref() == Some("navidrome") && prefs.navidrome_handles_external_scrobbles {
        return Ok(ScrobbleResponse {
            accepted: true,
            services: HashMap::new(),
        });
    }
    let track = ReportTrack {
        track_name: request.track_name.clone(),
        artist_name: request.artist_name.clone(),
        album_name: request.album_name.clone(),
        duration_ms,
        mbid: request.mbid.clone(),
        release_group_mbid: request.release_group_mbid.clone(),
        source,
        played_at: None,
    };
    let targets = targets(&prefs);
    if targets.is_empty() {
        return Ok(ScrobbleResponse {
            accepted: false,
            services: HashMap::new(),
        });
    }
    let handed = deps.sinks.report_now_playing(user_id, &track, targets);
    Ok(ScrobbleResponse {
        accepted: !handed.is_empty(),
        services: service_results(handed, true),
    })
}

/// The services a user's preferences forward to: one target per enabled
/// toggle. The sink then needs a linked account.
fn targets(prefs: &ScrobblePrefs) -> ScrobbleTargets {
    ScrobbleTargets {
        lastfm: prefs.scrobble_to_lastfm,
        listenbrainz: prefs.scrobble_to_listenbrainz,
        servers: prefs.any_server,
    }
}

/// Shared submit core: name-dedup, then the short-track gate, Navidrome
/// delegation and the services the play goes to, then one write of the
/// play with a scrobble job per service, then the plugin event.
/// `played_at` is always set on this path. `track_id` is the library track
/// when the caller resolved one, and `named_at` the start as its sender gives
/// it, which tells a play sent again from another. A play that could not be
/// saved is not accepted, and nothing waits to be sent for it.
fn submit_counted_play(
    deps: &PlaybackDeps,
    user_id: &str,
    report: &ReportTrack,
    track_id: Option<&str>,
    named_at: i64,
    now: i64,
) -> ScrobbleResponse {
    // A client's clock can run ahead; a play has not happened in the future.
    let played_at = report.played_at.map_or(now, |at| at.min(now));
    let dedup_key = ScrobbleDedup::key(user_id, &report.artist_name, &report.track_name, named_at);
    if deps.dedup.is_duplicate(&dedup_key, now) {
        return ScrobbleResponse {
            accepted: true,
            services: HashMap::new(),
        };
    }
    let (prefs, links) = forwarding(deps, user_id);
    let short = report.duration_ms > 0 && report.duration_ms < MIN_TRACK_DURATION_MS;
    let delegated =
        report.source.as_deref() == Some("navidrome") && prefs.navidrome_handles_external_scrobbles;
    let counted = !short && !delegated;
    let forward = if counted {
        // A Last.fm section that cannot be read counts as on: the job reads
        // it again and holds the play until it can.
        let lastfm_on = deps
            .lastfm_switch
            .read()
            .map_or(true, |state| state.enabled);
        targets(&prefs).and(ScrobbleTargets {
            lastfm: links.lastfm && lastfm_on,
            listenbrainz: links.listenbrainz,
            servers: true,
        })
    } else {
        ScrobbleTargets::default()
    };
    let saved = deps.store.record(
        user_id,
        &PlayRecord {
            track_id: track_id.map(str::to_owned),
            track_name: report.track_name.clone(),
            artist_name: report.artist_name.clone(),
            album_name: report.album_name.clone(),
            recording_mbid: report.mbid.clone(),
            release_group_mbid: report.release_group_mbid.clone(),
            duration_ms: Some(report.duration_ms).filter(|duration| *duration > 0),
            source: report.source.clone(),
            played_at,
        },
        forward,
    );
    if !saved {
        return ScrobbleResponse {
            accepted: false,
            services: service_results(forward, false),
        };
    }
    deps.dedup.record(dedup_key, now);
    if counted {
        deps.events.play_accepted(user_id, report, played_at);
    }
    ScrobbleResponse {
        accepted: true,
        services: service_results(forward, true),
    }
}

/// The user's preferences and links for a counted play. A read that fails
/// asks for both services as linked, with Navidrome delegation at its
/// default: each job reads them again and decides, so a failed read never
/// drops a play's scrobbles.
fn forwarding(deps: &PlaybackDeps, user_id: &str) -> (ScrobblePrefs, ScrobbleTargets) {
    deps.store.forwarding(user_id).unwrap_or_else(|error| {
        tracing::warn!(%error, "scrobble preferences read failed; the jobs will decide");
        let both = ScrobbleTargets {
            lastfm: true,
            listenbrainz: true,
            servers: true,
        };
        let prefs = ScrobblePrefs {
            scrobble_to_lastfm: true,
            scrobble_to_listenbrainz: true,
            any_server: true,
            ..ScrobblePrefs::default()
        };
        (prefs, both)
    })
}

/// One result per service in `services`: waiting to be sent, or not
/// because the play was not saved.
fn service_results(services: ScrobbleTargets, queued: bool) -> HashMap<String, ServiceResult> {
    Service::ALL
        .into_iter()
        .filter(|service| services.wants(*service))
        .map(|service| {
            (
                service.as_str().to_owned(),
                ServiceResult {
                    queued,
                    error: (!queued).then(|| "Not saved; try again".to_owned()),
                },
            )
        })
        .collect()
}

/// Sink-side now-playing for a session start (same delegation and
/// preference rules as the direct forward; the outcome only feeds the log).
pub(super) fn forward_now_playing(
    deps: &PlaybackDeps,
    user_id: &str,
    track: &TrackInfo,
    source: Option<&str>,
) {
    let prefs = deps.store.scrobble_prefs(user_id);
    if source == Some("navidrome") && prefs.navidrome_handles_external_scrobbles {
        return;
    }
    let report = ReportTrack {
        track_name: track.title.clone(),
        artist_name: track.artist_name.clone(),
        album_name: Some(track.album_title.clone()).filter(|name| !name.is_empty()),
        duration_ms: track.duration_ms,
        mbid: track.recording_mbid.clone(),
        release_group_mbid: track.rg_mbid.clone(),
        source: source.map(str::to_owned),
        played_at: None,
    };
    let targets = targets(&prefs);
    if targets.is_empty() {
        return;
    }
    deps.sinks.report_now_playing(user_id, &report, targets);
}

/// Timestamp bounds: no more than the future skew ahead of now, nothing
/// older than 14 days.
fn validate_timestamp(timestamp: i64, now: i64) -> Result<(), ServiceError> {
    if timestamp > now + SCROBBLE_FUTURE_SKEW_SECS {
        return Err(ServiceError::InvalidInput(
            "Timestamp cannot be in the future".to_owned(),
        ));
    }
    if timestamp < now - SCROBBLE_TIMESTAMP_MAX_AGE_SECS {
        return Err(ServiceError::InvalidInput(
            "Timestamp cannot be older than 14 days".to_owned(),
        ));
    }
    Ok(())
}

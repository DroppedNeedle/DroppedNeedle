//! 30-second previews from iTunes for tracks and albums. The service is
//! keyless. Track preview URLs are short-lived, so they are kept only in a
//! bounded 10-minute in-memory singleflight cache keyed by folded artist and
//! title (coalescing concurrent lookups and protecting iTunes' rate limit
//! when Scout plays previews).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::discover::{
    models::{
        AlbumPreviewMode, PreviewRole, PreviewSource, PreviewTrackItem, TrackPreviewResponse,
    },
    ports::{AlbumSamples, BoxFuture, ProviderFailure},
};
use droppedneedle_kernel::db::fold_text;
use droppedneedle_providers::preview::{PreviewClient, PreviewTrack};
use droppedneedle_providers::{ProviderError, RequestPriority, Singleflight};

/// Short in-memory TTL for resolved 30-second track preview URLs.
const TRACK_PREVIEW_TTL: Duration = Duration::from_secs(10 * 60);
/// Hard cap on resident in-memory track preview entries.
const TRACK_PREVIEW_CAP: usize = 512;

type PreviewKey = (String, String);

struct CachedPreview {
    stored_at: Instant,
    response: TrackPreviewResponse,
}

/// Live previews over the one preview client. A person pressed play, so
/// every lookup goes at user priority; concurrent or repeated track lookups
/// within 10 minutes coalesce through a bounded in-memory singleflight cache.
pub struct LivePreviews {
    client: PreviewClient,
    cache: Arc<Mutex<HashMap<PreviewKey, CachedPreview>>>,
    flights: Singleflight<TrackPreviewResponse, ProviderError>,
}

impl LivePreviews {
    /// Previews through `client`.
    pub fn new(client: PreviewClient) -> Self {
        Self {
            client,
            cache: Arc::default(),
            flights: Singleflight::new(),
        }
    }

    fn cached_lookup(
        cache: &Mutex<HashMap<PreviewKey, CachedPreview>>,
        key: &PreviewKey,
        now: Instant,
    ) -> Option<TrackPreviewResponse> {
        let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.get(key) {
            if now.saturating_duration_since(entry.stored_at) < TRACK_PREVIEW_TTL {
                return Some(entry.response.clone());
            }
            guard.remove(key);
        }
        None
    }

    fn cache_store(
        cache: &Mutex<HashMap<PreviewKey, CachedPreview>>,
        key: PreviewKey,
        response: TrackPreviewResponse,
        now: Instant,
    ) {
        let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= TRACK_PREVIEW_CAP && !guard.contains_key(&key) {
            guard.retain(|_, entry| {
                now.saturating_duration_since(entry.stored_at) < TRACK_PREVIEW_TTL
            });
            if guard.len() >= TRACK_PREVIEW_CAP
                && let Some(oldest) = guard
                    .iter()
                    .min_by_key(|(_, entry)| entry.stored_at)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
        guard.insert(
            key,
            CachedPreview {
                stored_at: now,
                response,
            },
        );
    }
}

/// Most tracks an audition reads from an album's track list: the whole list
/// for any ordinary album, in the one tracks call the lookup makes.
const AUDITION_ROWS: usize = 100;

fn item(track: PreviewTrack, source: PreviewSource, role: Option<PreviewRole>) -> PreviewTrackItem {
    PreviewTrackItem {
        title: track.title,
        artist_name: track.artist_name,
        preview_url: track.preview_url,
        duration_s: track.duration_s.map(i64::from),
        position: track.position,
        source,
        role,
    }
}

/// Up to three clips that show an album, from its tracks with a preview in
/// album order (disc, then position on it; no disc reads as disc 1): the
/// opener, the second track with a preview (iTunes publishes no ranking), then
/// the track nearest two thirds of the way through that is neither (the
/// earlier one on a tie). A place on a disc already seen is another edition's
/// copy of a song (iTunes' search mixes in the deluxe one), so only its first
/// track counts.
fn audition(mut tracks: Vec<PreviewTrack>) -> Vec<(PreviewTrack, PreviewRole)> {
    let place = |track: &PreviewTrack| (track.disc.unwrap_or(1), track.position);
    tracks.sort_by_key(|track| {
        let (disc, position) = place(track);
        (disc, position.unwrap_or(i64::MAX))
    });
    let mut places = HashSet::new();
    tracks.retain(|track| {
        let (disc, position) = place(track);
        position.is_none_or(|position| places.insert((disc, position)))
    });
    let count = tracks.len();
    if count == 0 {
        return Vec::new();
    }
    let best_known = (count > 1).then_some(1);
    let target = ((count - 1) * 2 + 1) / 3;
    let deep_cut = (1..count)
        .filter(|&index| Some(index) != best_known)
        .min_by_key(|&index| (index.abs_diff(target), index));
    let mut picked = vec![(0, PreviewRole::Opener)];
    picked.extend(best_known.map(|index| (index, PreviewRole::BestKnown)));
    picked.extend(deep_cut.map(|index| (index, PreviewRole::DeepCut)));
    let mut slots: Vec<Option<PreviewTrack>> = tracks.into_iter().map(Some).collect();
    picked
        .into_iter()
        .filter_map(|(index, role)| slots[index].take().map(|track| (track, role)))
        .collect()
}

impl LivePreviews {
    /// Preview behind one track. `None` fields mean no provider had one.
    /// Concurrent and repeated lookups within 10 minutes share one upstream call.
    pub fn track_preview<'a>(
        &'a self,
        artist: &'a str,
        track: &'a str,
    ) -> BoxFuture<'a, Result<TrackPreviewResponse, ProviderFailure>> {
        Box::pin(async move {
            let key = (fold_text(artist), fold_text(track));
            if let Some(cached) = Self::cached_lookup(&self.cache, &key, Instant::now()) {
                return Ok(cached);
            }
            let flight_key = format!("{}:{}:{}", key.0.len(), key.0, key.1);
            let client = self.client.clone();
            let cache = Arc::clone(&self.cache);
            let artist_owned = artist.to_owned();
            let track_owned = track.to_owned();
            let result = self
                .flights
                .run(&flight_key, move || async move {
                    if let Some(cached) = Self::cached_lookup(&cache, &key, Instant::now()) {
                        return Ok(cached);
                    }
                    let found = client
                        .itunes_track_preview(
                            &artist_owned,
                            &track_owned,
                            RequestPriority::UserInitiated,
                        )
                        .await?;
                    let response = match found {
                        Some(found) => TrackPreviewResponse {
                            preview_url: Some(found.preview_url),
                            title: Some(found.title),
                            duration_s: found.duration_s.map(i64::from),
                            provider: Some("itunes".to_owned()),
                        },
                        None => TrackPreviewResponse {
                            preview_url: None,
                            title: None,
                            duration_s: None,
                            provider: None,
                        },
                    };
                    Self::cache_store(&cache, key, response.clone(), Instant::now());
                    Ok(response)
                })
                .await;
            match result {
                Ok(response) => Ok((*response).clone()),
                Err(error) => Err(ProviderFailure::Provider((*error).clone())),
            }
        })
    }

    /// Album samples plus the serving provider: the first `count` tracks in
    /// album order, or the audition's three clips from the whole track list.
    pub fn album_preview<'a>(
        &'a self,
        artist: &'a str,
        album: &'a str,
        count: i64,
        mode: AlbumPreviewMode,
    ) -> BoxFuture<'a, Result<AlbumSamples, ProviderFailure>> {
        Box::pin(async move {
            let limit = match mode {
                AlbumPreviewMode::First => usize::try_from(count).unwrap_or(0),
                AlbumPreviewMode::Audition => AUDITION_ROWS,
            };
            let tracks = self
                .client
                .itunes_album_tracks(artist, album, limit, RequestPriority::UserInitiated)
                .await
                .map_err(ProviderFailure::Provider)?;
            if tracks.is_empty() {
                return Ok((Vec::new(), None));
            }
            let source = PreviewSource::Itunes;
            let items = match mode {
                AlbumPreviewMode::First => tracks
                    .into_iter()
                    .map(|track| item(track, source, None))
                    .collect(),
                AlbumPreviewMode::Audition => audition(tracks)
                    .into_iter()
                    .map(|(track, role)| item(track, source, Some(role)))
                    .collect(),
            };
            Ok((items, Some(source)))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_providers::executor::{Prepared, Wire, WireAnswer, WireError};
    use droppedneedle_providers::health::ServiceHealth;
    use droppedneedle_providers::itunes::{self, ITunesClient};
    use droppedneedle_providers::{Executor, RateLimiter, RatePolicy};
    use futures_util::future::BoxFuture;
    use tokio::sync::Notify;

    use super::*;

    struct CountingWire {
        calls: Arc<AtomicUsize>,
        started: Arc<Notify>,
        release: Arc<Notify>,
    }

    impl Wire for CountingWire {
        fn send<'a>(
            &'a self,
            _prepared: Prepared<'a>,
        ) -> BoxFuture<'a, Result<WireAnswer, WireError>> {
            let calls = Arc::clone(&self.calls);
            let started = Arc::clone(&self.started);
            let release = Arc::clone(&self.release);
            Box::pin(async move {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    started.notify_waiters();
                    release.notified().await;
                }
                let body = serde_json::json!({
                    "resultCount": 1,
                    "results": [{
                        "wrapperType": "track",
                        "trackId": 1,
                        "trackName": "Creep",
                        "trackTimeMillis": 238_000,
                        "previewUrl": "https://audio-ssl.itunes.apple.com/creep.m4a",
                        "artistName": "Radiohead",
                        "collectionName": "Pablo Honey"
                    }]
                })
                .to_string()
                .into_bytes();
                Ok(WireAnswer {
                    status: 200,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body,
                    peer_public: Some(true),
                })
            })
        }
    }

    #[tokio::test]
    async fn track_preview_singleflight_coalesces_concurrent_and_repeat_lookups() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let wire = Arc::new(CountingWire {
            calls: Arc::clone(&calls),
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        });
        let limiter = Arc::new(RateLimiter::new(RatePolicy::new(100.0, 100)));
        let executor = Executor::new(
            &itunes::SPEC,
            limiter,
            wire,
            Arc::new(ServiceHealth::default()),
            Arc::new(SystemClock),
        );
        let previews = Arc::new(LivePreviews::new(PreviewClient::new(ITunesClient::new(
            executor,
            "https://itunes.example.test/search",
        ))));

        let p1 = Arc::clone(&previews);
        let first = tokio::spawn(async move { p1.track_preview("Radiohead", "Creep").await });
        started.notified().await;

        let p2 = Arc::clone(&previews);
        let second = tokio::spawn(async move { p2.track_preview("  radiohead ", "CREEP").await });
        tokio::task::yield_now().await;
        release.notify_waiters();

        let (r1, r2) = tokio::join!(first, second);
        let r1 = r1.expect("first join").expect("first ok");
        let r2 = r2.expect("second join").expect("second ok");
        assert_eq!(
            r1.preview_url.as_deref(),
            Some("https://audio-ssl.itunes.apple.com/creep.m4a")
        );
        assert_eq!(r2.preview_url, r1.preview_url);

        // Repeat lookup within 10-min TTL hits cache with zero extra upstream calls.
        let r3 = previews
            .track_preview("RADIOHEAD", "creep")
            .await
            .expect("third ok");
        assert_eq!(r3.preview_url, r1.preview_url);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "concurrent + repeat lookups for the same folded key must coalesce to 1 upstream call"
        );
    }
}

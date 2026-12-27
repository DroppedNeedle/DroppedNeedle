//! ListenBrainz popularity endpoints, cached lookups, and labs similar-artists reads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use crate::RequestPriority;
use crate::cache::{Fetched, Policy, ProviderCacheStore};
use crate::error::ProviderError;
use crate::executor::{Request, USER_COOLDOWN_WAIT};

use super::client::{
    ListenBrainzClient, decode_from, labs_invalid, non_blank, send_on, unique_trimmed,
};
use super::models::{
    ArtistPopularityAnswer, RecordingPopularityAnswer, ReleaseGroupPopularityAnswer,
    ScoredSimilarArtistsAnswer, TopRecordingRow, TopRecordingsAnswer, TopReleaseGroupRow,
    TopReleaseGroupsAnswer,
};
use super::types::{
    ARTIST_POPULARITY_BATCH, ArtistPopularity, LABS_REST, LABS_RETIRED_REST, LABS_SOURCE,
    ListenBrainzCredentials, RECORDING_POPULARITY_BATCH, RELEASE_GROUP_POPULARITY_BATCH,
    RecordingCounts, ReleaseGroupCounts, SIMILAR_ARTISTS_ALGORITHM, ScoredSimilarArtist,
    TopRecording, TopReleaseGroup, UNUSABLE_LABS_ADDRESS, artist_top_recordings_key,
    recording_counts_key, with_token,
};

impl ListenBrainzClient {
    /// Listen counts for release-group MBIDs, read as
    /// [`Self::release_group_counts`] reads them; an id without a
    /// whole-number count is left out, and a zero count is kept.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn release_group_popularity(
        &self,
        release_group_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, i64>, ProviderError> {
        Ok(self
            .release_group_counts(release_group_mbids, creds, priority)
            .await?
            .into_iter()
            .filter_map(|(mbid, counts)| Some((mbid, counts.listen_count?)))
            .collect())
    }

    /// Listen and listener counts for release-group MBIDs (`POST
    /// /1/popularity/release-group`). ListenBrainz answers it without a
    /// token. The ids go once each, sorted, at most
    /// [`RELEASE_GROUP_POPULARITY_BATCH`] a call. An id ListenBrainz does
    /// not know is in the map with no counts; an id missing from the answer
    /// is not in it. A 204 yields no rows with a note, and a malformed
    /// answer is a payload error, never "zero listens".
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn release_group_counts(
        &self,
        release_group_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ReleaseGroupCounts>, ProviderError> {
        let mut unique = unique_trimmed(release_group_mbids);
        unique.sort_unstable();
        let mut counts = HashMap::new();
        for batch in unique.chunks(RELEASE_GROUP_POPULARITY_BATCH) {
            let body = serde_json::json!({"release_group_mbids": batch});
            // A read sent as POST: sending it twice is safe.
            let request = self
                .post(&["1", "popularity", "release-group"], &body, creds)?
                .idempotent(true);
            let rows = self
                .read_unconfirmed::<ReleaseGroupPopularityAnswer>(request, priority)
                .await?
                .unwrap_or_default();
            for row in rows {
                let mbid = row.release_group_mbid.trim();
                if mbid.is_empty() {
                    continue;
                }
                counts.insert(
                    mbid.to_owned(),
                    ReleaseGroupCounts {
                        listen_count: row.total_listen_count,
                        listeners: row.total_user_count,
                    },
                );
            }
        }
        Ok(counts)
    }

    /// Public listen and listener counts for recording MBIDs (`POST
    /// /1/popularity/recording`), anonymous, at most
    /// [`RECORDING_POPULARITY_BATCH`] a call. Rows with no listen count are
    /// omitted.
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn recording_popularity(
        &self,
        recording_mbids: &[String],
        priority: RequestPriority,
    ) -> Result<HashMap<String, RecordingCounts>, ProviderError> {
        let mut unique = unique_trimmed(recording_mbids);
        unique.sort_unstable();
        let mut counts = HashMap::new();
        for batch in unique.chunks(RECORDING_POPULARITY_BATCH) {
            let rows = self.fetch_recording_popularity(batch, priority).await?;
            counts.extend(rows.into_iter().filter_map(|row| {
                let listens = u64::try_from(row.total_listen_count?).ok()?;
                // ListenBrainz answers both counts or neither.
                let listeners = row
                    .total_user_count
                    .and_then(|count| u64::try_from(count).ok())
                    .unwrap_or(0);
                Some((row.recording_mbid, RecordingCounts { listens, listeners }))
            }));
        }
        Ok(counts)
    }

    /// Public listen and listener counts for recording MBIDs (`POST
    /// /1/popularity/recording`), anonymous, kept row by row under
    /// [`recording_counts_key`]: search and album pages read the same rows,
    /// so a recording is read once whichever asks first. Only the ids with
    /// no row are sent, [`RECORDING_POPULARITY_BATCH`] a call. A row with
    /// no listen count is kept as "nothing there".
    ///
    /// # Errors
    ///
    /// The typed failure of a call, which keeps nothing.
    pub async fn cached_recording_popularity(
        &self,
        cache: &ProviderCacheStore,
        recording_mbids: &[String],
        priority: RequestPriority,
    ) -> Result<HashMap<String, RecordingCounts>, ProviderError> {
        cache
            .fetch_each(
                recording_mbids,
                recording_counts_key,
                Policy::LISTENBRAINZ_RECORDING,
                |missing| async move { self.recording_popularity(&missing, priority).await },
            )
            .await
    }

    async fn fetch_recording_popularity(
        &self,
        ids: &[String],
        priority: RequestPriority,
    ) -> Result<RecordingPopularityAnswer, ProviderError> {
        // A read sent as POST: sending it twice is safe.
        let request = self
            .post(
                &["1", "popularity", "recording"],
                &serde_json::json!({ "recording_mbids": ids }),
                &ListenBrainzCredentials::default(),
            )?
            .idempotent(true);
        let mut rows = self
            .read_unconfirmed::<RecordingPopularityAnswer>(request, priority)
            .await?
            .unwrap_or_default();
        rows.retain(|row| !row.recording_mbid.trim().is_empty());
        Ok(rows)
    }

    /// Top release groups behind one artist's popularity sum (`GET
    /// /1/popularity/top-release-groups-for-artist/{mbid}`). Rows whose count
    /// is null are skipped; a malformed answer is a payload error, and a 204
    /// reads as empty with a note, so neither is kept as "nothing there".
    ///
    /// # Errors
    ///
    /// The typed failure of the call; [`ProviderError::NotConfigured`],
    /// with nothing sent, when `creds` carry no token.
    pub async fn artist_top_release_groups(
        &self,
        artist_mbid: &str,
        count: usize,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<TopReleaseGroup>, ProviderError> {
        let artist_mbid = artist_mbid.trim();
        if artist_mbid.is_empty() || count == 0 {
            return Ok(Vec::new());
        }
        let request = self.get(
            &[
                "1",
                "popularity",
                "top-release-groups-for-artist",
                artist_mbid,
            ],
            &[],
            with_token(creds)?,
        )?;
        Ok(self
            .read_unconfirmed::<TopReleaseGroupsAnswer>(request, priority)
            .await?
            .unwrap_or_default()
            .into_iter()
            .take(count)
            .filter_map(top_release_group)
            .collect())
    }

    /// An artist's most played recordings
    /// (`GET /1/popularity/top-recordings-for-artist/{mbid}`), most played
    /// first. Rows whose title or count is null are skipped; a malformed
    /// answer is a payload error, never "zero listens" rows.
    ///
    /// # Errors
    ///
    /// The typed failure of the call; [`ProviderError::NotConfigured`],
    /// with nothing sent, when `creds` carry no token.
    pub async fn artist_top_recordings(
        &self,
        artist_mbid: &str,
        count: usize,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<Vec<TopRecording>, ProviderError> {
        let artist_mbid = artist_mbid.trim();
        if artist_mbid.is_empty() || count == 0 {
            return Ok(Vec::new());
        }
        let request = self.get(
            &["1", "popularity", "top-recordings-for-artist", artist_mbid],
            &[],
            with_token(creds)?,
        )?;
        Ok(self
            .read_unconfirmed::<TopRecordingsAnswer>(request, priority)
            .await?
            .unwrap_or_default()
            .into_iter()
            .filter_map(top_recording)
            .take(count)
            .collect())
    }

    /// [`Self::artist_top_recordings`] through `cache` under
    /// [`artist_top_recordings_key`] with `usize::MAX` rows so every caller
    /// shares one ListenBrainz call and one singleflight. Returns the cached
    /// or fetched list and whether this call issued a live request.
    ///
    /// # Errors
    ///
    /// The typed failure of the call; [`ProviderError::NotConfigured`] when
    /// `creds` carry no token and no fresh row is held.
    pub async fn cached_artist_top_recordings(
        &self,
        cache: &ProviderCacheStore,
        artist_mbid: &str,
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<(Vec<TopRecording>, bool), ProviderError> {
        let key = artist_top_recordings_key(artist_mbid);
        let client = self.clone();
        let creds = creds.clone();
        let mbid = artist_mbid.trim().to_owned();
        let fetched_live = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fetched_live);
        let rows = cache
            .get_or_fetch(
                &key,
                Policy::LISTENBRAINZ_ARTIST,
                priority,
                move |priority| async move {
                    let rows = client
                        .artist_top_recordings(&mbid, usize::MAX, &creds, priority)
                        .await;
                    if !matches!(
                        rows,
                        Err(ProviderError::NotConfigured { .. } | ProviderError::Invalid { .. })
                    ) {
                        flag.store(true, Ordering::Relaxed);
                    }
                    let rows = rows?;
                    Ok(if rows.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(rows)
                    })
                },
            )
            .await?;
        Ok((
            rows.unwrap_or_default(),
            fetched_live.load(Ordering::Relaxed),
        ))
    }

    /// Artists whose listening shares sessions with one artist's, scored,
    /// from labs (`GET /similar-artists/json` over
    /// [`SIMILAR_ARTISTS_ALGORITHM`]), in the order answered. The id is sent
    /// in lower case. Rows without
    /// a score, without a usable id, or naming the asked artist are
    /// skipped. An artist labs does not know answers an empty list. No
    /// token is sent: labs answered without one on 2026-11-22.
    ///
    /// A failed read rests every labs read for [`LABS_REST`], or
    /// [`LABS_RETIRED_REST`] once labs no longer offers the dataset, and
    /// nothing is sent while they rest.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Invalid`] for an id that is not an MBID (nothing is
    /// sent); [`ProviderError::Unavailable`] with the wait while labs reads
    /// rest (nothing is sent); [`ProviderError::Disabled`] when labs no
    /// longer offers the dataset; otherwise the typed failure of the call.
    pub async fn scored_similar_artists(
        &self,
        artist_mbid: &str,
        priority: RequestPriority,
    ) -> Result<Vec<ScoredSimilarArtist>, ProviderError> {
        let artist_mbid = artist_mbid.trim().to_ascii_lowercase();
        let artist_mbid = artist_mbid.as_str();
        if !crate::musicbrainz::is_valid_mbid(artist_mbid) {
            return Err(labs_invalid("not an artist MBID"));
        }
        if let Some(wait) = self.labs_rest() {
            return Err(ProviderError::Unavailable {
                provider: LABS_SOURCE,
                retry_after: Some(wait),
            });
        }
        let read = self.read_scored_similar(artist_mbid, priority).await;
        if let Err(error) = &read {
            self.rest_labs_after(error, priority);
        }
        read
    }

    /// Whether ListenBrainz rests for longer than a person would wait, so a
    /// background call sent now would first wait the rest out.
    #[must_use]
    pub fn resting(&self) -> bool {
        self.executor.limiter().cooling_for() > USER_COOLDOWN_WAIT
    }

    /// How long labs reads still rest, if they do.
    pub fn labs_rest(&self) -> Option<Duration> {
        let until = (*self
            .labs_rests_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner))?;
        let left = until.saturating_sub(self.labs.now_ms());
        (left > 0).then(|| Duration::from_millis(u64::try_from(left).unwrap_or(0)))
    }

    /// Rest labs reads after `error`. A read our own pace turned down for a
    /// person says nothing about labs; a retired dataset rests longer, and
    /// lengthens a rest already running.
    fn rest_labs_after(&self, error: &ProviderError, priority: RequestPriority) {
        let rest = match error {
            ProviderError::Invalid { .. } => return,
            ProviderError::RateLimited { .. } if priority.is_user_facing() => return,
            ProviderError::Disabled { .. } => LABS_RETIRED_REST,
            _ => LABS_REST,
        };
        let until = self
            .labs
            .now_ms()
            .saturating_add(i64::try_from(rest.as_millis()).unwrap_or(i64::MAX));
        let mut rests = self
            .labs_rests_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if rests.is_some_and(|current| current >= until) {
            return;
        }
        *rests = Some(until);
        tracing::warn!(%error, rest_secs = rest.as_secs(), "ListenBrainz labs reads rest after a failed read");
    }

    /// One labs read, as [`Self::scored_similar_artists`] sends it.
    async fn read_scored_similar(
        &self,
        artist_mbid: &str,
        priority: RequestPriority,
    ) -> Result<Vec<ScoredSimilarArtist>, ProviderError> {
        let base = self
            .labs_base
            .as_ref()
            .ok_or_else(|| labs_invalid(UNUSABLE_LABS_ADDRESS))?;
        let request = Request::get(
            base,
            &["similar-artists", "json"],
            &[
                ("artist_mbids", artist_mbid),
                ("algorithm", SIMILAR_ARTISTS_ALGORITHM),
            ],
        )
        .map_err(|_| labs_invalid(UNUSABLE_LABS_ADDRESS))?
        .header("accept", "application/json");
        let reply = send_on(&self.labs, request, priority).await?;
        let rows = decode_from::<ScoredSimilarArtistsAnswer>(&reply, LABS_SOURCE)?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let mbid = row.artist_mbid.trim();
                if !crate::musicbrainz::is_valid_mbid(mbid)
                    || mbid.eq_ignore_ascii_case(artist_mbid)
                {
                    return None;
                }
                Some(ScoredSimilarArtist {
                    artist_mbid: mbid.to_owned(),
                    name: row.name,
                    score: row.score?,
                    reference_mbid: row.reference_mbid,
                })
            })
            .collect())
    }

    /// Listen and listener counts for artist MBIDs (`POST
    /// /1/popularity/artist`). The ids go once each, sorted, at most
    /// [`ARTIST_POPULARITY_BATCH`] a call. An id ListenBrainz does not know
    /// is in the map with no counts; an id missing from the answer is not
    /// in it. A 204 yields no rows with a note, and a malformed answer is a
    /// payload error, never "zero listeners".
    ///
    /// # Errors
    ///
    /// The typed failure of the first batch that failed.
    pub async fn artist_popularity(
        &self,
        artist_mbids: &[String],
        creds: &ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> Result<HashMap<String, ArtistPopularity>, ProviderError> {
        let mut unique = unique_trimmed(artist_mbids);
        unique.sort_unstable();
        let mut counts: HashMap<String, ArtistPopularity> = HashMap::new();
        for batch in unique.chunks(ARTIST_POPULARITY_BATCH) {
            let body = serde_json::json!({"artist_mbids": batch});
            // A read sent as POST: sending it twice is safe.
            let request = self
                .post(&["1", "popularity", "artist"], &body, creds)?
                .idempotent(true);
            let rows = self
                .read_unconfirmed::<ArtistPopularityAnswer>(request, priority)
                .await?
                .unwrap_or_default();
            for row in rows {
                let mbid = row.artist_mbid.trim();
                if mbid.is_empty() {
                    continue;
                }
                counts.insert(
                    mbid.to_owned(),
                    ArtistPopularity {
                        listen_count: row.total_listen_count,
                        listeners: row.total_user_count,
                    },
                );
            }
        }
        Ok(counts)
    }
}

/// One artist top-release-group row: a blank MBID or a missing count skips
/// it; the display names tolerate absence.
fn top_release_group(row: TopReleaseGroupRow) -> Option<TopReleaseGroup> {
    let mbid = row.release_group_mbid.trim();
    if mbid.is_empty() {
        return None;
    }
    let group = row.release_group.unwrap_or_default();
    let artist = row.artist.unwrap_or_default();
    Some(TopReleaseGroup {
        release_group_mbid: mbid.to_owned(),
        name: group.name.unwrap_or_default(),
        artist_name: artist.name.unwrap_or_default(),
        listen_count: row.total_listen_count?,
        listeners: row.total_user_count,
        primary_type: group.primary_type,
        first_release_date: group.date,
        credited_artist_mbids: artist
            .artists
            .map(|artists| {
                artists
                    .into_iter()
                    .filter_map(|credited| credited.artist_mbid)
                    .collect::<Vec<_>>()
            })
            // A credit that names no id says nothing about who is on it.
            .filter(|ids| !ids.is_empty()),
    })
}

/// One top-recording row: a non-blank title and a count are needed,
/// everything else is optional display data.
fn top_recording(row: TopRecordingRow) -> Option<TopRecording> {
    Some(TopRecording {
        title: row.recording_name?,
        artist_name: non_blank(row.artist_name).unwrap_or_default(),
        listen_count: row.total_listen_count?,
        recording_mbid: non_blank(row.recording_mbid),
        release_name: non_blank(row.release_name),
        release_mbid: non_blank(row.release_mbid),
    })
}

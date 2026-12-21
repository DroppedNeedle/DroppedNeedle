//! 30-second track and album previews and keyless artist top tracks via iTunes.
//!
//! The iTunes Search and Lookup APIs are keyless and paced through
//! [`ITunesClient`] at the `itunes` rate row. Search hits are verified against
//! the requested artist because a top hit can be a cover. The wire shapes, and
//! the dates they were verified on, are in `itunes/models.rs`.
//!
//! Preview URLs are short-lived; callers must resolve them just-in-time and
//! never cache them long-term. [`TopTrack`] intentionally omits `preview_url`
//! so popular-track lists are safe to cache.

use serde::{Deserialize, Serialize};

use crate::RequestPriority;
use crate::client::decode;
use crate::error::ProviderError;
use crate::itunes::ITunesClient;
use crate::itunes::models::{SongHit, SongSearch};

/// Preview length stamped on every result.
pub const PREVIEW_DURATION_S: u32 = 30;

// ---------------------------------------------------------------------------
// Normalized model
// ---------------------------------------------------------------------------

/// One provider-neutral 30s preview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewTrack {
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist_name: String,
    /// Short-lived preview URL: resolve just-in-time, never cache long-term.
    pub preview_url: String,
    /// Preview length in seconds (always 30 from iTunes).
    pub duration_s: Option<u32>,
    /// Position within its disc, when known.
    pub position: Option<i64>,
    /// The disc it is on, when known; none reads as disc 1.
    #[serde(default)]
    pub disc: Option<i64>,
}

/// One popular track from iTunes, safe to cache long-term: carries no
/// expiring preview URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopTrack {
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist_name: String,
    /// Album title, when iTunes sent one.
    pub album_title: Option<String>,
    /// Full track duration in seconds, when iTunes sent one.
    pub duration_s: Option<u32>,
}

// ---------------------------------------------------------------------------
// Pure matching
// ---------------------------------------------------------------------------

/// Loose comparison form: lowercase, ASCII alphanumerics only (casefold,
/// then strip everything outside `a-z0-9`).
pub fn norm(value: &str) -> String {
    value
        .chars()
        .flat_map(|c| c.to_lowercase())
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// Loose name match: both names must be non-empty, and either normalized form
/// must contain the other.
pub fn names_match(wanted: &str, got: &str) -> bool {
    if wanted.is_empty() || got.is_empty() {
        return false;
    }
    let a = norm(wanted);
    let b = norm(got);
    !a.is_empty() && (a.contains(&b) || b.contains(&a))
}

/// Unicode-preserving alphanumeric normalization for strict artist matching:
/// lowercase and keep only alphanumeric characters across all scripts.
fn norm_unicode(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Exact artist name match: both names must normalize to the same non-empty
/// Unicode alphanumeric string. Never matches substrings (`"Low"` does not
/// match `"Slowdive"`, `"Air"` does not match `"Air Supply"`).
#[must_use]
pub fn exact_name_match(wanted: &str, got: &str) -> bool {
    let a = norm_unicode(wanted);
    let b = norm_unicode(got);
    !a.is_empty() && a == b
}

/// Convert iTunes song hits into cache-safe [`TopTrack`]s, optionally
/// filtering by [`exact_name_match`] and deduplicating case-insensitively by
/// trimmed title up to `limit`.
fn dedup_top_tracks(hits: &[SongHit], strict_artist: Option<&str>, limit: usize) -> Vec<TopTrack> {
    let mut results = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for hit in hits {
        let hit_artist = hit.artist_name.trim();
        if let Some(wanted) = strict_artist
            && !exact_name_match(wanted, hit_artist)
        {
            continue;
        }
        let trimmed_title = hit.track_name.trim();
        if trimmed_title.is_empty() {
            continue;
        }
        let key = trimmed_title.to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let album_title = {
            let trimmed = hit.collection_name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let duration_s = hit
            .track_time_millis
            .and_then(|ms| (ms >= 0).then_some(ms / 1000))
            .and_then(|secs| u32::try_from(secs).ok());
        results.push(TopTrack {
            title: trimmed_title.to_owned(),
            artist_name: if hit_artist.is_empty() {
                strict_artist.unwrap_or("").to_owned()
            } else {
                hit_artist.to_owned()
            },
            album_title,
            duration_s,
        });
        if results.len() >= limit {
            break;
        }
    }
    results
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// Preview and keyless top-tracks client over [`ITunesClient`]. Built once
/// with the providers; cheap to clone.
#[derive(Debug, Clone)]
pub struct PreviewClient {
    itunes: ITunesClient,
}

impl PreviewClient {
    /// The client sending preview and top-track lookups through `itunes`.
    #[must_use]
    pub fn new(itunes: ITunesClient) -> Self {
        Self { itunes }
    }

    /// One iTunes song search, or `None` on a 404.
    async fn itunes_songs(
        &self,
        term: &str,
        limit: &str,
        priority: RequestPriority,
    ) -> Result<Option<SongSearch>, ProviderError> {
        let Some(reply) = self
            .itunes
            .search(
                &[("term", term), ("entity", "song"), ("limit", limit)],
                priority,
            )
            .await?
        else {
            return Ok(None);
        };
        decode(&reply).map(Some)
    }

    /// One track preview via iTunes. iTunes' top hit can be a cover, so the
    /// artist is verified with the loose name match before a hit is trusted.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn itunes_track_preview(
        &self,
        artist: &str,
        track: &str,
        priority: RequestPriority,
    ) -> Result<Option<PreviewTrack>, ProviderError> {
        let term = format!("{artist} {track}");
        let Some(page) = self.itunes_songs(&term, "5", priority).await? else {
            return Ok(None);
        };
        Ok(page
            .results
            .iter()
            .find_map(|hit| {
                let preview_url = hit.preview_url.as_ref()?;
                names_match(artist, &hit.artist_name).then_some((hit, preview_url))
            })
            .map(|(hit, preview_url)| PreviewTrack {
                title: hit.track_name.clone(),
                artist_name: hit.artist_name.clone(),
                preview_url: preview_url.to_string(),
                duration_s: Some(PREVIEW_DURATION_S),
                position: None,
                disc: hit.disc_number,
            }))
    }

    /// Ordered album previews via iTunes. Both the artist and the collection
    /// must loosely match, positions fall back to list order, and the results
    /// sort by position.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn itunes_album_tracks(
        &self,
        artist: &str,
        album: &str,
        limit: usize,
        priority: RequestPriority,
    ) -> Result<Vec<PreviewTrack>, ProviderError> {
        let term = format!("{artist} {album}");
        let Some(page) = self.itunes_songs(&term, "25", priority).await? else {
            return Ok(Vec::new());
        };
        let mut results = Vec::new();
        for hit in &page.results {
            let Some(preview_url) = hit.preview_url.as_ref() else {
                continue;
            };
            if !names_match(artist, &hit.artist_name) {
                continue;
            }
            if !names_match(album, &hit.collection_name) {
                continue;
            }
            let position = hit.track_number.or(Some(results.len() as i64 + 1));
            results.push(PreviewTrack {
                title: hit.track_name.clone(),
                artist_name: hit.artist_name.clone(),
                preview_url: preview_url.to_string(),
                duration_s: Some(PREVIEW_DURATION_S),
                position,
                disc: hit.disc_number,
            });
            if results.len() >= limit {
                break;
            }
        }
        results.sort_by_key(|track| track.position.unwrap_or(0));
        Ok(results)
    }

    /// An artist's popular tracks by exact Apple Music artist id
    /// (`GET /lookup?id={apple_music_artist_id}&entity=song`). Over-fetches
    /// so case-insensitive title deduplication still fills `limit`, and omits
    /// expiring preview URLs.
    ///
    /// Verified live against `itunes.apple.com/lookup?id=657515&entity=song&limit=5`
    /// on 2026-12-21 (`tests/fixtures/itunes/lookup_artist_radiohead.json`).
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn artist_top_tracks_by_id(
        &self,
        apple_music_artist_id: u64,
        limit: usize,
        priority: RequestPriority,
    ) -> Result<Vec<TopTrack>, ProviderError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rows = limit.saturating_mul(2).clamp(15, 50);
        let hits = self
            .itunes
            .lookup_artist_songs(apple_music_artist_id, rows, priority)
            .await?;
        Ok(dedup_top_tracks(&hits, None, limit))
    }

    /// An artist's popular tracks via iTunes song search filtered by
    /// [`exact_name_match`], deduplicated case-insensitively by title, and
    /// stripped of expiring preview URLs.
    ///
    /// # Errors
    ///
    /// The typed failure of the call or of its answer.
    pub async fn artist_top_tracks_strict(
        &self,
        artist: &str,
        limit: usize,
        priority: RequestPriority,
    ) -> Result<Vec<TopTrack>, ProviderError> {
        if limit == 0 || artist.trim().is_empty() {
            return Ok(Vec::new());
        }
        let rows = limit.saturating_mul(3).clamp(25, 50).to_string();
        let Some(reply) = self
            .itunes
            .search(
                &[
                    ("term", artist),
                    ("media", "music"),
                    ("entity", "song"),
                    ("limit", rows.as_str()),
                ],
                priority,
            )
            .await?
        else {
            return Ok(Vec::new());
        };
        let page: SongSearch = decode(&reply)?;
        Ok(dedup_top_tracks(&page.results, Some(artist), limit))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{TopTrack, exact_name_match};
    use crate::test_support::ScriptedWire;
    use crate::{ProviderEndpoints, Providers, RequestPriority};

    const SEARCH: &str = "https://itunes.apple.com/search";
    const LOOKUP: &str = "https://itunes.apple.com/lookup";
    /// Radiohead top tracks (`GET /lookup?id=657515&entity=song&limit=5`), verified 2026-12-21.
    const LOOKUP_ARTIST_RADIOHEAD: &str =
        include_str!("../../tests/fixtures/itunes/lookup_artist_radiohead.json");

    fn providers(wire: &Arc<ScriptedWire>) -> Providers {
        Providers::unpaced_at(
            wire.clone(),
            ProviderEndpoints {
                itunes: SEARCH.to_owned(),
                ..ProviderEndpoints::closed()
            },
        )
    }

    fn asked(wire: &ScriptedWire) -> Vec<String> {
        wire.sent()
            .iter()
            .map(|sent| sent.url.path().to_owned())
            .collect()
    }

    #[test]
    fn exact_name_match_rejects_substrings_and_preserves_unicode() {
        assert!(!exact_name_match("Low", "Slowdive"));
        assert!(!exact_name_match("Air", "Air Supply"));
        assert!(!exact_name_match("Air Supply", "Air"));
        assert!(exact_name_match("宇多田ヒカル", "宇多田ヒカル"));
        assert!(exact_name_match("Radiohead", "radiohead"));
        assert!(exact_name_match("R.E.M.", "REM"));
        assert!(exact_name_match("Кино", "кино"));
        assert!(!exact_name_match("!!!", "???"));
        assert!(!exact_name_match("", "Radiohead"));
    }

    #[tokio::test]
    async fn artist_top_tracks_by_id_decodes_dedups_and_omits_preview_url() {
        let wire = Arc::new(ScriptedWire::new());
        wire.answer(LOOKUP, 200, &[], LOOKUP_ARTIST_RADIOHEAD);
        let tracks = providers(&wire)
            .previews
            .artist_top_tracks_by_id(657_515, 5, RequestPriority::UserInitiated)
            .await
            .expect("top tracks");
        assert_eq!(asked(&wire), ["/lookup"]);
        assert_eq!(wire.sent()[0].query("id").as_deref(), Some("657515"));
        assert_eq!(wire.sent()[0].query("entity").as_deref(), Some("song"));
        assert_eq!(
            tracks,
            vec![
                TopTrack {
                    title: "Creep".to_owned(),
                    artist_name: "Radiohead".to_owned(),
                    album_title: Some("Pablo Honey".to_owned()),
                    duration_s: Some(238),
                },
                TopTrack {
                    title: "Karma Police".to_owned(),
                    artist_name: "Radiohead".to_owned(),
                    album_title: Some("OK Computer".to_owned()),
                    duration_s: Some(264),
                },
                TopTrack {
                    title: "High and Dry".to_owned(),
                    artist_name: "Radiohead".to_owned(),
                    album_title: Some("The Bends".to_owned()),
                    duration_s: Some(257),
                },
                TopTrack {
                    title: "Fake Plastic Trees".to_owned(),
                    artist_name: "Radiohead".to_owned(),
                    album_title: Some("The Bends".to_owned()),
                    duration_s: Some(290),
                },
            ]
        );
        let encoded = serde_json::to_string(&tracks).expect("serializes");
        assert!(!encoded.contains("preview_url"));
        assert!(!encoded.contains("audio-ssl"));
    }

    #[tokio::test]
    async fn artist_top_tracks_strict_filters_non_exact_artists() {
        let wire = Arc::new(ScriptedWire::new());
        let body = serde_json::json!({
            "resultCount": 3,
            "results": [
                {
                    "wrapperType": "track",
                    "trackId": 1,
                    "trackName": "Alison",
                    "trackTimeMillis": 231_000,
                    "previewUrl": "https://audio-ssl.itunes.apple.com/1.m4a",
                    "artistName": "Slowdive",
                    "collectionName": "Souvlaki"
                },
                {
                    "wrapperType": "track",
                    "trackId": 2,
                    "trackName": "Lullaby",
                    "trackTimeMillis": 586_000,
                    "previewUrl": "https://audio-ssl.itunes.apple.com/2.m4a",
                    "artistName": "Low",
                    "collectionName": "I Could Live in Hope"
                },
                {
                    "wrapperType": "track",
                    "trackId": 3,
                    "trackName": "lullaby",
                    "trackTimeMillis": 586_000,
                    "previewUrl": "https://audio-ssl.itunes.apple.com/3.m4a",
                    "artistName": "LOW",
                    "collectionName": "I Could Live in Hope"
                }
            ]
        })
        .to_string();
        wire.answer(SEARCH, 200, &[], body);
        let tracks = providers(&wire)
            .previews
            .artist_top_tracks_strict("Low", 5, RequestPriority::UserInitiated)
            .await
            .expect("strict search");
        assert_eq!(asked(&wire), ["/search"]);
        assert_eq!(wire.sent()[0].query("media").as_deref(), Some("music"));
        assert_eq!(wire.sent()[0].query("entity").as_deref(), Some("song"));
        assert_eq!(
            tracks,
            vec![TopTrack {
                title: "Lullaby".to_owned(),
                artist_name: "Low".to_owned(),
                album_title: Some("I Could Live in Hope".to_owned()),
                duration_s: Some(586),
            }]
        );
    }
}

//! Curated multi-tag Sound explorer (`GET /api/v3/sound/tags` and
//! `GET /api/v3/sound/tags/tracks`).

use std::collections::HashSet;

use droppedneedle_auth::Principal;
use droppedneedle_library::sound::{CuratedSoundTag, SoundViewScope};

use super::map::hydrate_tracks;
use super::models::{
    SoundTagSummary, SoundTagTracksQuery, SoundTagTracksResponse, SoundTaggedTrackItem,
    SoundTagsQuery, SoundTagsResponse,
};
use super::{SoundApiError, SoundDeps};
use crate::discover::skips::SkipProfile;

/// Parse a CSV list of unique [`CuratedSoundTag`] slugs enforcing `min..=max`.
pub(super) fn parse_tag_csv(
    raw: &str,
    min: usize,
    max: usize,
    field: &str,
) -> Result<Vec<CuratedSoundTag>, SoundApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        if min == 0 {
            return Ok(Vec::new());
        }
        return Err(SoundApiError::InvalidInput(format!(
            "{field} must list between {min} and {max} sound tags"
        )));
    }
    let mut tags = Vec::new();
    let mut seen = HashSet::new();
    for piece in trimmed.split(',') {
        let slug = piece.trim();
        if slug.is_empty() {
            return Err(SoundApiError::InvalidInput(format!(
                "{field} contains an empty tag entry"
            )));
        }
        let Some(tag) = CuratedSoundTag::from_slug(slug) else {
            return Err(SoundApiError::InvalidInput(format!(
                "unknown sound tag: {slug}"
            )));
        };
        if !seen.insert(tag) {
            return Err(SoundApiError::InvalidInput(format!(
                "duplicate sound tag: {slug}"
            )));
        }
        tags.push(tag);
    }
    if tags.len() < min || tags.len() > max {
        return Err(SoundApiError::InvalidInput(format!(
            "{field} must list between {min} and {max} unique sound tags"
        )));
    }
    Ok(tags)
}

/// Map calibrated geometric-mean lift (`>= 1.0`) smoothly into `1..=100`.
fn lift_score_pct(lift: f32) -> u8 {
    (100.0 * (1.0 - (-lift.max(0.0) / 1.5).exp()))
        .round()
        .clamp(1.0, 100.0) as u8
}

/// `GET /api/v3/sound/tags?view=mine|server&selected=<0..=3 csv>`.
pub(super) async fn tags_summary(
    deps: &SoundDeps,
    caller: &Principal,
    query: &SoundTagsQuery,
) -> Result<SoundTagsResponse, SoundApiError> {
    let selected = match query.selected.as_deref() {
        Some(raw) => parse_tag_csv(raw, 0, 3, "selected")?,
        None => Vec::new(),
    };
    let scope = query.view.unwrap_or(SoundViewScope::Mine);
    deps.require_enabled()?;

    let selected_owned = selected.clone();
    let (total_analysed_tracks, matching_tracks, counts) = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let total = if selected_owned.is_empty() {
                None
            } else {
                Some(
                    index
                        .tracks()
                        .iter()
                        .filter(|t| allow.allows(t.album_idx))
                        .count() as u32,
                )
            };
            let (matching, counts) = index.tag_counts(&selected_owned, allow);
            (total.unwrap_or(matching), matching, counts)
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    let tags = counts
        .into_iter()
        .map(|entry| SoundTagSummary {
            tag: entry.tag,
            slug: entry.tag.slug().to_owned(),
            label: entry.tag.label().to_owned(),
            count: entry.count,
        })
        .collect();

    Ok(SoundTagsResponse {
        total_analysed_tracks,
        selected,
        matching_tracks,
        tags,
    })
}

/// `GET /api/v3/sound/tags/tracks?tags=<1..=3 csv>&view=mine|server&limit=`.
pub(super) async fn tags_tracks(
    deps: &SoundDeps,
    caller: &Principal,
    query: &SoundTagTracksQuery,
) -> Result<SoundTagTracksResponse, SoundApiError> {
    let selected = parse_tag_csv(&query.tags, 1, 3, "tags")?;
    let limit = match query.limit {
        None => 50,
        Some(n) if (1..=100).contains(&n) => n,
        Some(_) => {
            return Err(SoundApiError::InvalidInput(
                "limit must be between 1 and 100".to_owned(),
            ));
        }
    };
    let scope = query.view.unwrap_or(SoundViewScope::Mine);
    deps.require_enabled()?;

    let skips = SkipProfile::load(&deps.db, caller.user_id(), deps.clock.now_ms()).await?;
    let hits = deps
        .sound_search
        .tags_tracks(caller, scope, selected.clone(), skips.rested, limit)
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    let hit_ids: Vec<String> = hits.iter().map(|h| h.track_id.clone()).collect();
    let mut hydrated = hydrate_tracks(deps, caller, scope, &hit_ids).await?;

    let mut tracks = Vec::with_capacity(hits.len());
    for hit in hits {
        let Some(item) = hydrated.remove(&hit.track_id) else {
            continue;
        };
        tracks.push(SoundTaggedTrackItem {
            track_id: item.track_id,
            album_id: item.album_id,
            artist_id: item.artist_id,
            title: item.title,
            artist_name: item.artist_name,
            album_title: item.album_title,
            duration_seconds: item.duration_seconds,
            track_number: item.track_number,
            disc_number: item.disc_number,
            art_missing: item.art_missing,
            place: item.place,
            playable: item.playable,
            score_pct: lift_score_pct(hit.score),
        });
    }

    Ok(SoundTagTracksResponse {
        tags: selected,
        tracks,
    })
}

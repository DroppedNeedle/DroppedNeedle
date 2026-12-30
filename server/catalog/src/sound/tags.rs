//! Curated multi-tag Sound explorer (`GET /api/v3/sound/tags` and
//! `GET /api/v3/sound/tags/tracks`).

use std::collections::HashSet;

use droppedneedle_auth::Principal;
use droppedneedle_library::sound::{CuratedSoundTag, SoundViewScope};

use super::map::hydrate_tracks;
use super::mastering::prefer_best_mastered_copies_where;
use super::models::{
    SoundTagSummary, SoundTagTracksQuery, SoundTagTracksResponse, SoundTaggedTrackItem,
    SoundTagsQuery, SoundTagsResponse,
};
use super::{SoundApiError, SoundDeps};
use crate::discover::feedback::Feedback;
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
                        .enumerate()
                        .filter(|&(at, t)| allow.allows_track_at(at, t.album_idx))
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

    let now_ms = deps.clock.now_ms();
    let skips = SkipProfile::load(&deps.db, caller.user_id(), now_ms).await?;
    let feedback = Feedback::load(&deps.db, caller.user_id(), now_ms).await?;

    let selected_owned = selected.clone();
    let fetch_limit = (limit * 2).min(200);
    let skips_for_cpu = skips.clone();
    let feedback_for_cpu = feedback.clone();

    let hits = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let raw_hits =
                index.track_tags_query(&selected_owned, allow, &skips_for_cpu.rested, fetch_limit);
            raw_hits
                .into_iter()
                .filter(|hit| {
                    let Some(track) = index.track(&hit.track_id) else {
                        return false;
                    };
                    let album = index.album(track.album_idx);
                    let artist_mbid = index
                        .track_artist_mbid(track)
                        .or_else(|| index.artist(album.artist_idx).mbid.as_deref());
                    !feedback_for_cpu.hides_album(album.release_group_mbid.as_deref(), artist_mbid)
                })
                .take(limit)
                .collect::<Vec<_>>()
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    let hit_ids: Vec<String> = hits.iter().map(|h| h.track_id.clone()).collect();
    let upgraded_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        scope,
        now_ms,
        hit_ids,
        false,
        |cand| {
            !skips.is_rested(cand.candidate_track_id)
                && !feedback.hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;
    let mut hydrated = hydrate_tracks(deps, caller, scope, &upgraded_ids).await?;

    let mut tracks = Vec::with_capacity(hits.len());
    for (hit, chosen_id) in hits.into_iter().zip(upgraded_ids) {
        let Some(item) = hydrated.remove(&chosen_id) else {
            continue;
        };
        tracks.push(SoundTaggedTrackItem {
            track: item,
            score_pct: lift_score_pct(hit.score),
        });
    }

    Ok(SoundTagTracksResponse {
        tags: selected,
        tracks,
    })
}

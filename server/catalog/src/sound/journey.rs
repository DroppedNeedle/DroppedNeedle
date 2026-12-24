//! A-to-B Sonic Journeys (`POST /api/v3/sound/journey`).

use droppedneedle_auth::Principal;
use droppedneedle_library::sound::SoundViewScope;

use super::map::hydrate_tracks;
use super::models::{JourneyRequest, JourneyResponse, JourneyStepItem};
use super::{SoundApiError, SoundDeps};
use crate::discover::skips::SkipProfile;

/// Build an A-to-B sonic journey pre-filtered by caller's [`AlbumAllow`] and
/// excluding caller's private rested tracks on interior steps.
pub(super) async fn journey(
    deps: &SoundDeps,
    caller: &Principal,
    req: &JourneyRequest,
) -> Result<JourneyResponse, SoundApiError> {
    let from_id = req.from_track_id.trim();
    let to_id = req.to_track_id.trim();
    if from_id.is_empty() || to_id.is_empty() {
        return Err(SoundApiError::InvalidInput(
            "from_track_id and to_track_id must be non-empty".to_owned(),
        ));
    }
    let requested_steps = match req.steps {
        None => 7,
        Some(n) if (3..=30).contains(&n) => n,
        Some(_) => {
            return Err(SoundApiError::InvalidInput(
                "steps must be between 3 and 30".to_owned(),
            ));
        }
    };
    let scope = req.view.unwrap_or(SoundViewScope::Mine);

    deps.require_enabled()?;
    let skips = SkipProfile::load(&deps.db, caller.user_id(), deps.clock.now_ms()).await?;

    let from_owned = from_id.to_owned();
    let to_owned = to_id.to_owned();

    let path = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let from_track = index.track(&from_owned)?;
            let to_track = index.track(&to_owned)?;
            if scope == SoundViewScope::Mine
                && (!allow.allows(from_track.album_idx) || !allow.allows(to_track.album_idx))
            {
                return None;
            }
            index.journey(&from_owned, &to_owned, allow, requested_steps, &|track| {
                skips.is_rested(&track.track_id)
            })
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?
        .ok_or(SoundApiError::NotFound)?;

    let track_ids: Vec<String> = path.steps.iter().map(|s| s.track_id.clone()).collect();
    let mut hydrated = hydrate_tracks(deps, caller, scope, &track_ids).await?;

    let mut steps = Vec::with_capacity(path.steps.len());
    let mut smoothness_sum = 0u32;
    let mut smoothness_count = 0u32;
    for step in path.steps {
        let Some(item) = hydrated.remove(&step.track_id) else {
            continue;
        };
        if let Some(pct) = step.smoothness_pct {
            smoothness_sum += u32::from(pct);
            smoothness_count += 1;
        }
        steps.push(JourneyStepItem {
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
            hop_distance: step.hop_distance,
            smoothness_pct: step.smoothness_pct,
        });
    }

    let avg_smoothness_pct = (smoothness_count > 0)
        .then(|| ((f64::from(smoothness_sum) / f64::from(smoothness_count)).round()) as u8);

    Ok(JourneyResponse {
        steps,
        requested_steps,
        avg_smoothness_pct,
        weakest_hop_index: path.weakest_hop_index,
        max_hop_distance: path.max_hop_distance,
    })
}

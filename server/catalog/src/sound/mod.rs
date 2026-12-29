//! Sound Hub API (`/api/v3/sound/*`), Similar Albums by Ear
//! (`/api/v3/library/albums/{id}/similar-by-ear`), and stateless Queue DJs.
//!
//! All acoustic queries delegate to `droppedneedle_library::sound::SoundSearch`
//! (never querying raw sound vectors directly). Every library SQL read in
//! [`sql`] is a `MineRule` family enforcing the caller's view.

pub mod alchemy;
pub mod dj;
mod dj_extra;
mod dj_lineage;
mod dj_scout;
pub mod handlers;
pub mod journey;
pub mod map;
pub(crate) mod mastering;
pub mod models;
pub(crate) mod sql;
pub mod tags;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use droppedneedle_auth::Principal;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::runtime_config::secret_sections::YouTubeConnection;
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
use droppedneedle_kernel::runtime_config::{Live, Plain};
use droppedneedle_library::sound::{
    SOUND_ANALYSIS_OFF, SOUND_ANALYSIS_UNREADABLE, SoundError, SoundSearch, SoundViewScope,
};

use crate::artwork::ArtworkService;
use crate::discover::clock::{
    ClockError, ClockSound, read_clock_for_user, read_right_now_for_user, read_taste_drift_for_user,
};
use crate::discover::due::Due;
use crate::local::store::LocalCatalog;
use crate::local::stores::StoreError;
use crate::local::view::LibraryView;
use crate::year::ServerZone;

pub use handlers::routes;
pub use models::{
    AlchemyNovelty, AlchemyRequest, AlchemyResponse, AlchemyTrackItem, ArcDirection,
    ClockMixTrackView, ClockRightNowRequest, ClockRightNowResponse, ClockTimeMixView,
    DjDiscoverTrack, DjDrift, DjFamiliarity, DjPick, DjPickKind, DjPicksRequest, DjPicksResponse,
    JourneyRequest, JourneyResponse, JourneyStepItem, LockedJourneyHop, QueueDjMode,
    RerollHopRequest, RerollHopResponse, SimilarAlbumByEarItem, SimilarAlbumsByEarQuery,
    SimilarAlbumsByEarResponse, SoundClockQuery, SoundClockResponse, SoundClockSlotView,
    SoundMapAlbumDetail, SoundMapAlbumTrackPoint, SoundMapAlbumTracksResponse,
    SoundMapInspectRequest, SoundMapInspectResponse, SoundMapRegion, SoundMapResponse,
    SoundMapTracksRequest, SoundMapTracksResponse, SoundStatusResponse, SoundStatusState,
    SoundTagSummary, SoundTagTracksQuery, SoundTagTracksResponse, SoundTaggedTrackItem,
    SoundTagsQuery, SoundTagsResponse, SoundTrackItem, SoundViewQuery, TasteDriftEra,
    TasteDriftResponse,
};

/// Cached generation-keyed `ALBUM_DR_SCORES` map for instant Sound Map loads.
pub type AlbumDrCache = Arc<Mutex<Option<(u64, Arc<HashMap<String, f32>>)>>>;

/// Shared concrete dependencies for Sound Hub & Queue DJ routes.
#[derive(Clone)]
pub struct SoundDeps {
    /// Application SQLite database.
    pub db: Db,
    /// Commit-generation watch receiver for invalidating cached aggregates.
    pub commits: tokio::sync::watch::Receiver<u64>,
    /// Commit-generation-keyed cache of per-album mean measured DR scores.
    pub album_dr_cache: AlbumDrCache,
    /// Local catalog queries (`stats`, `current_album`, `release_groups_with_art`).
    pub catalog: LocalCatalog,
    /// Cover artwork service for refined `art_missing` detection.
    pub covers: ArtworkService,
    /// Shared in-memory acoustic index & 2D Sound Map service.
    pub sound_search: SoundSearch,
    /// Live sound analysis switch (fail-closed when unreadable).
    pub sound_analysis: Live<SoundAnalysisSettings>,
    /// Live YouTube playback switch for Scout Tier 1 vs Tier 2 selection.
    pub youtube: Live<YouTubeConnection>,
    /// Kernel wall clock.
    pub clock: Arc<dyn Clock>,
    /// Server default timezone for Listening Clock fallback.
    pub timezone: ServerZone,
    /// Discover background job scheduler for persisting stale Listening Clock mixes.
    pub due: Arc<Due>,
}

impl SoundDeps {
    /// Read sound analysis settings fail-closed.
    pub(crate) fn read_sound_settings(
        &self,
    ) -> Result<Arc<Plain<SoundAnalysisSettings>>, SoundApiError> {
        self.sound_analysis
            .read()
            .ok_or(SoundApiError::SettingsUnreadable)
    }

    /// Require sound analysis to be switched on (fail-closed when unreadable).
    pub(crate) fn require_enabled(&self) -> Result<(), SoundApiError> {
        let settings = self.read_sound_settings()?;
        if settings.sound_analysis_enabled {
            Ok(())
        } else {
            Err(SoundApiError::SoundOff)
        }
    }
}

/// Service-level failures mapped onto [`ApiError`] at the handler boundary.
#[derive(Debug)]
pub enum SoundApiError {
    /// Sound analysis is switched off.
    SoundOff,
    /// Sound analysis settings could not be read.
    SettingsUnreadable,
    /// Bad caller input (user-facing message).
    InvalidInput(String),
    /// Unknown or unanalysed target resource.
    NotFound,
    /// Database busy (maps to 503 `SERVER_BUSY`).
    Busy(String),
    /// Internal failure (cause logged only).
    Internal(String),
}

impl From<DbError> for SoundApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::Busy { operation, .. } => Self::Busy(operation.to_owned()),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<StoreError> for SoundApiError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::Busy(operation) => Self::Busy(operation),
            StoreError::Internal(cause) => Self::Internal(cause),
        }
    }
}

impl From<SoundError> for SoundApiError {
    fn from(err: SoundError) -> Self {
        match err {
            SoundError::Busy(operation) => Self::Busy(operation),
            SoundError::Failed(cause) => Self::Internal(cause),
        }
    }
}

impl From<ClockError> for SoundApiError {
    fn from(err: ClockError) -> Self {
        match err {
            ClockError::InvalidTimezone(msg) => Self::InvalidInput(msg),
            ClockError::Db(db) => Self::from(db),
            ClockError::Sound(sound) => Self::from(sound),
        }
    }
}

impl From<SoundApiError> for ApiError {
    fn from(err: SoundApiError) -> Self {
        match err {
            SoundApiError::SoundOff => ApiError::new(
                StatusCode::CONFLICT,
                SOUND_ANALYSIS_OFF,
                "Sound analysis is off. An admin can turn it on in Settings > Library.",
            ),
            SoundApiError::SettingsUnreadable => ApiError::new(
                StatusCode::CONFLICT,
                SOUND_ANALYSIS_UNREADABLE,
                "The sound analysis settings could not be read. An admin needs to save them again.",
            ),
            SoundApiError::InvalidInput(message) => ApiError::invalid_input(message),
            SoundApiError::NotFound => ApiError::not_found(),
            SoundApiError::Busy(operation) => {
                ApiError::unavailable(Unavailable::ServerBusy, operation)
            }
            SoundApiError::Internal(cause) => ApiError::internal(cause),
        }
    }
}

/// `GET /api/v3/sound/clock?tz=<iana>`: evaluates the caller's strictly private
/// Listening Clock (`S2-5`), hydrating playable track metadata for top-level
/// `mixes`, and nudges background `discover.mixes` persistence when
/// `result.needs_rebuild` is true (never when an explicit `?tz=` preview
/// override is passed).
pub(crate) async fn clock(
    deps: &SoundDeps,
    caller: &Principal,
    query: &SoundClockQuery,
) -> Result<SoundClockResponse, SoundApiError> {
    let settings = deps.read_sound_settings()?;
    let sound = if settings.sound_analysis_enabled {
        match deps.sound_search.index_snapshot().await? {
            Some(index) => ClockSound::Index(index),
            None => ClockSound::Off,
        }
    } else {
        ClockSound::Off
    };
    let view = LibraryView::mine(caller);
    let now_ms = deps.clock.now_ms();
    let result = read_clock_for_user(
        &deps.db,
        &view,
        sound,
        &deps.timezone,
        query.tz.as_deref(),
        now_ms,
    )
    .await?;

    // Never trigger a SQLite background write on API-key (including `ReadOnly`)
    // GET requests; interactive sessions use cooled-down `nudge_mixes_from_read`.
    if result.needs_rebuild && caller.api_key_id().is_none() {
        deps.due.nudge_mixes_from_read(caller.user_id()).await;
    }

    let mut all_track_ids: Vec<String> = Vec::new();
    for slot in &result.clock.slots {
        if let Some(mix) = &slot.mix {
            for track in &mix.tracks {
                all_track_ids.push(track.local_track_id.clone());
            }
        }
    }
    let hydrated = map::hydrate_tracks(deps, caller, SoundViewScope::Mine, &all_track_ids).await?;

    let mut slots: Vec<SoundClockSlotView> = Vec::with_capacity(result.clock.slots.len());
    let mut mixes: Vec<ClockTimeMixView> = Vec::new();
    for slot in result.clock.slots {
        slots.push(SoundClockSlotView {
            slot: slot.slot,
            play_count: slot.play_count,
            distinct_tracks: slot.distinct_tracks,
            active: slot.active,
            top_tags: slot.top_tags,
        });
        let Some(mix) = slot.mix else {
            continue;
        };
        let tracks: Vec<ClockMixTrackView> = mix
            .tracks
            .into_iter()
            .filter_map(|track| {
                let item = hydrated.get(&track.local_track_id)?;
                Some(ClockMixTrackView {
                    kind: track.kind,
                    track: item.clone(),
                })
            })
            .collect();
        if !tracks.is_empty() {
            mixes.push(ClockTimeMixView {
                id: mix.id,
                slot: mix.slot,
                name: mix.name,
                day: mix.day,
                top_tags: mix.top_tags,
                tracks,
            });
        }
    }

    Ok(SoundClockResponse {
        status: result.clock.status,
        timezone: result.clock.timezone,
        current_slot: result.clock.current_slot,
        hourly_plays: result.clock.hourly_plays.to_vec(),
        slots,
        mixes,
        rested_track_count: result.clock.rested_track_count,
    })
}

/// `POST /api/v3/sound/clock/right-now`: strictly private (`S2-5`) continuous
/// circadian radio centered on the caller's exact current local hour. Playable
/// as soon as the caller has >= 20 analysed plays, even in `Steady` state.
pub(crate) async fn clock_right_now(
    deps: &SoundDeps,
    caller: &Principal,
    body: &ClockRightNowRequest,
) -> Result<ClockRightNowResponse, SoundApiError> {
    let limit = match body.limit {
        None => 25,
        Some(n) if (10..=50).contains(&n) => n,
        Some(_) => {
            return Err(SoundApiError::InvalidInput(
                "limit must be between 10 and 50".to_owned(),
            ));
        }
    };
    deps.require_enabled()?;
    let sound = match deps.sound_search.index_snapshot().await? {
        Some(index) => ClockSound::Index(index),
        None => ClockSound::Off,
    };
    let view = LibraryView::mine(caller);
    let now_ms = deps.clock.now_ms();
    let mix = read_right_now_for_user(
        &deps.db,
        &view,
        sound,
        &deps.timezone,
        body.tz.as_deref(),
        now_ms,
        limit,
    )
    .await?;

    let ids: Vec<String> = mix
        .tracks
        .iter()
        .map(|track| track.local_track_id.clone())
        .collect();
    let hydrated = map::hydrate_tracks(deps, caller, SoundViewScope::Mine, &ids).await?;
    let tracks: Vec<ClockMixTrackView> = mix
        .tracks
        .into_iter()
        .filter_map(|track| {
            let item = hydrated.get(&track.local_track_id)?;
            Some(ClockMixTrackView {
                kind: track.kind,
                track: item.clone(),
            })
        })
        .collect();

    Ok(ClockRightNowResponse {
        timezone: mix.timezone,
        local_hour: mix.local_hour,
        current_slot: mix.current_slot,
        top_tags: mix.top_tags,
        tracks,
    })
}

/// `GET /api/v3/sound/clock/drift?tz=<iana>`: strictly private (`S2-5`)
/// quarterly taste-drift eras projected onto the caller's 2D Sound Map.
pub(crate) async fn clock_drift(
    deps: &SoundDeps,
    caller: &Principal,
    query: &SoundClockQuery,
) -> Result<TasteDriftResponse, SoundApiError> {
    deps.require_enabled()?;
    let index = deps.sound_search.index_snapshot().await?;
    let map_albums: Vec<(u32, u16, u16)> = match index.as_ref() {
        Some(idx) => match deps
            .sound_search
            .map_for_view(caller, SoundViewScope::Mine)
            .await?
        {
            Some(proj) => proj
                .album_ids
                .iter()
                .zip(proj.xs.iter().copied())
                .zip(proj.ys.iter().copied())
                .filter_map(|((album_id, x), y)| {
                    let album_idx = idx.album_index(album_id)?;
                    Some((album_idx, x, y))
                })
                .collect(),
            None => Vec::new(),
        },
        None => Vec::new(),
    };
    let sound = match index {
        Some(idx) => ClockSound::Index(idx),
        None => ClockSound::Off,
    };
    let view = LibraryView::mine(caller);
    let now_ms = deps.clock.now_ms();
    let trail = read_taste_drift_for_user(
        &deps.db,
        &view,
        sound,
        map_albums,
        &deps.timezone,
        query.tz.as_deref(),
        now_ms,
    )
    .await?;

    let all_sample_ids: Vec<String> = trail
        .eras
        .iter()
        .flat_map(|era| era.sample_track_ids.iter().cloned())
        .collect();
    let hydrated = map::hydrate_tracks(deps, caller, SoundViewScope::Mine, &all_sample_ids).await?;

    let eras = trail
        .eras
        .into_iter()
        .map(|era| {
            let sample_tracks = era
                .sample_track_ids
                .into_iter()
                .filter_map(|id| hydrated.get(&id).cloned())
                .collect();
            TasteDriftEra {
                label: era.label,
                start_ms: era.start_ms,
                end_ms: era.end_ms,
                play_count: era.play_count,
                x: era.x,
                y: era.y,
                top_tags: era.top_tags,
                sample_tracks,
            }
        })
        .collect();

    Ok(TasteDriftResponse {
        timezone: trail.timezone,
        eras,
    })
}

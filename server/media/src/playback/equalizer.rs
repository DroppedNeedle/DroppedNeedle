//! Portable equalizer curves saved by a listener. Gain applied to an output
//! device and the switch that enables its equalizer stay on the device.

use std::collections::HashSet;

use axum::{Json, extract::State};
use droppedneedle_auth::User;
use droppedneedle_kernel::{
    db::{DbError, fold_text},
    error::{ApiError, Unavailable},
    extract::ValidJson,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::PlaybackDeps;

/// A portable rule for selecting a preset.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize, ToSchema)]
#[serde(
    tag = "scope",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum EqualizerTarget {
    Default,
    Track(String),
    Playlist(String),
    Album(String),
    Genre(EqualizerGenre),
}

/// Genre key and optional position in the listener's priority order.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize, ToSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum EqualizerGenre {
    Unranked(String),
    Ranked {
        name: String,
        /// Smaller values win. An unranked genre comes after ranked genres.
        #[schema(minimum = 1, maximum = 256)]
        priority: u16,
    },
}

impl EqualizerGenre {
    fn name(&self) -> &str {
        match self {
            Self::Unranked(name) | Self::Ranked { name, .. } => name,
        }
    }

    fn rank(&self) -> u16 {
        match self {
            Self::Unranked(_) => u16::MAX,
            Self::Ranked { priority, .. } => *priority,
        }
    }
}

impl EqualizerTarget {
    fn valid(&self) -> bool {
        match self {
            Self::Default => true,
            Self::Track(id) | Self::Playlist(id) | Self::Album(id) => valid_key(id),
            Self::Genre(genre) => {
                valid_key(genre.name())
                    && !fold_text(genre.name()).is_empty()
                    && match genre {
                        EqualizerGenre::Unranked(_) => true,
                        EqualizerGenre::Ranked { priority, .. } => (1..=256).contains(priority),
                    }
            }
        }
    }

    fn priority(
        &self,
        context: &EqualizerContext<'_>,
        genres: &[String],
    ) -> Option<(u8, u16, usize)> {
        match self {
            Self::Track(id) if id == &context.track_id => Some((0, 0, 0)),
            Self::Track(id) if context.track_aliases.contains(id) => Some((0, 1, 0)),
            Self::Playlist(id) if context.playlist_id == Some(id.as_str()) => Some((1, 0, 0)),
            Self::Album(id) if id == &context.album_id => Some((2, 0, 0)),
            Self::Album(id) if context.album_aliases.contains(id) => Some((2, 1, 0)),
            Self::Genre(genre) => {
                let key = fold_text(genre.name());
                genres
                    .iter()
                    .position(|name| *name == key)
                    .map(|position| (3, genre.rank(), position))
            }
            Self::Default => Some((4, 0, 0)),
            _ => None,
        }
    }
}

fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.len() <= 256
        && !value.chars().any(char::is_control)
}

/// One named curve on the fixed ten-band equalizer.
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct EqualizerPreset {
    /// Stable UUID chosen by the client.
    pub id: String,
    /// Display name, from 1 to 64 characters, without surrounding whitespace.
    pub name: String,
    /// Gain in dB (-12 through +12) at 31, 62, 125, 250, 500, 1000, 2000,
    /// 4000, 8000 and 16000 Hz, in that order.
    #[schema(min_items = 10, max_items = 10)]
    pub gains_db: [f64; 10],
    /// Omit to retain the rules for this preset. Send an empty list to remove them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<Vec<EqualizerTarget>>,
}

/// The caller's complete preset list. Save the revision read with the list.
/// A new account has an empty list and a null revision.
#[derive(Debug, Default, Deserialize, Serialize, ToSchema)]
pub struct EqualizerPresets {
    /// Opaque revision, or null to create a list for the first time.
    pub revision: Option<String>,
    /// Up to 32 presets, in the listener's chosen order.
    #[schema(max_items = 32)]
    pub presets: Vec<EqualizerPreset>,
}

impl EqualizerPresets {
    pub(super) fn validate(&self) -> Result<(), PresetError> {
        if self.presets.len() > 32 {
            return Err(PresetError::Invalid("Save at most 32 equalizer presets."));
        }
        let mut ids = HashSet::new();
        let mut targets = HashSet::new();
        for preset in &self.presets {
            let id = uuid::Uuid::parse_str(&preset.id)
                .map_err(|_| PresetError::Invalid("Each preset needs a UUID."))?;
            if id.to_string() != preset.id || !ids.insert(id) {
                return Err(PresetError::Invalid(
                    "Use a distinct lowercase, hyphenated UUID for each preset.",
                ));
            }
            if preset.name.trim() != preset.name
                || preset.name.is_empty()
                || preset.name.chars().count() > 64
                || preset.name.chars().any(char::is_control)
            {
                return Err(PresetError::Invalid(
                    "Give each preset a name of 1 to 64 characters without surrounding space or control characters.",
                ));
            }
            for target in preset.targets.iter().flatten() {
                let key = match target {
                    EqualizerTarget::Genre(genre) => {
                        EqualizerTarget::Genre(EqualizerGenre::Unranked(fold_text(genre.name())))
                    }
                    other => other.clone(),
                };
                if !target.valid() || !targets.insert(key) || targets.len() > 256 {
                    return Err(PresetError::Invalid(
                        "Use up to 256 distinct track, playlist, album, genre or default assignments.",
                    ));
                }
            }
            if !preset
                .gains_db
                .iter()
                .all(|gain| (-12.0..=12.0).contains(gain))
            {
                return Err(PresetError::Invalid(
                    "Each equalizer band must be between -12 and +12 dB.",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum PresetError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error(
        "Retained assignments duplicate a new assignment or exceed 256 total. Send the affected assignment lists explicitly."
    )]
    RetainedAssignment,
    #[error("Your equalizer presets changed. Read the list again before saving.")]
    Conflict,
    #[error(transparent)]
    Store(#[from] DbError),
}

impl From<PresetError> for ApiError {
    fn from(value: PresetError) -> Self {
        match value {
            PresetError::Invalid(reason) => Self::invalid_input(reason),
            PresetError::RetainedAssignment => Self::invalid_input(value.to_string()),
            PresetError::Conflict => Self::conflict(value.to_string()),
            PresetError::Store(DbError::Busy { .. }) => {
                Self::unavailable(Unavailable::ServerBusy, value.to_string())
            }
            PresetError::Store(_) => Self::internal(value.to_string()),
        }
    }
}

/// Read the equalizer presets saved on your account.
#[utoipa::path(get, tag = "playback", path = "/api/v3/me/equalizer-presets",
    responses((status = 200, description = "Your equalizer presets", body = EqualizerPresets)))]
pub(super) async fn get_equalizer_presets(
    State(deps): State<PlaybackDeps>,
    User(user): User,
) -> Result<Json<EqualizerPresets>, ApiError> {
    Ok(Json(
        deps.store
            .equalizer_presets(user.user_id())
            .await
            .map_err(PresetError::from)?,
    ))
}

/// Replace your preset list if it still has the revision you read.
#[utoipa::path(put, tag = "playback", path = "/api/v3/me/equalizer-presets",
    request_body = EqualizerPresets, responses(
        (status = 200, description = "The saved list with its new revision", body = EqualizerPresets),
        (status = 400, description = "Invalid preset list"),
        (status = 409, description = "The list has changed since it was read")))]
pub(super) async fn put_equalizer_presets(
    State(deps): State<PlaybackDeps>,
    User(user): User,
    ValidJson(body): ValidJson<EqualizerPresets>,
) -> Result<Json<EqualizerPresets>, ApiError> {
    Ok(Json(
        deps.store
            .save_equalizer_presets(user.user_id(), body)
            .await?,
    ))
}

#[derive(Deserialize, ToSchema)]
pub(super) struct EqualizerResolveRequest {
    /// One to 32 local track IDs.
    #[schema(min_items = 1, max_items = 32)]
    track_ids: Vec<String>,
    /// The playlist the player started, when it still owns playback context.
    playlist_id: Option<String>,
}

/// The winning preset and the library context clients can use when assigning curves.
#[derive(Serialize, ToSchema)]
pub struct EqualizerMatch {
    pub requested_track_id: String,
    pub track_id: String,
    pub album_id: String,
    pub genres: Vec<String>,
    pub preset: Option<EqualizerPreset>,
    pub matched_target: Option<EqualizerTarget>,
}

pub(super) struct EqualizerContext<'a> {
    pub track_id: String,
    pub track_aliases: HashSet<String>,
    pub album_id: String,
    pub album_aliases: HashSet<String>,
    pub playlist_id: Option<&'a str>,
    pub genres: Vec<String>,
}

impl EqualizerPresets {
    pub(super) fn resolve(
        &self,
        requested_track_id: String,
        context: EqualizerContext<'_>,
    ) -> EqualizerMatch {
        let genre_keys: Vec<_> = context.genres.iter().map(|name| fold_text(name)).collect();
        let winner = self
            .presets
            .iter()
            .filter_map(|preset| {
                let (priority, target) = preset
                    .targets
                    .iter()
                    .flatten()
                    .filter_map(|target| {
                        let priority = target.priority(&context, &genre_keys)?;
                        Some((priority, target))
                    })
                    .min_by_key(|(priority, _)| *priority)?;
                Some((priority, target.clone(), preset))
            })
            .min_by_key(|(priority, _, _)| *priority);
        let (preset, matched_target) = match winner {
            Some((_, target, preset)) => (
                Some(EqualizerPreset {
                    targets: None,
                    ..preset.clone()
                }),
                Some(target),
            ),
            None => (None, None),
        };
        EqualizerMatch {
            requested_track_id,
            track_id: context.track_id,
            album_id: context.album_id,
            genres: context.genres,
            preset,
            matched_target,
        }
    }
}

/// Resolve curves for a group of upcoming local tracks in a single read.
#[utoipa::path(post, tag="playback", path="/api/v3/me/equalizer-presets/resolve",
    request_body=EqualizerResolveRequest, responses(
        (status=200, description="Matching curves for the indexed tracks", body=Vec<EqualizerMatch>),
        (status=400, description="Invalid tracks or playlist identifier")
    ))]
pub(super) async fn resolve_equalizer_presets(
    State(deps): State<PlaybackDeps>,
    User(user): User,
    ValidJson(mut query): ValidJson<EqualizerResolveRequest>,
) -> Result<Json<Vec<EqualizerMatch>>, ApiError> {
    if !(1..=32).contains(&query.track_ids.len())
        || query.track_ids.iter().any(|id| !valid_key(id))
        || query
            .playlist_id
            .as_deref()
            .is_some_and(|id| !valid_key(id))
    {
        return Err(ApiError::invalid_input(
            "Choose 1 to 32 local tracks and a valid playlist identifier.",
        ));
    }
    let mut seen = HashSet::new();
    query.track_ids.retain(|id| seen.insert(id.clone()));
    deps.store
        .resolve_equalizer(user.user_id(), query.track_ids, query.playlist_id)
        .await
        .map(Json)
        .map_err(|err| PresetError::from(err).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curve(id: &str, name: &str, target: EqualizerTarget) -> EqualizerPreset {
        EqualizerPreset {
            id: id.into(),
            name: name.into(),
            gains_db: [0.; 10],
            targets: Some(vec![target]),
        }
    }

    #[test]
    fn match_order_is_track_playlist_album_first_matching_genre_then_default() {
        fn matched(track: &str, album: &str, playlist: Option<&str>, genres: &[&str]) -> String {
            let presets = vec![
                curve(
                    "00000000-0000-4000-8000-000000000001",
                    "Fallback",
                    EqualizerTarget::Default,
                ),
                curve(
                    "00000000-0000-4000-8000-000000000002",
                    "Soul",
                    EqualizerTarget::Genre(EqualizerGenre::Unranked("Soul".into())),
                ),
                curve(
                    "00000000-0000-4000-8000-000000000003",
                    "Rock",
                    EqualizerTarget::Genre(EqualizerGenre::Ranked {
                        name: "Rock".into(),
                        priority: 5,
                    }),
                ),
                curve(
                    "00000000-0000-4000-8000-000000000007",
                    "Jazz",
                    EqualizerTarget::Genre(EqualizerGenre::Unranked("Jazz".into())),
                ),
                curve(
                    "00000000-0000-4000-8000-000000000004",
                    "Album",
                    EqualizerTarget::Album("album".into()),
                ),
                curve(
                    "00000000-0000-4000-8000-000000000006",
                    "Playlist",
                    EqualizerTarget::Playlist("playlist".into()),
                ),
                curve(
                    "00000000-0000-4000-8000-000000000005",
                    "Track",
                    EqualizerTarget::Track("track".into()),
                ),
            ];
            let list = EqualizerPresets {
                revision: None,
                presets,
            };
            list.validate().unwrap();
            list.resolve(
                track.into(),
                EqualizerContext {
                    track_id: track.into(),
                    track_aliases: HashSet::new(),
                    album_id: album.into(),
                    album_aliases: HashSet::new(),
                    playlist_id: playlist,
                    genres: genres.iter().map(|s| s.to_string()).collect(),
                },
            )
            .preset
            .unwrap()
            .name
        }
        assert_eq!(
            matched("track", "album", Some("playlist"), &["rock"]),
            "Track"
        );
        assert_eq!(matched("other", "album", None, &["rock"]), "Album");
        assert_eq!(
            matched("other", "album", Some("playlist"), &["rock"]),
            "Playlist"
        );
        assert_eq!(matched("other", "other", None, &["ROCK", "sóul"]), "Rock");
        assert_eq!(matched("other", "other", None, &["sóul"]), "Soul");
        assert_eq!(matched("other", "other", None, &["JAZZ", "sóul"]), "Jazz");
        assert_eq!(matched("other", "other", None, &["sóul", "JAZZ"]), "Soul");
        assert_eq!(matched("other", "other", None, &[]), "Fallback");
    }
}

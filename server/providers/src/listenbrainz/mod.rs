//! ListenBrainz client.
//!
//! The core reads (listens, recording and release-group metadata,
//! popularity), the credential check behind Settings and account
//! linking, and listen submission for scrobble forwarding. The wire shapes
//! are in [`models`], each noting what it was checked against.
//!
//! Every request goes through the one ListenBrainz [`Executor`], which
//! paces at the `listenbrainz` row of the rate table: reads and scrobble
//! forwarding share that bucket, so one install never sends more than one
//! request a second. The labs host's scored similar-artist lists go
//! through an executor of their own on that same row, and never carry a
//! token. Each call names its priority.
//!
//! Every call sends `Accept: application/json`, plus
//! `Authorization: Token <token>` whenever a token is given, and every
//! token is header-safety checked before it goes near the wire.
//! A token that fails the check is
//! refused before sending.
//!
//! Failures are typed [`ProviderError`]s. A 204 (ListenBrainz is still
//! computing) reads as an empty result; a body that does not decode is a
//! [`ProviderError::Payload`], so a changed answer never reads as "zero
//! listens".

pub mod history;
pub mod models;
pub mod playlists;
pub mod stats;

mod client;
mod popularity;
mod types;
mod verify;

#[cfg(doc)]
use crate::error::ProviderError;
#[cfg(doc)]
use crate::executor::Executor;

pub use self::client::ListenBrainzClient;
pub use self::models::ExportStatus;
pub use self::types::{
    ARTIST_POPULARITY_BATCH, ArtistPopularity, AskedExport, DEFAULT_BASE_URL, GenreTag,
    LABS_BASE_URL, LABS_REST, LABS_RETIRED_REST, LABS_SOURCE, LABS_SPEC, ListenBrainzCredentials,
    ListenBrainzExport, ListensPage, MAX_GENRE_IDS, MAX_LISTENS_PAGE, RECORDING_BATCH,
    RECORDING_POPULARITY_BATCH, RELEASE_GROUP_BATCH, RELEASE_GROUP_POPULARITY_BATCH,
    RecordingCounts, ReleaseGroupCounts, ReleaseGroupMetadata, SIMILAR_ARTISTS_ALGORITHM, SOURCE,
    SPEC, ScoredSimilarArtist, SimilarArtist, TopRecording, TopReleaseGroup, UNUSABLE_ADDRESS,
    UNUSABLE_LABS_ADDRESS, artist_top_recordings_key, recording_counts_key, recording_group_key,
    release_group_genres_key,
};
pub use self::verify::{ListenBrainzVerifier, VerifyOutcome};

use self::client::non_blank;
use self::types::iso_seconds;

//! "Your Weekly Mix": one playlist per ListenBrainz-linked user.
//!
//! The mix starts from this week's ListenBrainz recommendation playlists
//! (weekly-jams, then weekly-exploration). When neither is this week's, it
//! starts from the recordings ListenBrainz recommends to the user, dealt
//! much as those playlists are: up to 50 tracks heard, but not in the last
//! 60 days, then ones never heard until there are 100, so few of the first
//! kind means more of the second; picked at random, at most two per artist.
//! A mix still short is then topped up to 100 tracks with the top recording
//! of artists similar to the first eight artists in it, each on the album
//! ListenBrainz places that recording on. Tracks the library holds point at
//! the local file, so they play straight away. When the user has asked for
//! it and holds the standing grant (admins and trusted users always do;
//! everyone else needs an admin's approval), up to five missing albums per
//! build are requested. What the user told Discover to hide is left out of
//! all of it; while that cannot be read the mix is built unfiltered and
//! nothing is requested.
//!
//! A build is skipped, with a stable reason, when the user has no
//! ListenBrainz link, the mix is less than six days old (ListenBrainz
//! refreshes its playlists weekly), ListenBrainz could not be read or had
//! nothing to offer, or the account is gone. Builds for one user are
//! serialized: the daily sweep and a manual refresh never race to create the
//! same playlist.

pub mod import;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use rusqlite::{params, params_from_iter};

use super::RequestsState;
use super::error::RequestsError;
use super::ledger::ApprovalState;
use super::models::AlbumIntake;
use super::service::RequestsService;
use super::sql;
use super::sqlite::read;

use droppedneedle_auth::{Principal, Role};
use droppedneedle_catalog::collections::store::playlists::{NewEntry, PlaylistStore, Written};
use droppedneedle_catalog::discover::feedback::Feedback;
use droppedneedle_catalog::discover::page::build::this_weeks;
use droppedneedle_catalog::discover::queue::select::Shuffler;
use droppedneedle_catalog::discover::record::MadeFrom;
use droppedneedle_catalog::metadata::library::LocalCatalog;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::events::{
    EventHub, PersonalMixRefreshed, UserNotice, model::new_event_id,
};
use droppedneedle_kernel::text::VARIOUS_ARTISTS_MBID;
use droppedneedle_media::playback::listening::{ListeningStore, PrefsPatch};
use droppedneedle_media::playback::models::MixGrantState;
use droppedneedle_providers::listenbrainz::playlists::{
    PlaylistPage, RecommendationPlaylist, RecommendationTrack, RecommendedRecording, UserPlaylist,
};
use droppedneedle_providers::listenbrainz::{
    ListenBrainzCredentials, RECORDING_BATCH, SimilarArtist, TopRecording,
};
use droppedneedle_providers::{ProviderError, RequestPriority};

/// The playlist's display name.
pub const PLAYLIST_NAME: &str = "Your Weekly Mix";
/// The priority of a build's playlist and album reads: the weekly sweep is
/// scheduled and a manual refresh runs in a spawned task.
const BUILD: RequestPriority = RequestPriority::BackgroundSync;
/// Source-ref prefix that marks a user's mix playlist.
pub const SOURCE_REF_PREFIX: &str = "personal-mix:";
/// A mix younger than this is fresh; the daily sweep leaves it alone.
pub const REFRESH_MIN_AGE_SECS: u64 = 6 * 86_400;
/// Recommendation playlists read, in this order.
pub const RECOMMENDATION_PATCHES: [&str; 2] = ["weekly-jams", "weekly-exploration"];
/// Distinct artists seeding the similar-artist top-up.
pub const MAX_SEED_ARTISTS: usize = 8;
/// Similar artists read per seed.
pub const SIMILAR_LIMIT: usize = 10;
/// Tracks in a full mix.
pub const TRACK_CAP: usize = 100;
/// Most albums one build may request. Exploration and top-up tracks are
/// mostly missing, so an uncapped walk would request most of the mix every
/// week.
pub const MAX_AUTO_REQUESTS: usize = 5;
/// Most tracks the user has heard before when the mix is dealt from the
/// recommended recordings; ones never heard fill the rest.
const KNOWN_MOST: usize = TRACK_CAP / 2;
/// Recordings looked up for a deal, one call's worth: three for each track,
/// since the artist cut drops many when a few artists fill the list. At most
/// half are heard ones; what those leave goes to the never heard.
const LOOKUPS: usize = RECORDING_BATCH;
/// A recommended recording heard this recently is left out, as ListenBrainz
/// leaves it out of weekly-jams.
const RECENTLY_HEARD_SECS: i64 = 60 * 86_400;
/// Most recommended recordings dealt by one artist, as in the weekly
/// playlists. The top-up adds none by an artist who has that many.
const PER_ARTIST: usize = 2;

/// Why a build produced no mix. The wire form is the stable code the
/// `personal_mix_refreshed` event carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The user has no usable ListenBrainz link.
    NotLinked,
    /// The mix was rebuilt less than six days ago.
    Fresh,
    /// ListenBrainz offered nothing to build from.
    NoTracks,
    /// The account no longer exists.
    UserNotFound,
    /// An admin switched ListenBrainz reads off.
    ListenBrainzOff,
    /// ListenBrainz could not be read, which says nothing about what it has.
    ListenBrainzUnavailable,
}

impl SkipReason {
    /// Stable code.
    pub fn code(self) -> &'static str {
        match self {
            Self::NotLinked => "listenbrainz_not_linked",
            Self::Fresh => "fresh",
            Self::NoTracks => "no_tracks",
            Self::UserNotFound => "user_not_found",
            Self::ListenBrainzOff => "listenbrainz_off",
            Self::ListenBrainzUnavailable => "listenbrainz_unavailable",
        }
    }
}

/// What one build did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixOutcome {
    /// The mix playlist, when one exists.
    pub playlist_id: Option<String>,
    /// Tracks written.
    pub track_count: u32,
    /// Albums requested to fill the gaps.
    pub requested_albums: u32,
    /// Set when no mix was written.
    pub skipped: Option<SkipReason>,
}

impl MixOutcome {
    fn skipped(reason: SkipReason, playlist_id: Option<String>) -> Self {
        Self {
            playlist_id,
            track_count: 0,
            requested_albums: 0,
            skipped: Some(reason),
        }
    }

    /// The event the web UI listens for.
    pub fn notice(&self) -> UserNotice {
        UserNotice::PersonalMixRefreshed(PersonalMixRefreshed {
            playlist_id: self.playlist_id.clone(),
            track_count: self.track_count,
            requested_albums: self.requested_albums,
            skipped: self.skipped.is_some(),
            reason: self
                .skipped
                .map(|reason| reason.code().to_owned())
                .unwrap_or_default(),
            event_id: new_event_id(),
        })
    }
}

/// Totals of one all-users sweep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MixSweep {
    /// Linked users looked at.
    pub considered: u32,
    /// Mixes written.
    pub built: u32,
    /// Users skipped with a reason.
    pub skipped: u32,
    /// Users whose build failed.
    pub errors: u32,
}

/// The ListenBrainz reads a build and a playlist import need. Errors carry
/// a log-only cause; the builder treats every read as optional and carries
/// on without it.
/// The artist reads lend `user_id`'s own link: ListenBrainz answers an
/// artist's top songs only to a linked account.
pub trait MixSources: Send + Sync {
    /// Whether ListenBrainz may be read now: false while an admin switched
    /// its reads off or their setting does not read.
    fn reads_on(&self) -> bool;
    /// The user's ListenBrainz identity; `None` when unlinked or when the
    /// stored token no longer opens.
    fn identity<'a>(&'a self, user_id: &'a str) -> BoxFuture<'a, Option<ListenBrainzCredentials>>;
    /// Every user with an enabled ListenBrainz link.
    fn linked_users(&self) -> BoxFuture<'_, Result<Vec<String>, String>>;
    /// The recommendation playlists made for the user.
    fn recommendation_playlists<'a>(
        &'a self,
        creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<Vec<RecommendationPlaylist>, String>>;
    /// The playlists the user made and the ones they edit, without tracks.
    fn user_playlists<'a>(
        &'a self,
        creds: &'a ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<UserPlaylist>, ProviderError>>;
    /// One playlist with its title and tracks; `None` when ListenBrainz
    /// reports it missing or private.
    fn playlist<'a>(
        &'a self,
        playlist_id: &'a str,
        creds: &'a ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<PlaylistPage>, ProviderError>>;
    /// The recordings ListenBrainz recommends to the user, each with when
    /// they last heard it.
    fn recommended_recordings<'a>(
        &'a self,
        creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<Vec<RecommendedRecording>, String>>;
    /// Recording MBID to its track on its release group, for the ones
    /// ListenBrainz places on one.
    fn recording_tracks<'a>(
        &'a self,
        recording_mbids: &'a [String],
        creds: &'a ListenBrainzCredentials,
    ) -> BoxFuture<'a, Result<HashMap<String, RecommendationTrack>, String>>;
    /// Recording MBID to release-group MBID, for the ones ListenBrainz knows.
    fn release_groups<'a>(
        &'a self,
        recording_mbids: &'a [String],
        creds: &'a ListenBrainzCredentials,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<HashMap<String, String>, ProviderError>>;
    /// Artists similar to each of `artist_mbids`, best first, in their
    /// order: one pass, so every neighbour is counted in one read. A seed
    /// whose read failed has its cause in place of its list.
    fn similar_artists<'a>(
        &'a self,
        user_id: &'a str,
        artist_mbids: &'a [String],
        limit: usize,
    ) -> BoxFuture<'a, Vec<Result<Vec<SimilarArtist>, String>>>;
    /// An artist's most played recording. The error keeps its type: an
    /// outage ends the reads, another failure only passes the artist over.
    fn top_recording<'a>(
        &'a self,
        user_id: &'a str,
        artist_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<TopRecording>, ProviderError>>;
}

/// A library file matched to a mix track: id, track number, disc number.
type LibraryFile = (String, Option<i64>, Option<i64>);

/// One track picked for the mix.
#[derive(Debug, Clone)]
struct MixTrack {
    track_name: String,
    artist_name: String,
    album_name: String,
    release_group_mbid: String,
    artist_mbid: Option<String>,
    recording_mbid: Option<String>,
    in_library: bool,
    library_file_id: Option<String>,
    track_number: Option<i32>,
    disc_number: i32,
}

/// Builds and refreshes personal mixes.
pub struct PersonalMixBuilder {
    sources: Arc<dyn MixSources>,
    prefs: ListeningStore,
    playlists: PlaylistStore,
    requests: RequestsState,
    events: EventHub,
    locks: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl PersonalMixBuilder {
    /// Now, as whole unix seconds.
    fn now_epoch(&self) -> u64 {
        self.requests.library.now_epoch()
    }

    /// Builder over its ports. `requests` supplies the library database,
    /// the approval rows and album intake.
    pub fn new(
        sources: Arc<dyn MixSources>,
        prefs: ListeningStore,
        playlists: PlaylistStore,
        requests: RequestsState,
        events: EventHub,
    ) -> Self {
        Self {
            sources,
            prefs,
            playlists,
            requests,
            events,
            locks: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Whether the user can build a mix at all.
    pub async fn is_linked(&self, user_id: &str) -> bool {
        self.sources
            .identity(user_id)
            .await
            .is_some_and(|creds| creds.user_token.is_some())
    }

    /// Turn the user's auto-request intent off (after a reject or revoke).
    pub async fn clear_intent(&self, user_id: &str) {
        let patch = PrefsPatch {
            auto_request_personal_mix: Some(false),
            ..PrefsPatch::default()
        };
        if let Err(error) = self.prefs.update_prefs(user_id, &patch).await {
            tracing::warn!(%user_id, %error, "personal mix intent could not be cleared");
        }
    }

    /// Display state of the user's standing grant, with the override for
    /// admins and trusted users. An enabled toggle with no row reads `none`.
    pub async fn auto_request_state(
        &self,
        user_id: &str,
        role: Role,
        toggle_on: bool,
    ) -> MixGrantState {
        if toggle_on && role.is_curator() {
            return MixGrantState::Approved;
        }
        let state = match self.requests.mixes.state(user_id).await {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!(?error, "personal mix approval read failed; showing none");
                None
            }
        };
        match (toggle_on, state) {
            (true, Some(ApprovalState::Pending)) => MixGrantState::Pending,
            (true, Some(ApprovalState::Approved)) => MixGrantState::Approved,
            (_, Some(ApprovalState::Rejected)) => MixGrantState::Rejected,
            (_, Some(ApprovalState::Revoked)) => MixGrantState::Revoked,
            (true, None) | (false, _) => MixGrantState::None,
        }
    }

    /// Grant bookkeeping after the toggle changed: turning it on queues an
    /// approval for a user who is neither an admin nor trusted, even over an
    /// earlier grant. Turning it off keeps the row.
    pub async fn on_toggle(&self, user_id: &str, role: Role, enabled: bool) {
        if !enabled || role.is_curator() {
            return;
        }
        match self
            .requests
            .mixes
            .file_pending(user_id, self.now_epoch())
            .await
        {
            Ok(()) => self.events.approvals_changed(),
            Err(error) => {
                tracing::error!(?error, "personal mix approval could not be queued");
            }
        }
    }

    /// Rebuild one user's mix in the background and announce the result
    /// on the user's event stream. The refresh key the route claimed is
    /// released when the build lands, whatever the outcome.
    pub fn spawn_refresh(self: &Arc<Self>, user_id: String) {
        let builder = Arc::clone(self);
        tokio::spawn(async move {
            match builder.build_for_user(&user_id, true).await {
                Ok(outcome) => builder.events.notify(&user_id, outcome.notice()),
                Err(error) => {
                    tracing::error!(?error, "personal mix refresh failed");
                }
            }
            if let Err(error) = builder.requests.mixes.refresh_finish(&user_id) {
                tracing::error!(?error, "personal mix refresh key could not be released");
            }
        });
    }

    /// Rebuild every linked user's mix. One user's failure never stops the
    /// sweep; only a failed user listing fails it.
    pub async fn run_for_all_users(&self) -> Result<MixSweep, String> {
        if !self.sources.reads_on() {
            tracing::info!("ListenBrainz reads are off; the personal mix refresh waits");
            return Ok(MixSweep::default());
        }
        let users = self.sources.linked_users().await?;
        let mut sweep = MixSweep {
            considered: u32::try_from(users.len()).unwrap_or(u32::MAX),
            ..MixSweep::default()
        };
        for user_id in users {
            match self.build_for_user(&user_id, false).await {
                Ok(outcome) if outcome.skipped.is_some() => sweep.skipped += 1,
                Ok(outcome) => {
                    sweep.built += 1;
                    self.events.notify(&user_id, outcome.notice());
                }
                Err(error) => {
                    sweep.errors += 1;
                    tracing::error!(?error, user_id, "personal mix build failed");
                }
            }
        }
        tracing::info!(?sweep, "personal mix refresh complete");
        Ok(sweep)
    }

    /// Build one user's mix. `force` ignores the six-day freshness window.
    pub async fn build_for_user(
        &self,
        user_id: &str,
        force: bool,
    ) -> Result<MixOutcome, RequestsError> {
        let lock = {
            let mut locks = self.locks.lock().await;
            Arc::clone(locks.entry(user_id.to_owned()).or_default())
        };
        let _held = lock.lock().await;
        self.build_locked(user_id, force).await
    }

    async fn build_locked(&self, user_id: &str, force: bool) -> Result<MixOutcome, RequestsError> {
        if !self.sources.reads_on() {
            return Ok(MixOutcome::skipped(SkipReason::ListenBrainzOff, None));
        }
        let Some(creds) = self
            .sources
            .identity(user_id)
            .await
            .filter(|creds| creds.user_token.is_some())
        else {
            return Ok(MixOutcome::skipped(SkipReason::NotLinked, None));
        };
        let source_ref = format!("{SOURCE_REF_PREFIX}{user_id}");
        let existing = self
            .playlists
            .owned_by(user_id)
            .find_by_source(&source_ref)
            .await
            .map_err(store_fault)?;
        if !force && let Some(id) = &existing {
            let updated_at = self
                .playlists
                .owned_by(user_id)
                .get(id)
                .await
                .map_err(store_fault)?
                .map(|row| row.updated_at);
            if updated_at
                .is_some_and(|at| self.now_epoch().saturating_sub(at) < REFRESH_MIN_AGE_SECS)
            {
                return Ok(MixOutcome::skipped(SkipReason::Fresh, existing));
            }
        }
        let owned: HashSet<String> = LocalCatalog::new(self.requests.library.db().clone())
            .all_owned_release_groups()
            .await
            .map_err(|error| RequestsError::internal(&error))?
            .into_iter()
            .collect();

        let feedback = Feedback::load(
            self.requests.library.db(),
            user_id,
            self.requests.library.clock().now_ms(),
        )
        .await
        .inspect_err(|error| {
            tracing::warn!(%error, user_id, "personal mix: discover answers unreadable; requesting nothing");
        })
        .ok();

        let wanted = |track: &MixTrack| {
            feedback.as_ref().is_none_or(|feedback| {
                !feedback.hides_album(
                    Some(&track.release_group_mbid),
                    track.artist_mbid.as_deref(),
                )
            })
        };

        let mut mix = match self.recommended_tracks(&creds, &owned).await {
            Ok(mix) => mix,
            Err(reason) => return Ok(MixOutcome::skipped(reason, existing)),
        };
        mix.retain(wanted);
        let seeds = pick_seed_artists(&mix);
        if !seeds.is_empty() && mix.len() < TRACK_CAP {
            let mut top_up = self
                .similar_artist_tracks(user_id, &creds, &seeds, &mix, &owned, feedback.as_ref())
                .await;
            top_up.retain(wanted);
            mix.extend(top_up);
        }
        mix.truncate(TRACK_CAP);
        if mix.is_empty() {
            return Ok(MixOutcome::skipped(SkipReason::NoTracks, existing));
        }
        self.match_library_files(&mut mix).await?;

        let Some(owner) = self.requests.store.account_of(user_id).await? else {
            return Ok(MixOutcome::skipped(SkipReason::UserNotFound, None));
        };
        if owner.restricted() {
            self.keep_playable(&owner, &mut mix).await?;
            if mix.is_empty() {
                return Ok(MixOutcome::skipped(SkipReason::NoTracks, existing));
            }
        }
        let playlist_id = self
            .write_playlist(existing, user_id, &source_ref, &mix)
            .await?;
        let requested = if feedback.is_some()
            && self.prefs.prefs(user_id).await.auto_request_personal_mix
            && self.granted(user_id, owner.role()).await?
        {
            self.request_missing(&owner, &mix).await
        } else {
            0
        };
        Ok(MixOutcome {
            playlist_id: Some(playlist_id),
            track_count: u32::try_from(mix.len()).unwrap_or(u32::MAX),
            requested_albums: requested,
            skipped: None,
        })
    }

    /// The tracks the mix starts from, each on its release group, one entry
    /// per recording: this week's playlists', or the dealt recommendations
    /// when the list holds none. A failed read that leaves nothing to start
    /// from is [`SkipReason::ListenBrainzUnavailable`], never "none".
    async fn recommended_tracks(
        &self,
        creds: &ListenBrainzCredentials,
        owned: &HashSet<String>,
    ) -> Result<Vec<MixTrack>, SkipReason> {
        let playlists = match self.sources.recommendation_playlists(creds).await {
            Ok(playlists) => playlists,
            Err(cause) => {
                tracing::warn!(%cause, "personal mix: recommendation playlists unavailable");
                return Err(SkipReason::ListenBrainzUnavailable);
            }
        };
        // ListenBrainz keeps listing its last weekly playlists when it
        // makes no new ones.
        let now = self.requests.library.clock().now_unix();
        let weekly: Vec<&RecommendationPlaylist> = RECOMMENDATION_PATCHES
            .iter()
            .filter_map(|patch| {
                playlists
                    .iter()
                    .find(|p| p.source_patch == *patch && this_weeks(&p.date, now))
            })
            .collect();
        let tracks = if weekly.is_empty() {
            self.dealt_recommendations(creds).await?
        } else {
            self.playlist_tracks(&weekly, creds).await?
        };
        let mut seen_recordings: HashSet<String> = HashSet::new();
        Ok(tracks
            .into_iter()
            .filter_map(|track| {
                let recording = track.recording_mbid?;
                let group = track.release_group_mbid?.to_ascii_lowercase();
                seen_recordings
                    .insert(recording.to_ascii_lowercase())
                    .then(|| MixTrack {
                        in_library: owned.contains(&group),
                        track_name: track.title,
                        artist_name: track.creator,
                        album_name: track.album,
                        release_group_mbid: group,
                        artist_mbid: track.artist_mbids.into_iter().next(),
                        recording_mbid: Some(recording),
                        library_file_id: None,
                        track_number: None,
                        disc_number: 1,
                    })
            })
            .take(TRACK_CAP)
            .collect())
    }

    /// The tracks of `playlists` in order, each on the release group
    /// ListenBrainz places it on.
    async fn playlist_tracks(
        &self,
        playlists: &[&RecommendationPlaylist],
        creds: &ListenBrainzCredentials,
    ) -> Result<Vec<RecommendationTrack>, SkipReason> {
        let mut tracks = Vec::new();
        let mut unread = false;
        for playlist in playlists {
            match self
                .sources
                .playlist(&playlist.playlist_id, creds, BUILD)
                .await
            {
                Ok(Some(found)) => tracks.extend(found.tracks),
                Ok(None) => {}
                Err(cause) => {
                    let patch = &playlist.source_patch;
                    tracing::warn!(%cause, %patch, "personal mix: playlist unavailable");
                    unread = true;
                }
            }
        }
        if unread && tracks.is_empty() {
            return Err(SkipReason::ListenBrainzUnavailable);
        }
        let recordings: Vec<String> = tracks
            .iter()
            .filter_map(|track| track.recording_mbid.clone())
            .collect();
        let groups = match self.sources.release_groups(&recordings, creds, BUILD).await {
            Ok(groups) => groups,
            Err(cause) => {
                tracing::warn!(%cause, "personal mix: album lookup unavailable");
                return Err(SkipReason::ListenBrainzUnavailable);
            }
        };
        for track in &mut tracks {
            track.release_group_mbid = track
                .recording_mbid
                .as_ref()
                .and_then(|recording| groups.get(recording).cloned());
        }
        Ok(tracks)
    }

    /// The recommended recordings, dealt much as ListenBrainz deals its
    /// weekly playlists: up to [`KNOWN_MOST`] heard, but not in the last 60
    /// days, then ones never heard up to [`TRACK_CAP`] in all, each kind
    /// picked at random, at most [`PER_ARTIST`] per artist across both.
    async fn dealt_recommendations(
        &self,
        creds: &ListenBrainzCredentials,
    ) -> Result<Vec<RecommendationTrack>, SkipReason> {
        let recommended = match self.sources.recommended_recordings(creds).await {
            Ok(recommended) => recommended,
            Err(cause) => {
                tracing::warn!(%cause, "personal mix: recommended recordings unavailable");
                return Err(SkipReason::ListenBrainzUnavailable);
            }
        };
        let heard_before = self.requests.library.clock().now_unix() - RECENTLY_HEARD_SECS;
        let (mut known, mut new) = (Vec::new(), Vec::new());
        for recording in recommended {
            match recording.last_heard {
                None => new.push(recording.recording_mbid),
                Some(at) if at < heard_before => known.push(recording.recording_mbid),
                Some(_) => {}
            }
        }
        tracing::info!(
            known = known.len(),
            new = new.len(),
            "personal mix: no playlist this week; dealing the recommended recordings"
        );
        let mut shuffler = Shuffler::random();
        shuffler.shuffle(&mut known);
        shuffler.shuffle(&mut new);
        known.truncate(LOOKUPS / 2);
        new.truncate(LOOKUPS - known.len());
        let lookups = [known.as_slice(), new.as_slice()].concat();
        let mut found = match self.sources.recording_tracks(&lookups, creds).await {
            Ok(found) => found,
            Err(cause) => {
                tracing::warn!(%cause, "personal mix: recommended recordings not looked up");
                return Err(SkipReason::ListenBrainzUnavailable);
            }
        };
        let mut per_artist: HashMap<String, usize> = HashMap::new();
        let mut dealt = Vec::new();
        for (recordings, most) in [(known, KNOWN_MOST), (new, TRACK_CAP)] {
            let tracks = recordings
                .iter()
                .filter_map(|recording| found.remove(recording))
                .filter(|track| {
                    let artist = track.artist_mbids.first().unwrap_or(&track.creator);
                    let held = per_artist.entry(artist.to_lowercase()).or_default();
                    *held += 1;
                    *held <= PER_ARTIST
                })
                .take(most - dealt.len());
            dealt.extend(tracks);
        }
        Ok(dealt)
    }

    /// Top-up: the most played recording of artists similar to the seeds,
    /// one per artist, each on the album its own recording lookup names. A
    /// recording already in the mix, or one placed on no album, is left out.
    /// An artist the user hid, or with [`PER_ARTIST`] tracks in the mix, is
    /// passed over before their recording is read. An outage ends the reads,
    /// since each one after it could wait out another rest of ListenBrainz's:
    /// the top-up goes on with the recordings found so far.
    async fn similar_artist_tracks(
        &self,
        user_id: &str,
        creds: &ListenBrainzCredentials,
        seeds: &[String],
        mix: &[MixTrack],
        owned: &HashSet<String>,
        feedback: Option<&Feedback>,
    ) -> Vec<MixTrack> {
        let needed = TRACK_CAP.saturating_sub(mix.len());
        let mut taken: HashSet<String> = mix
            .iter()
            .filter_map(|track| track.recording_mbid.as_deref())
            .map(str::to_ascii_lowercase)
            .collect();
        let mut picks: Vec<(SimilarArtist, TopRecording, String)> = Vec::new();
        let mut artists = self.similar_to_seeds(user_id, seeds).await;
        artists.retain(|artist| {
            if feedback.is_some_and(|answers| answers.hides_artist(Some(&artist.artist_mbid))) {
                return false;
            }
            let held = mix.iter().filter(|track| {
                track
                    .artist_mbid
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&artist.artist_mbid))
            });
            held.count() < PER_ARTIST
        });
        // Headroom: some artists have no top recording to offer.
        for artist in artists.into_iter().take(needed.saturating_mul(2)) {
            if picks.len() >= needed {
                break;
            }
            let recording = match self
                .sources
                .top_recording(user_id, &artist.artist_mbid)
                .await
            {
                Ok(Some(recording)) => recording,
                Ok(None) => continue,
                Err(error) if error.is_retriable() => {
                    tracing::warn!(%error, "personal mix: ListenBrainz stopped answering; no more top-up reads");
                    break;
                }
                Err(error) => {
                    tracing::debug!(%error, "personal mix: top recording unavailable");
                    continue;
                }
            };
            let Some(id) = recording.recording_mbid.clone() else {
                continue;
            };
            if taken.insert(id.to_ascii_lowercase()) {
                picks.push((artist, recording, id));
            }
        }
        if picks.is_empty() {
            return Vec::new();
        }
        let ids: Vec<String> = picks.iter().map(|(_, _, id)| id.clone()).collect();
        let groups = match self.sources.release_groups(&ids, creds, BUILD).await {
            Ok(groups) => groups,
            Err(cause) => {
                tracing::warn!(%cause, "personal mix: top-up album lookup unavailable");
                return Vec::new();
            }
        };
        picks
            .into_iter()
            .filter_map(|(artist, recording, id)| {
                let group = groups.get(&id)?.to_ascii_lowercase();
                Some(MixTrack {
                    in_library: owned.contains(&group),
                    track_name: recording.title,
                    artist_name: if recording.artist_name.is_empty() {
                        artist.artist_name
                    } else {
                        recording.artist_name
                    },
                    album_name: recording.release_name.unwrap_or_default(),
                    release_group_mbid: group,
                    artist_mbid: Some(artist.artist_mbid),
                    recording_mbid: Some(id),
                    library_file_id: None,
                    track_number: None,
                    disc_number: 1,
                })
            })
            .collect()
    }

    /// Artists similar to the seeds, each seed's in ListenBrainz's order,
    /// taken one per seed in turn. Each artist comes once, Various Artists
    /// never.
    async fn similar_to_seeds(&self, user_id: &str, seeds: &[String]) -> Vec<SimilarArtist> {
        let mut lists: Vec<_> = self
            .sources
            .similar_artists(user_id, seeds, SIMILAR_LIMIT)
            .await
            .into_iter()
            .map(|similar| {
                similar
                    .unwrap_or_else(|cause| {
                        tracing::debug!(%cause, "personal mix: similar artists unavailable");
                        Vec::new()
                    })
                    .into_iter()
            })
            .collect();
        let mut seen: HashSet<String> = HashSet::new();
        let mut artists = Vec::new();
        loop {
            let before = artists.len();
            for list in &mut lists {
                for mut artist in list.by_ref() {
                    artist.artist_mbid = artist.artist_mbid.to_ascii_lowercase();
                    if artist.artist_mbid != VARIOUS_ARTISTS_MBID
                        && seen.insert(artist.artist_mbid.clone())
                    {
                        artists.push(artist);
                        break;
                    }
                }
            }
            if artists.len() == before {
                return artists;
            }
        }
    }

    /// Point owned tracks at their library file, matched by recording.
    async fn match_library_files(&self, mix: &mut [MixTrack]) -> Result<(), RequestsError> {
        let groups: Vec<String> = mix
            .iter()
            .filter(|track| track.in_library)
            .map(|track| track.release_group_mbid.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if groups.is_empty() {
            return Ok(());
        }
        let text = super::sql::mix_library_files(ListLen::new(groups.len()));
        let by_key: HashMap<(String, String), LibraryFile> = self
            .requests
            .library
            .db()
            .read("mix.library_files", move |conn| {
                let mut statement = conn.prepare(&text)?;
                let rows = statement.query_map(params_from_iter(&groups), |row| {
                    Ok((
                        (row.get(1)?, row.get(2)?),
                        (row.get(0)?, row.get(3)?, row.get(4)?),
                    ))
                })?;
                Ok::<_, DbError>(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
            .map_err(|error| RequestsError::internal(&error))?;
        for track in mix.iter_mut().filter(|track| track.in_library) {
            let Some(recording) = &track.recording_mbid else {
                continue;
            };
            let key = (
                track.release_group_mbid.clone(),
                recording.to_ascii_lowercase(),
            );
            if let Some((id, number, disc)) = by_key.get(&key) {
                track.library_file_id = Some(id.clone());
                track.track_number = number.and_then(|n| i32::try_from(n).ok());
                track.disc_number = disc.and_then(|d| i32::try_from(d).ok()).unwrap_or(1);
            }
        }
        Ok(())
    }

    /// Leave out the picks the server holds that `owner`, whose library is
    /// restricted, does not have: a held pick stays only on a file whose
    /// album is `added` for them, so their mix plays in full and adds
    /// nothing (an album they have not been approved for is one Discover
    /// offers with Ask). Picks the server lacks stay, to be asked for.
    async fn keep_playable(
        &self,
        owner: &Principal,
        mix: &mut Vec<MixTrack>,
    ) -> Result<(), RequestsError> {
        let files: Vec<&String> = mix
            .iter()
            .filter_map(|track| track.library_file_id.as_ref())
            .collect();
        let files =
            serde_json::to_string(&files).map_err(|error| RequestsError::internal(&error))?;
        let user = owner.user_id().to_owned();
        let theirs: HashSet<String> =
            read(&self.requests.library, "mix.files_added", move |conn| {
                conn.prepare_cached(sql::FILES_ADDED_FOR.text())?
                    .query_map(params![user, files], |row| row.get(0))?
                    .collect()
            })
            .await?;
        mix.retain(|track| {
            !track.in_library
                || track
                    .library_file_id
                    .as_ref()
                    .is_some_and(|file| theirs.contains(file))
        });
        Ok(())
    }

    /// Create the mix playlist or replace its entries.
    async fn write_playlist(
        &self,
        existing: Option<String>,
        user_id: &str,
        source_ref: &str,
        mix: &[MixTrack],
    ) -> Result<String, RequestsError> {
        let playlists = self.playlists.owned_by(user_id);
        let playlist_id = match existing {
            Some(id) => {
                let entries: Vec<String> = playlists
                    .tracks(&id)
                    .await
                    .map_err(store_fault)?
                    .into_iter()
                    .map(|track| track.id)
                    .collect();
                if !entries.is_empty() {
                    playlists
                        .songs()
                        .remove(&id, &entries)
                        .await
                        .map_err(store_fault)?;
                }
                id
            }
            None => match playlists
                .create(PLAYLIST_NAME, Some(source_ref))
                .await
                .map_err(store_fault)?
            {
                Some(id) => id,
                None => playlists
                    .find_by_source(source_ref)
                    .await
                    .map_err(store_fault)?
                    .ok_or_else(|| RequestsError::internal(&"mix playlist vanished on create"))?,
            },
        };
        let entries = mix.iter().map(entry_for).collect();
        match playlists
            .songs()
            .insert(&playlist_id, None, entries)
            .await
            .map_err(store_fault)?
        {
            Written::Done(_) => Ok(playlist_id),
            Written::Missing | Written::Refused => {
                Err(RequestsError::internal(&"mix playlist deleted mid-build"))
            }
        }
    }

    /// Admins and trusted users hold the grant by role (so a demotion drops
    /// it); everyone else needs an approved row.
    async fn granted(&self, user_id: &str, role: Role) -> Result<bool, RequestsError> {
        if role.is_curator() {
            return Ok(true);
        }
        Ok(self.requests.mixes.state(user_id).await? == Some(ApprovalState::Approved))
    }

    /// Request up to [`MAX_AUTO_REQUESTS`] missing albums of `mix`, which
    /// holds nothing the user hid, under the standing grant. A quota or
    /// storage refusal ends the walk: every further ask would be refused the
    /// same way.
    async fn request_missing(&self, principal: &Principal, mix: &[MixTrack]) -> u32 {
        let service = RequestsService::new(&self.requests);
        let mut requested = 0u32;
        let mut seen: HashSet<&str> = HashSet::new();
        for track in mix {
            if requested as usize >= MAX_AUTO_REQUESTS {
                break;
            }
            if track.in_library || !seen.insert(track.release_group_mbid.as_str()) {
                continue;
            }
            let intake = AlbumIntake {
                musicbrainz_id: track.release_group_mbid.clone(),
                artist: Some(track.artist_name.clone()),
                album: Some(track.album_name.clone()),
                year: None,
                artist_mbid: track.artist_mbid.clone(),
                release_mbid: None,
                monitor_artist: false,
                auto_download_artist: false,
                made_from: Some(MadeFrom::WeeklyMix),
                release_date: None,
                search_now: false,
            };
            match service.request_album_granted(principal, &intake).await {
                Ok(response) if response.task_id.is_some() => requested += 1,
                Ok(_) => {}
                Err(RequestsError::QuotaExceeded { .. } | RequestsError::StorageFull { .. }) => {
                    tracing::info!(
                        user_id = principal.user_id(),
                        "personal mix: request quota reached; stopping"
                    );
                    break;
                }
                Err(error) => {
                    tracing::warn!(?error, album = %track.release_group_mbid,
                        "personal mix: album request failed");
                }
            }
        }
        requested
    }
}

/// The first distinct artist MBIDs, in mix order.
fn pick_seed_artists(tracks: &[MixTrack]) -> Vec<String> {
    let mut seeds: Vec<String> = Vec::new();
    for track in tracks {
        if seeds.len() >= MAX_SEED_ARTISTS {
            break;
        }
        if let Some(mbid) = &track.artist_mbid
            && !seeds.contains(mbid)
        {
            seeds.push(mbid.clone());
        }
    }
    seeds
}

/// One mix track as a playlist entry. Owned tracks are local entries; the
/// rest carry the recording id so the player can find another source.
fn entry_for(track: &MixTrack) -> NewEntry {
    NewEntry {
        track_name: track.track_name.clone(),
        artist_name: track.artist_name.clone(),
        album_name: track.album_name.clone(),
        album_id: Some(track.release_group_mbid.clone()),
        artist_id: track.artist_mbid.clone(),
        track_source_id: track
            .library_file_id
            .clone()
            .or_else(|| track.recording_mbid.clone()),
        cover_url: Some(format!(
            "/api/v3/covers/release-group/{}?size=250",
            track.release_group_mbid
        )),
        source_type: if track.library_file_id.is_some() {
            "local".to_owned()
        } else {
            String::new()
        },
        track_number: track.track_number,
        disc_number: Some(track.disc_number),
        library_file_id: track.library_file_id.clone(),
        ..NewEntry::default()
    }
}

fn store_fault(error: droppedneedle_catalog::collections::db::StoreError) -> RequestsError {
    RequestsError::internal(&error)
}

/// The scrobble-settings hooks over the mix builder and playlist sync rows:
/// the toggle feeds the approval queue, the prefs response reads the real
/// grant state, and ListenBrainz reconnects wake unlinked playlist syncs.
pub struct MixGrantHooks {
    mixer: Arc<PersonalMixBuilder>,
    syncs: crate::spotify_sync::store::SyncStore,
}

impl MixGrantHooks {
    /// Hooks over the mix builder and playlist sync store.
    pub fn new(
        mixer: Arc<PersonalMixBuilder>,
        syncs: crate::spotify_sync::store::SyncStore,
    ) -> Self {
        Self { mixer, syncs }
    }
}

impl droppedneedle_media::playback::listening_routes::MixGrants for MixGrantHooks {
    fn on_toggle<'a>(&'a self, user_id: &'a str, role: Role, enabled: bool) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.mixer.on_toggle(user_id, role, enabled).await })
    }

    fn state<'a>(
        &'a self,
        user_id: &'a str,
        role: Role,
        toggle_on: bool,
    ) -> BoxFuture<'a, MixGrantState> {
        Box::pin(async move {
            self.mixer
                .auto_request_state(user_id, role, toggle_on)
                .await
        })
    }

    fn on_listenbrainz_linked<'a>(&'a self, user_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if !self.mixer.reads_on() {
                return;
            }
            // Best effort: a sync held for want of a link runs at its next due
            // check anyway.
            if let Err(error) = self
                .syncs
                .wake_unlinked(
                    user_id,
                    crate::spotify_sync::models::SyncSource::Listenbrainz,
                )
                .await
            {
                tracing::warn!(%error, "listenbrainz syncs not woken after a reconnect");
            }
        })
    }
}

/// The daily sweep drives the builder.
impl droppedneedle_kernel::jobs::personal_mix::PersonalMixer for MixGrantHooks {
    fn run_for_all_users(&self) -> droppedneedle_kernel::jobs::BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.mixer.run_for_all_users().await.map(|_| ()) })
    }
}

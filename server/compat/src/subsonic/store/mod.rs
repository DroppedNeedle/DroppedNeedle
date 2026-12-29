//! The production Subsonic store: the v3 catalog, shared playlists and
//! favorites, durable queues and bookmarks, real playback reports, scans
//! and avatars.
//!
//! Catalog reads carry the caller's starred dates and play counts once the
//! dispatcher scopes the store to the authenticated user
//! ([`SubsonicStore::for_caller`]).

mod catalog;
mod user_data;

use std::collections::HashMap;
use std::sync::Arc;

use crate::library::{CompatError, CompatLibrary, cover_version, whole};
use crate::playback::CompatPlayback;
use crate::queues::CompatQueues;
use crate::settings::LiveSettings;
use crate::shares::CompatShares;
use crate::subsonic::changed::LibraryChanged;
use crate::subsonic::ids::IdKind;
use crate::subsonic::picture::PictureSigner;
use crate::subsonic::principal::CompatProfile;
use crate::subsonic::records::{PlaylistEntry, PlaylistRecord};
use crate::subsonic::share::ShareSigner;
use crate::subsonic::views::{ViewAlbum, ViewAlbumArtist, ViewArtist, ViewRating, ViewTrack};
use droppedneedle_auth::users::UsersDeps;
use droppedneedle_catalog::collections::service::{SavedPlaylist, Visible};
use droppedneedle_catalog::collections::store::ratings::{ItemRating, RatedKind};
use droppedneedle_catalog::jam::JamService;
use droppedneedle_catalog::local::player::{
    AlbumArtistCredit, AlbumIds, PlayerAlbum, PlayerIds, PlayerTrack,
};
use droppedneedle_catalog::local::stores::ArtistRecord;
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_kernel::runtime_config::Crypto;
use droppedneedle_library::scan::models::ScanKind;
use droppedneedle_library::scans::Scans;
use droppedneedle_providers::musicbrainz::is_valid_mbid;

/// Unix seconds to the `YYYY-MM-DDTHH:MM:SSZ` form Subsonic shows.
pub(super) fn iso_text(unix: u64) -> Option<String> {
    crate::subsonic::views::iso(Some(unix as i64))
}

/// A scan kind as the scan API and `library_scan_runs.kind` spell it.
pub(super) fn scan_kind_name(kind: ScanKind) -> &'static str {
    match kind {
        ScanKind::Incremental => "incremental",
        ScanKind::RescanFiles => "rescan_files",
        ScanKind::PolicyReconcile => "policy_reconcile",
    }
}

fn view_rating(rating: &ItemRating) -> ViewRating {
    ViewRating {
        own: rating.own,
        average: rating.average,
    }
}

/// The ratings table's kind for an id kind, None for kinds nobody rates.
pub(super) fn rated_kind(kind: IdKind) -> Option<RatedKind> {
    match kind {
        IdKind::Artist => Some(RatedKind::Artist),
        IdKind::Album => Some(RatedKind::Album),
        IdKind::Track => Some(RatedKind::Track),
        IdKind::Playlist | IdKind::SmartPlaylist | IdKind::Jam | IdKind::Genre => None,
    }
}

pub(super) fn kind_name(kind: IdKind) -> &'static str {
    match kind {
        IdKind::Artist => "artist",
        IdKind::Album => "album",
        IdKind::Track => "track",
        IdKind::Playlist => "playlist",
        IdKind::SmartPlaylist => "smart_playlist",
        IdKind::Jam => "jam",
        IdKind::Genre => "genre",
    }
}

fn view_album_artists(credits: &[AlbumArtistCredit]) -> Vec<ViewAlbumArtist> {
    credits
        .iter()
        .map(|credit| ViewAlbumArtist {
            artist_id: credit.artist_id.clone(),
            name: credit.name.clone(),
            musicbrainz_artist_id: credit.artist_mbid.clone(),
        })
        .collect()
}

/// A track as the converters see it. `local_first` is the local-art
/// setting its cover version is worked out under.
fn view_track(track: PlayerTrack, local_first: bool) -> ViewTrack {
    let version = cover_version(
        track.art_version,
        track.release_group_mbid.as_deref(),
        local_first,
    );
    ViewTrack {
        file_id: track.id,
        title: track.title,
        rg_mbid: Some(track.album_id),
        album_title: Some(track.album_title),
        artist_name: track.artist_name,
        artist_mbid: track.artist_id,
        album_artist_name: track.album_artist_name,
        album_artist_mbid: Some(track.album_artist_id),
        album_artists: Vec::new(),
        track_number: track.track_number,
        disc_number: track.disc_number,
        year: track.year,
        genres: track.genres,
        file_size_bytes: track.file_size_bytes,
        file_format: Some(track.format),
        relative_path: Some(track.relative_path),
        duration_seconds: track.duration_seconds.unwrap_or(0.0),
        bitrate: track.bit_rate,
        created_at: whole(track.date_added),
        starred_at: None,
        rating: None,
        play_count: None,
        bit_depth: track.bit_depth,
        sample_rate: track.sample_rate,
        channels: track.channels,
        musicbrainz_recording_id: track.recording_mbid.clone().filter(|id| is_valid_mbid(id)),
        musicbrainz_artist_id: track.artist_mbid,
        musicbrainz_album_artist_id: track.album_artist_mbid,
        recording_mbid: track.recording_mbid.filter(|id| is_valid_mbid(id)),
        provider_identity_projected: true,
        played_at: None,
        sort_name: track.sort_name,
        replaygain_track_gain: track.replaygain_track_gain,
        replaygain_album_gain: track.replaygain_album_gain,
        replaygain_track_peak: track.replaygain_track_peak,
        replaygain_album_peak: track.replaygain_album_peak,
        cover_version: Some(version),
        moods: Vec::new(),
    }
}

/// An album's `musicBrainzId`, as Navidrome sends it: the release. A match
/// row with no known release sends its release group; tag ids count only
/// as a release.
fn album_musicbrainz_id(ids: Option<&AlbumIds>) -> Option<String> {
    let ids = ids?;
    if ids.matched {
        ids.release_mbid
            .clone()
            .or_else(|| ids.release_group_mbid.clone())
    } else {
        ids.release_mbid.clone()
    }
}

/// An album as the converters see it, its cover version worked out under
/// the local-art setting `local_first`.
fn view_album(album: PlayerAlbum, ids: &PlayerIds, local_first: bool) -> ViewAlbum {
    let record = album.record;
    let release_types = album.release_type.map(|kind| {
        let mut types = vec![kind];
        if record.is_compilation && types[0] != "compilation" {
            types.push("compilation".to_owned());
        }
        types
    });
    let musicbrainz_album_id = album_musicbrainz_id(ids.albums.get(&record.id));
    let version = cover_version(
        record.art_version,
        record.release_group_mbid.as_deref(),
        local_first,
    );
    ViewAlbum {
        rg_mbid: record.id,
        title: record.title,
        artist_name: Some(record.artist_name),
        artist_mbid: Some(record.artist_id),
        album_artists: Vec::new(),
        track_count: Some(record.track_count as i64),
        release_song_count: None,
        total_duration_seconds: Some(record.total_duration_seconds),
        play_count: None,
        date_added: whole(record.date_added),
        starred_at: None,
        rating: None,
        year: record.year,
        genres: album.genres,
        is_compilation: Some(record.is_compilation),
        musicbrainz_album_id,
        musicbrainz_artist_id: record.artist_mbid,
        provider_identity_projected: true,
        played_at: None,
        sort_name: album.sort_name,
        original_release_date: album.original_release_date,
        release_date: album.release_date,
        release_types,
        disc_titles: Vec::new(),
        cover_version: Some(version),
    }
}

fn view_artist(artist: ArtistRecord, ids: &PlayerIds) -> ViewArtist {
    let musicbrainz_artist_id = ids.artists.get(&artist.id).cloned();
    ViewArtist {
        artist_mbid: artist.id,
        name: artist.name,
        album_count: Some(artist.album_count as i64),
        track_count: Some(artist.track_count as i64),
        starred_at: None,
        rating: None,
        musicbrainz_artist_id,
        provider_identity_projected: true,
    }
}

pub(super) fn record(visible: &Visible) -> PlaylistRecord {
    PlaylistRecord {
        id: visible.row.id.clone(),
        name: visible.row.name.clone(),
        is_public: visible.row.is_public,
        created_at: iso_text(visible.row.created_at),
        changed_at: iso_text(visible.row.updated_at),
    }
}

pub(super) fn entry((id, library_file_id): (String, Option<String>)) -> PlaylistEntry {
    PlaylistEntry {
        id,
        library_file_id,
    }
}

pub(super) fn saved_record(saved: SavedPlaylist) -> PlaylistRecord {
    PlaylistRecord {
        id: saved.id,
        name: saved.name,
        is_public: saved.is_public,
        created_at: iso_text(saved.created_at),
        changed_at: iso_text(saved.updated_at),
    }
}

/// What a read of some tracks by id keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// The caller's own library: a list of theirs, such as their stars.
    Library,
    /// Every track: one named by id, as a playlist, a queue or a share
    /// names its songs, which play whoever's album they are on.
    Any,
}

/// Production Subsonic store (see module docs).
#[derive(Clone)]
pub struct SubsonicStore {
    pub(super) library: CompatLibrary,
    pub(super) queues: CompatQueues,
    shares: CompatShares,
    pub(super) playback: CompatPlayback,
    pub(super) users: UsersDeps,
    pub(super) scan: Scans,
    pub(super) crypto: Arc<Crypto>,
    pictures: PictureSigner,
    share_links: ShareSigner,
    pub(super) settings: LiveSettings,
    pub(super) caller: Option<String>,
    /// The caller's own library, which every list keeps.
    view: Option<LibraryView>,
    /// When each caller's library last changed: what apps read as
    /// `lastModified`.
    pub(super) changed: Arc<LibraryChanged>,
}

impl SubsonicStore {
    /// Bind the live deps; unscoped until [`Self::for_caller`].
    pub fn new(
        library: CompatLibrary,
        queues: CompatQueues,
        playback: CompatPlayback,
        users: UsersDeps,
        scan: Scans,
        crypto: Arc<Crypto>,
        settings: LiveSettings,
    ) -> Self {
        Self {
            library,
            shares: queues.shares(),
            queues,
            playback,
            users,
            scan,
            pictures: PictureSigner::new(Arc::clone(&crypto)),
            share_links: ShareSigner::new(Arc::clone(&crypto)),
            crypto,
            settings,
            caller: None,
            view: None,
            changed: Arc::default(),
        }
    }

    /// The Jams people are in.
    pub fn jams(&self) -> &JamService {
        &self.library.jams
    }

    /// Share links.
    pub fn shares(&self) -> &CompatShares {
        &self.shares
    }

    /// Signs and checks share links.
    pub fn share_links(&self) -> &ShareSigner {
        &self.share_links
    }

    /// The platform clock the users deps carry.
    pub fn clock(&self) -> &Arc<dyn droppedneedle_kernel::clock::Clock> {
        &self.users.clock
    }

    pub(super) fn now(&self) -> f64 {
        self.users.clock.now_ms() as f64 / 1000.0
    }

    pub(super) async fn tracks_for_caller(
        &self,
        tracks: Vec<PlayerTrack>,
    ) -> Result<Vec<ViewTrack>, CompatError> {
        let local_first = self.library.local_art_first();
        let mut album_ids: Vec<String> =
            tracks.iter().map(|track| track.album_id.clone()).collect();
        album_ids.sort();
        album_ids.dedup();
        let album_credits = if album_ids.is_empty() {
            HashMap::new()
        } else {
            self.library.album_artist_credits(&album_ids).await?
        };
        let mut views = tracks
            .into_iter()
            .map(|track| {
                let credits = album_credits
                    .get(&track.album_id)
                    .map(|list| view_album_artists(list))
                    .unwrap_or_default();
                ViewTrack {
                    album_artists: credits,
                    ..view_track(track, local_first)
                }
            })
            .collect::<Vec<_>>();
        let ids = views
            .iter()
            .map(|view| view.file_id.clone())
            .collect::<Vec<_>>();
        let moods = self.library.track_sound_tags(&ids).await?;
        if !moods.is_empty() {
            for view in &mut views {
                if let Some(tags) = moods.get(&view.file_id) {
                    view.moods = tags.clone();
                }
            }
        }
        if let Some(user_id) = &self.caller {
            let starred = self.library.starred(user_id, "track", &ids).await?;
            let rated = self
                .library
                .ratings(user_id, RatedKind::Track, &ids)
                .await?;
            let plays = self.library.plays(user_id, "track", &ids).await?;
            for view in &mut views {
                view.starred_at = starred.get(&view.file_id).copied();
                view.rating = rated.get(&view.file_id).map(view_rating);
                if let Some((count, last)) = plays.get(&view.file_id) {
                    view.play_count = Some(*count as i64);
                    view.played_at = whole(*last).and_then(|at| iso_text(at.max(0) as u64));
                }
            }
        }
        Ok(views)
    }

    pub(super) async fn albums_for_caller(
        &self,
        albums: Vec<PlayerAlbum>,
    ) -> Result<Vec<ViewAlbum>, CompatError> {
        let ids = albums
            .iter()
            .map(|album| album.record.id.clone())
            .collect::<Vec<_>>();
        let player_ids = self.library.player_ids(&ids, &[]).await?;
        let counts = self.library.release_song_counts(&ids).await?;
        let album_credits = if ids.is_empty() {
            HashMap::new()
        } else {
            self.library.album_artist_credits(&ids).await?
        };
        let local_first = self.library.local_art_first();
        let mut views = albums
            .into_iter()
            .map(|album| {
                let count = counts.get(&album.record.id).copied();
                let credits = album_credits
                    .get(&album.record.id)
                    .map(|list| view_album_artists(list))
                    .unwrap_or_default();
                ViewAlbum {
                    release_song_count: count,
                    album_artists: credits,
                    ..view_album(album, &player_ids, local_first)
                }
            })
            .collect::<Vec<_>>();
        if let Some(user_id) = &self.caller {
            let starred = self.library.starred(user_id, "album", &ids).await?;
            let rated = self
                .library
                .ratings(user_id, RatedKind::Album, &ids)
                .await?;
            let plays = self.library.plays(user_id, "album", &ids).await?;
            for view in &mut views {
                view.starred_at = starred.get(&view.rg_mbid).copied();
                view.rating = rated.get(&view.rg_mbid).map(view_rating);
                if let Some((count, last)) = plays.get(&view.rg_mbid) {
                    view.play_count = Some(*count as i64);
                    view.played_at = whole(*last).and_then(|at| iso_text(at.max(0) as u64));
                }
            }
        }
        Ok(views)
    }

    pub(super) async fn artists_for_caller(
        &self,
        artists: Vec<ArtistRecord>,
    ) -> Result<Vec<ViewArtist>, CompatError> {
        let ids = artists
            .iter()
            .map(|artist| artist.id.clone())
            .collect::<Vec<_>>();
        let player_ids = self.library.player_ids(&[], &ids).await?;
        let mut views = artists
            .into_iter()
            .map(|artist| view_artist(artist, &player_ids))
            .collect::<Vec<_>>();
        if let Some(user_id) = &self.caller {
            let starred = self.library.starred(user_id, "artist", &ids).await?;
            let rated = self
                .library
                .ratings(user_id, RatedKind::Artist, &ids)
                .await?;
            for view in &mut views {
                view.starred_at = starred.get(&view.artist_mbid).copied();
                view.rating = rated.get(&view.artist_mbid).map(view_rating);
            }
        }
        Ok(views)
    }

    /// The store scoped to one authenticated caller, so catalog reads can
    /// carry the caller's starred dates and play counts, and its lists keep
    /// the caller's own library.
    pub fn for_caller(&self, caller: &CompatProfile) -> Self {
        Self {
            caller: Some(caller.user_id.clone()),
            view: Some(caller.view()),
            ..self.clone()
        }
    }

    /// The caller's own library. A list read before a caller is known
    /// fails, never shows the whole library.
    pub(super) fn view(&self) -> Result<&LibraryView, CompatError> {
        self.view
            .as_ref()
            .ok_or_else(|| CompatError::Internal("a library list with no caller".to_owned()))
    }

    /// What a read of some ids keeps: the caller's library, or every one.
    pub(super) fn kept(&self, kept: Kept) -> Result<LibraryView, CompatError> {
        match kept {
            Kept::Library => self.view().cloned(),
            Kept::Any => Ok(LibraryView::everything()),
        }
    }

    /// The signer of open picture links, over the data key.
    pub fn pictures(&self) -> &PictureSigner {
        &self.pictures
    }
}

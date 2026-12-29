//! The library both compat protocols read: the v3 catalog, the shared
//! collections (playlists, favorites), lyrics and cover art.
//!
//! Ids are local library ids. The Subsonic view field names (`rg_mbid`,
//! `artist_mbid`, `file_id`) are that layer's names for "album id",
//! "artist id" and "track id"; real MusicBrainz ids ride the
//! `musicbrainz_*` fields with `provider_identity_projected` set, so no
//! local id is ever advertised as an MBID. Those ids come from
//! [`CompatLibrary::player_ids`]: the match row's, else the files'
//! tags'.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_catalog::artwork::ArtworkService;
use droppedneedle_catalog::artwork::covers::{CoverArt, CoverLookup};
use droppedneedle_catalog::collections::service::{CollectionsService, SavedPlaylist, Visible};
use droppedneedle_catalog::collections::smart_playlists::app::AppSmartPlaylists;
use droppedneedle_catalog::collections::store::play_marks::MarkScope;
use droppedneedle_catalog::collections::store::playlists::NewEntry;
use droppedneedle_catalog::collections::store::ratings::{ItemRating, RatedKind};
use droppedneedle_catalog::collections::{CollectionsState, error::CollectionsError};
use droppedneedle_catalog::jam::{JamError, JamService};
use droppedneedle_catalog::local::edition_tracks::album_tracks;
use droppedneedle_catalog::local::player::{
    AlbumArtistCredit, AlbumOrder, AlbumQuery, PlayStat, PlayedValues, PlayerAlbum, PlayerIds,
    PlayerTrack, ShuffleSeeds, TrackOrder, TrackQuery,
};
use droppedneedle_catalog::local::store::LocalCatalog;
use droppedneedle_catalog::local::stores::{
    ArtistRecord, ArtistScope, ArtistSort, GenreRecord, LyricsPort, StoreError,
};
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_catalog::metadata::Catalog;
use droppedneedle_catalog::metadata::song_links;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_library::tags::lyrics::Lyrics;

use crate::sound::CompatSound;
use crate::sql;
use crate::user_settings::UserSettings;
use droppedneedle_catalog::discover::facts::KeptFacts;
use droppedneedle_catalog::discover::listening::kept_neighbours;
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
use droppedneedle_library::sound::SoundAnalysis;

/// A compat read or write failed. Client faults keep their kind so each
/// protocol answers its own code (Subsonic 70/50/10/0, Jellyfin
/// 404/403/400/409); server faults go to the log only and answer the
/// fixed internal message, a busy database as 503 with `Retry-After` and
/// anything else as 500.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatError {
    /// The item does not exist (or is another user's private playlist).
    NotFound,
    /// The item is not the caller's to change.
    Forbidden,
    /// Bad input; the message is user-safe.
    Invalid(String),
    /// Valid input against the wrong state; the message is user-safe.
    Conflict(String),
    /// The database was too busy to answer in time; the text is for the
    /// log only.
    Busy(String),
    /// Server fault; the text is for the log only.
    Internal(String),
}

impl std::fmt::Display for CompatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::Forbidden => f.write_str("not allowed"),
            Self::Invalid(message)
            | Self::Conflict(message)
            | Self::Busy(message)
            | Self::Internal(message) => f.write_str(message),
        }
    }
}

/// A compat failure as a `/api/v3` route answers it: busy as 503, a
/// missing item as 404, anything else as 500.
pub(crate) fn api_error(error: CompatError) -> ApiError {
    match error {
        CompatError::Busy(cause) => ApiError::unavailable(Unavailable::ServerBusy, cause),
        CompatError::NotFound => ApiError::not_found(),
        other => ApiError::internal(format!("compat read failed: {other:?}")),
    }
}

impl From<DbError> for CompatError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { .. } => Self::Busy(error.to_string()),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<StoreError> for CompatError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Busy(_) => Self::Busy(error.to_string()),
            StoreError::Internal(_) => Self::Internal(error.to_string()),
        }
    }
}

impl From<droppedneedle_catalog::collections::db::StoreError> for CompatError {
    fn from(error: droppedneedle_catalog::collections::db::StoreError) -> Self {
        use droppedneedle_catalog::collections::db::StoreError as CollectionsStoreError;
        match error {
            CollectionsStoreError::Busy(_) => Self::Busy(error.to_string()),
            CollectionsStoreError::Internal(_) => Self::Internal(error.to_string()),
        }
    }
}

impl From<CollectionsError> for CompatError {
    fn from(error: CollectionsError) -> Self {
        match error {
            CollectionsError::NotFound => Self::NotFound,
            CollectionsError::Forbidden { .. } => Self::Forbidden,
            CollectionsError::InvalidInput { message } => Self::Invalid(message),
            CollectionsError::Conflict { message } => Self::Conflict(message),
            CollectionsError::Busy { operation } => {
                Self::Busy(format!("collections database busy during {operation}"))
            }
            CollectionsError::Internal { cause } => {
                Self::Internal(format!("collections failed: {cause}"))
            }
        }
    }
}

impl From<JamError> for CompatError {
    fn from(error: JamError) -> Self {
        match error {
            JamError::NotFound => Self::NotFound,
            JamError::NotAllowed(_) => Self::Forbidden,
            // A conflict too: it would go out as code 0, which Feishin takes
            // for a success, so a full Jam would seem to have taken the song.
            JamError::Invalid(_) | JamError::PlaysElsewhere | JamError::Conflict(_) => {
                Self::Invalid(error.to_string())
            }
            JamError::Db(error) => error.into(),
            JamError::Library(error) => error.into(),
        }
    }
}

impl CompatError {
    /// The Subsonic code and user-safe message for a client fault (not
    /// found, not allowed, bad input); `None` for a server fault, which is
    /// logged and answered with code 0 and the fixed message.
    pub fn client_error(&self) -> Option<(u8, String)> {
        use crate::subsonic::error::{GENERIC, NOT_AUTHORIZED, NOT_FOUND, PARAM_MISSING};
        match self {
            Self::NotFound => Some((NOT_FOUND, "The requested data was not found.".to_owned())),
            Self::Forbidden => Some((
                NOT_AUTHORIZED,
                "User is not authorized for the given operation.".to_owned(),
            )),
            Self::Invalid(message) => Some((PARAM_MISSING, message.clone())),
            Self::Conflict(message) => Some((GENERIC, message.clone())),
            Self::Busy(_) | Self::Internal(_) => None,
        }
    }

    /// The error of a step taken after the request already wrote. A busy
    /// answer tells an app nothing was done and to ask again, which would
    /// repeat the write, so busy here answers as a failure.
    pub fn after_write(self) -> Self {
        match self {
            Self::Busy(cause) => Self::Internal(format!("{cause}, after the request wrote")),
            other => other,
        }
    }
}

impl From<CompatError> for crate::jellyfin::views::WriteRefusal {
    fn from(error: CompatError) -> Self {
        use crate::jellyfin::views::WriteRefusal;
        match error {
            CompatError::NotFound => WriteRefusal::NotFound,
            CompatError::Forbidden => WriteRefusal::Forbidden,
            CompatError::Invalid(_) => WriteRefusal::Invalid,
            CompatError::Conflict(_) => WriteRefusal::Conflict,
            CompatError::Busy(cause) => WriteRefusal::Busy(cause),
            CompatError::Internal(cause) => WriteRefusal::Failed(cause),
        }
    }
}

impl From<CompatError> for crate::jellyfin::views::ReadFailed {
    fn from(error: CompatError) -> Self {
        match error {
            CompatError::Busy(cause) => Self::Busy(cause),
            other => Self::Failed(other.to_string()),
        }
    }
}

/// Cover bytes plus content type.
pub type ImageBytes = (Vec<u8>, String);

/// What a sound search grows from, by library id.
#[derive(Debug, Clone, Copy)]
pub enum SoundSeed<'a> {
    /// One track.
    Track(&'a str),
    /// An album's tracks.
    Album(&'a str),
    /// Some of an artist's tracks.
    Artist(&'a str),
}

/// Most tracks of an artist a sound search grows from.
pub const ARTIST_SEED_TRACKS: u64 = 20;

/// Everything compat reads, behind one cheap clone.
#[derive(Clone)]
pub struct CompatLibrary {
    /// The local catalog: native reads (artists, genres, single albums and
    /// artists) and player reads (rich tracks, filtered pages, history).
    pub catalog: LocalCatalog,
    /// Shared playlists and favorites.
    pub collections: CollectionsState,
    /// Jams, which a Subsonic app sees as a playlist.
    pub jams: JamService,
    /// Saved smart playlists, as both apps list and open them.
    pub smart: AppSmartPlaylists,
    /// Stored or fetched lyrics.
    pub lyrics: Arc<dyn LyricsPort>,
    /// Cover art by MBID.
    pub covers: Arc<dyn CoverArt>,
    /// The service behind `covers`, read for the local-art setting.
    pub artwork: ArtworkService,
    /// The album pages' MusicBrainz reads, for the releases they hold.
    pub releases: Catalog,
    /// Per-caller seeds for paged random lists, shared by both protocols.
    pub shuffles: Arc<ShuffleSeeds>,
    /// Each person's choices for their apps.
    pub user_settings: UserSettings,
    /// The library's similar-tracks search.
    pub sound: CompatSound,
    /// The provider facts Discover keeps, read for an artist's neighbours.
    pub facts: KeptFacts,
}

/// Covers in a made playlist picture: a two by two grid.
const TILE_COUNT: usize = 4;
/// How long an app's search waits for a song link to be read and matched,
/// as long as the web UI's search waits for MusicBrainz.
const SONG_LINK_DEADLINE: std::time::Duration =
    droppedneedle_catalog::search::service::FULL_SEARCH_DEADLINE;
/// Side of one tile, pixels.
const TILE_SIDE: u32 = 250;
/// The cover size asked of each album, the smallest that fills a tile well.
const TILE_SOURCE_SIZE: &str = "500";
/// Entries read from the top of a playlist when looking for albums.
const TILE_ENTRIES: usize = 100;
/// Albums asked for a cover before giving up on a full grid.
const TILE_ALBUMS: usize = 8;

/// The version an album's cover id carries: eight hex digits of what
/// chooses the picture the cover read serves, so a change to any of them
/// gives the album a new cover id and apps fetch the picture again. The
/// inputs are the version of the album's own art (it goes up when a scan
/// finds new art), the release group the Cover Art Archive is asked for,
/// and whether local art comes first. Art replaced at the Cover Art
/// Archive for the same release group is not seen.
pub fn cover_version(
    art_version: Option<i64>,
    release_group: Option<&str>,
    local_first: bool,
) -> String {
    use sha2::{Digest, Sha256};
    let art = art_version.map_or_else(|| "-".to_owned(), |version| version.to_string());
    let group = release_group.unwrap_or("-");
    let order = if local_first { "local" } else { "archive" };
    let digest = Sha256::digest(format!("{art}\0{group}\0{order}").as_bytes());
    hex::encode(digest)[..8].to_owned()
}

/// Unix seconds as a whole number.
pub fn whole(seconds: Option<f64>) -> Option<i64> {
    seconds
        .filter(|value| value.is_finite())
        .map(|value| value as i64)
}

impl CompatLibrary {
    /// Everything compat reads, from the native catalog bundle: the same
    /// catalog, collections, lyrics and cover art the web UI uses, and the
    /// sound analysis behind similar songs.
    pub fn from_catalog(
        catalog_setup: &droppedneedle_catalog::wiring::CatalogSetup,
        platform: &Platform,
        sound: SoundAnalysis,
    ) -> Self {
        let db = platform.db.clone();
        Self {
            sound: CompatSound::new(
                sound,
                platform.settings.live::<SoundAnalysisSettings>(),
                db.clone(),
                platform.clock.clone(),
            ),
            facts: catalog_setup.metadata.catalog.facts().clone(),
            catalog: catalog_setup.local.catalog.clone(),
            collections: catalog_setup.collections.clone(),
            jams: catalog_setup.jams.clone(),
            smart: AppSmartPlaylists::new(&catalog_setup.local),
            lyrics: catalog_setup.local.lyrics.clone(),
            covers: catalog_setup.covers.covers.clone(),
            artwork: catalog_setup.artwork.clone(),
            releases: catalog_setup.metadata.catalog.clone(),
            shuffles: Arc::new(ShuffleSeeds::default()),
            user_settings: UserSettings::new(db),
        }
    }

    fn service(&self) -> CollectionsService<'_> {
        CollectionsService::new(&self.collections)
    }

    /// One page of the artists `view` keeps in name order, plus the total.
    pub async fn artist_page(
        &self,
        view: &LibraryView,
        scope: ArtistScope,
        query: Option<&str>,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<ArtistRecord>, u64), CompatError> {
        let (artists, total, _, _) = self
            .catalog
            .list_artists(view, scope, query, ArtistSort::Name, false, limit, offset)
            .await?;
        Ok((artists, total))
    }

    /// Hydrate curated sound tag labels (`library_track_sound_tags`) for a
    /// page of tracks in one batched SQLite read. Returns an empty map with
    /// zero DB work when sound analysis is disabled or `track_ids` is empty.
    pub async fn track_sound_tags(
        &self,
        track_ids: &[String],
    ) -> Result<HashMap<String, Vec<String>>, CompatError> {
        if track_ids.is_empty() || !self.sound.is_enabled() {
            return Ok(HashMap::new());
        }
        let ids_json = serde_json::to_string(track_ids)
            .map_err(|err| CompatError::Internal(err.to_string()))?;
        let rows = self
            .sound
            .db()
            .read("compat.track_sound_tags", move |conn| {
                let version = droppedneedle_library::sound::serving_version_on(conn)?;
                let mut stmt = conn.prepare_cached(sql::TRACK_SOUND_TAGS.text())?;
                let rows = stmt
                    .query_map(
                        rusqlite::params![version, ids_json],
                        sql::TrackSoundTagRow::read,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>(rows)
            })
            .await?;
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for row in rows {
            let entry = out.entry(row.local_track_id).or_default();
            if entry.len() >= 5 {
                continue;
            }
            let label = droppedneedle_library::sound::CuratedSoundTag::from_slug(&row.tag_slug)
                .map_or(row.tag_slug, |tag| tag.label().to_owned());
            if !entry.contains(&label) {
                entry.push(label);
            }
        }
        Ok(out)
    }

    /// The library tracks a sound search grows from for `seed`: a track
    /// itself, an album's tracks, an artist's first [`ARTIST_SEED_TRACKS`]
    /// in album order of those `view` keeps.
    pub async fn sound_seeds(
        &self,
        view: &LibraryView,
        seed: SoundSeed<'_>,
    ) -> Result<Vec<String>, CompatError> {
        let tracks = match seed {
            SoundSeed::Track(id) => return Ok(vec![id.to_owned()]),
            SoundSeed::Album(id) => self.album_tracks(id).await?,
            SoundSeed::Artist(id) => {
                let query = TrackQuery {
                    artist_ids: vec![id.to_owned()],
                    ..TrackQuery::default()
                };
                self.track_page(view, &query, TrackOrder::Album, ARTIST_SEED_TRACKS, 0)
                    .await?
            }
        };
        Ok(tracks.into_iter().map(|track| track.id).collect())
    }

    /// Up to `count` library tracks that sound like `seed`, for the person
    /// `view` belongs to, in a station's walking order; empty while the
    /// sound engine does not answer apps, finds nothing near enough or its
    /// sounds fail to load (a busy database stays an error). The engine
    /// pre-filters candidates by the person's library (`AlbumAllow`).
    pub async fn sound_similar(
        &self,
        view: &LibraryView,
        seed: SoundSeed<'_>,
        count: usize,
    ) -> Result<Vec<String>, CompatError> {
        if !self.sound.serves().await {
            return Ok(Vec::new());
        }
        let seeds = self.sound_seeds(view, seed).await?;
        match self.sound.similar(view.user_id(), &seeds, count).await {
            // The sounds did not load: the answer apps had before analysis.
            Err(CompatError::Internal(cause)) => {
                tracing::warn!(%cause, "track sounds unreadable; similar songs answer by artist");
                Ok(Vec::new())
            }
            other => other,
        }
    }

    /// The tracks among `ids` that `view` keeps, in the order asked;
    /// missing ids drop out.
    pub async fn tracks_in_order(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<PlayerTrack>, CompatError> {
        let mut by_id: HashMap<String, PlayerTrack> = self
            .tracks_by_ids(view, ids)
            .await?
            .into_iter()
            .map(|track| (track.id.clone(), track))
            .collect();
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
    }

    /// The library artists among the kept neighbours of the artist with
    /// MusicBrainz id `artist_mbid`, in the one similar-artists order, at
    /// most `count`. Kept rows only: an artist with none answers an empty
    /// list, and nothing is asked of a provider or wanted for later.
    pub async fn similar_artists(
        &self,
        view: &LibraryView,
        artist_mbid: &str,
        count: usize,
    ) -> Result<Vec<ArtistRecord>, CompatError> {
        let neighbours: Vec<String> = kept_neighbours(&self.facts, artist_mbid)
            .await?
            .into_iter()
            .filter_map(|neighbour| neighbour.artist.mbid)
            .map(|mbid| mbid.to_lowercase())
            .collect();
        let held = self.catalog.artists_for_mbids(&neighbours).await?;
        let mut seen = HashSet::new();
        let ids: Vec<String> = neighbours
            .iter()
            .filter_map(|mbid| held.get(mbid).cloned())
            .filter(|id| seen.insert(id.clone()))
            .collect();
        Ok(self.catalog.kept_artists(view, &ids, count).await?)
    }

    /// One artist, with the counts `view` keeps.
    pub async fn artist(
        &self,
        view: &LibraryView,
        id: &str,
    ) -> Result<Option<ArtistRecord>, CompatError> {
        Ok(self.catalog.get_artist(view, id).await?)
    }

    /// The artists among `ids` that `view` keeps, with the counts it keeps,
    /// in no particular order.
    pub async fn artists_by_ids(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<ArtistRecord>, CompatError> {
        Ok(self.catalog.kept_artists(view, ids, ids.len()).await?)
    }

    /// One album, by id: whatever the caller's library holds.
    pub async fn album(&self, id: &str) -> Result<Option<PlayerAlbum>, CompatError> {
        Ok(self
            .catalog
            .albums_by_ids(&LibraryView::everything(), &[id.to_owned()])
            .await?
            .into_iter()
            .next())
    }

    /// The albums among `ids` that `view` keeps, in the order asked;
    /// missing ids drop out.
    pub async fn albums_in_order(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<PlayerAlbum>, CompatError> {
        let mut by_id = self
            .catalog
            .albums_by_ids(view, ids)
            .await?
            .into_iter()
            .map(|album| (album.record.id.clone(), album))
            .collect::<HashMap<_, _>>();
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
    }

    /// One page of the albums `view` keeps.
    pub async fn albums(
        &self,
        view: &LibraryView,
        query: &AlbumQuery,
        order: AlbumOrder,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<PlayerAlbum>, u64), CompatError> {
        Ok(self
            .catalog
            .albums(view, query, order, limit, offset)
            .await?)
    }

    /// One page of the albums `view` keeps without the total.
    pub async fn album_page(
        &self,
        view: &LibraryView,
        query: &AlbumQuery,
        order: AlbumOrder,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<PlayerAlbum>, CompatError> {
        Ok(self
            .catalog
            .album_page(view, query, order, limit, offset)
            .await?)
    }

    /// One page of the tracks `view` keeps without the total.
    pub async fn track_page(
        &self,
        view: &LibraryView,
        query: &TrackQuery,
        order: TrackOrder,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<PlayerTrack>, CompatError> {
        Ok(self
            .catalog
            .track_page(view, query, order, limit, offset)
            .await?)
    }

    /// The library's copies of the songs a song link names, `None` when
    /// `query` is no song link. The link is read as the web UI's search
    /// reads it; a link that cannot be read has no copies.
    pub async fn song_link_tracks(
        &self,
        view: &LibraryView,
        query: &str,
    ) -> Result<Option<Vec<PlayerTrack>>, CompatError> {
        let Some(link) = song_links::parse(query) else {
            return Ok(None);
        };
        let Ok(songs) = self
            .releases
            .search_song_link(&link, SONG_LINK_DEADLINE)
            .await
        else {
            return Ok(Some(Vec::new()));
        };
        let recordings: Vec<String> = songs.hits.into_iter().map(|hit| hit.mbid).collect();
        Ok(Some(
            self.catalog.tracks_of_recordings(view, &recordings).await?,
        ))
    }

    /// The caller's shuffle seed for a random track page at `offset`.
    pub fn track_shuffle(&self, caller: &str, query: &TrackQuery, offset: u64) -> u32 {
        self.shuffles.tracks(caller, query, offset)
    }

    /// The caller's shuffle seed for a random album page at `offset`.
    pub fn album_shuffle(&self, caller: &str, query: &AlbumQuery, offset: u64) -> u32 {
        self.shuffles.albums(caller, query, offset)
    }

    /// The caller's shuffle seed for a random artist page at `offset`.
    pub fn artist_shuffle(&self, caller: &str, filter: &str, offset: u64) -> u32 {
        self.shuffles.artists(caller, filter, offset)
    }

    /// One page of the album artists `view` keeps without the total: name
    /// order, or insertion order when `natural`.
    pub async fn album_artist_page(
        &self,
        view: &LibraryView,
        query: Option<&str>,
        natural: bool,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<ArtistRecord>, CompatError> {
        Ok(self
            .catalog
            .album_artist_page(view, query, natural, limit, offset)
            .await?)
    }

    /// One page of the tracks `view` keeps.
    pub async fn tracks(
        &self,
        view: &LibraryView,
        query: &TrackQuery,
        order: TrackOrder,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<PlayerTrack>, u64), CompatError> {
        Ok(self
            .catalog
            .tracks(view, query, order, limit, offset)
            .await?)
    }

    /// An album's tracks in disc and track order, by its id: whatever the
    /// caller's library holds.
    pub async fn album_tracks(&self, album_id: &str) -> Result<Vec<PlayerTrack>, CompatError> {
        let query = TrackQuery {
            album_id: Some(album_id.to_owned()),
            ..TrackQuery::default()
        };
        Ok(self
            .catalog
            .track_page(
                &LibraryView::everything(),
                &query,
                TrackOrder::Album,
                u64::MAX >> 1,
                0,
            )
            .await?)
    }

    /// The tracks among `ids` that `view` keeps, in no particular order.
    pub async fn tracks_by_ids(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<PlayerTrack>, CompatError> {
        Ok(self.catalog.tracks_by_ids(view, ids).await?)
    }

    /// One track, by its id: whatever the caller's library holds.
    pub async fn track(&self, id: &str) -> Result<Option<PlayerTrack>, CompatError> {
        Ok(self
            .catalog
            .tracks_by_ids(&LibraryView::everything(), &[id.to_owned()])
            .await?
            .into_iter()
            .next())
    }

    /// The genres of the albums `view` keeps, by track count.
    pub async fn genres(&self, view: &LibraryView) -> Result<Vec<GenreRecord>, CompatError> {
        Ok(self.catalog.genres(view).await?)
    }

    /// Stored lyrics for a track.
    pub async fn lyrics(&self, track_id: &str) -> Result<Option<Lyrics>, CompatError> {
        Ok(self.lyrics.get(track_id).await?)
    }

    /// Lyrics for a track as a player app signed in as `user_id` asks,
    /// its online lookups capped per person.
    pub async fn app_lyrics(
        &self,
        track_id: &str,
        user_id: &str,
    ) -> Result<Option<Lyrics>, CompatError> {
        Ok(self.lyrics.get_for_app(track_id, user_id).await?)
    }

    /// The catalog revision and what `view` adds to it; together they move
    /// whenever the lists `view` keeps can change.
    pub async fn revision(&self, view: &LibraryView) -> Result<(i64, String), CompatError> {
        Ok(self.catalog.revision_of(view).await?)
    }

    /// When the user favorited each id of one kind.
    pub async fn starred(
        &self,
        user_id: &str,
        kind: &str,
        ids: &[String],
    ) -> Result<HashMap<String, i64>, CompatError> {
        Ok(self.service().favorited_at(user_id, kind, ids).await?)
    }

    /// The user's favorites of one kind, newest first.
    pub async fn favorite_ids(
        &self,
        user_id: &str,
        kind: &str,
    ) -> Result<Vec<(String, i64)>, CompatError> {
        Ok(self.service().favorite_ids(user_id, kind).await?)
    }

    /// Favorite or unfavorite `(kind, id)` items.
    pub async fn set_favorites(
        &self,
        user_id: &str,
        targets: &[(String, String)],
        add: bool,
    ) -> Result<(), CompatError> {
        let targets = targets
            .iter()
            .map(|(kind, id)| (kind.clone(), id.clone(), None))
            .collect::<Vec<_>>();
        Ok(self.service().set_favorites(user_id, &targets, add).await?)
    }

    /// The user's and everyone's ratings of some ids of one kind.
    pub async fn ratings(
        &self,
        user_id: &str,
        kind: RatedKind,
        ids: &[String],
    ) -> Result<HashMap<String, ItemRating>, CompatError> {
        Ok(self.service().ratings(user_id, kind, ids).await?)
    }

    /// Set the user's rating of one item, or clear it with 0.
    pub async fn set_rating(
        &self,
        user_id: &str,
        kind: RatedKind,
        id: &str,
        rating: u8,
    ) -> Result<(), CompatError> {
        Ok(self.service().set_rating(user_id, kind, id, rating).await?)
    }

    /// The ids of one kind the user rated, highest first.
    pub async fn rated_ids(
        &self,
        user_id: &str,
        kind: RatedKind,
    ) -> Result<Vec<String>, CompatError> {
        Ok(self.service().rated_ids(user_id, kind).await?)
    }

    /// The user's play counts for some ids of one kind.
    pub async fn plays(
        &self,
        user_id: &str,
        kind: &str,
        ids: &[String],
    ) -> Result<HashMap<String, PlayStat>, CompatError> {
        Ok(self.catalog.play_stats(user_id, kind, ids).await?)
    }

    /// The user's values for some albums or tracks as Jellyfin apps see
    /// them, with the user's played and unplayed marks weighed in.
    pub async fn played_values(
        &self,
        user_id: &str,
        kind: &str,
        ids: &[String],
    ) -> Result<HashMap<String, PlayedValues>, CompatError> {
        Ok(self.catalog.played_values(user_id, kind, ids).await?)
    }

    /// Mark the tracks `scope` covers played or unplayed for the user.
    pub async fn mark_played(
        &self,
        user_id: &str,
        scope: MarkScope<'_>,
        played: bool,
    ) -> Result<(), CompatError> {
        Ok(self.service().mark_played(user_id, scope, played).await?)
    }

    /// The songs each of `album_ids` should have (`releaseSongCount`): its
    /// edition's track count, as the web app's album cards read it. Never
    /// asks MusicBrainz. An album with no count is absent.
    pub async fn release_song_counts(
        &self,
        album_ids: &[String],
    ) -> Result<HashMap<String, i64>, CompatError> {
        let counts = album_tracks(&self.catalog, &self.releases, album_ids).await?;
        Ok(counts
            .into_iter()
            .filter_map(|(id, tracks)| Some((id, i64::try_from(tracks.expected?).ok()?)))
            .collect())
    }

    /// The MusicBrainz ids players are sent for some albums and artists.
    pub async fn player_ids(
        &self,
        album_ids: &[String],
        artist_ids: &[String],
    ) -> Result<PlayerIds, CompatError> {
        Ok(self.catalog.player_ids(album_ids, artist_ids).await?)
    }

    /// Live album-artist credits for `album_ids`, in position order per album.
    pub async fn album_artist_credits(
        &self,
        album_ids: &[String],
    ) -> Result<HashMap<String, Vec<AlbumArtistCredit>>, CompatError> {
        Ok(self.catalog.album_artist_credits(album_ids).await?)
    }

    /// Album ids from the user's play history that `view` keeps.
    pub async fn history_albums(
        &self,
        view: &LibraryView,
        user_id: &str,
        frequent: bool,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<String>, CompatError> {
        Ok(self
            .catalog
            .history_albums(view, user_id, frequent, limit, offset)
            .await?)
    }

    /// Playable tracks and the folders holding at least one, across every
    /// library folder. A track is playable while its file is indexed.
    pub async fn playable_counts(&self) -> Result<(i64, i64), CompatError> {
        Ok(self.catalog.playable_counts().await?)
    }

    /// A readable playlist, or None.
    pub async fn playlist(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<Option<Visible>, CompatError> {
        match self.service().readable_playlist(user_id, playlist_id).await {
            Ok(row) => Ok(Some(Visible {
                is_owner: row.owner_id.as_deref() == Some(user_id),
                row,
            })),
            Err(CollectionsError::NotFound) => Ok(None),
            Err(other) => Err(other.into()),
        }
    }

    /// Entries of a playlist the user may read as `(entry id, library
    /// file id)`, in order; none when they may not read it.
    pub async fn playlist_entries(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<Vec<(String, Option<String>)>, CompatError> {
        Ok(self
            .service()
            .readable_entries(user_id, playlist_id)
            .await?
            .into_iter()
            .map(|track| (track.id, track.library_file_id))
            .collect())
    }

    /// Entries of a playlist the user may change the songs of as `(entry
    /// id, library file id)`, in order; None when they may not.
    pub async fn editable_entries(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<Option<Vec<(String, Option<String>)>>, CompatError> {
        Ok(self
            .service()
            .editable_entries(user_id, playlist_id)
            .await?
            .map(|tracks| {
                tracks
                    .into_iter()
                    .map(|track| (track.id, track.library_file_id))
                    .collect()
            }))
    }

    /// Create a playlist owned by the user holding the library files
    /// `file_ids`, in order, as one write. Unknown files are skipped.
    pub async fn create_playlist(
        &self,
        user_id: &str,
        name: &str,
        file_ids: &[String],
    ) -> Result<SavedPlaylist, CompatError> {
        let entries = self.file_entries(file_ids).await?;
        Ok(self
            .service()
            .create_with_entries(user_id, name, entries)
            .await?)
    }

    /// Rewrite the `served` entries (those the app was shown) of a playlist
    /// the user may edit as the library files `file_ids` and, when `name`
    /// is given, rename it, as one write. Entries the app was not shown
    /// stay where they are.
    pub async fn replace_playlist(
        &self,
        user_id: &str,
        playlist_id: &str,
        name: Option<&str>,
        served: Vec<String>,
        file_ids: &[String],
    ) -> Result<SavedPlaylist, CompatError> {
        let entries = self.file_entries(file_ids).await?;
        Ok(self
            .service()
            .rewrite_served(user_id, playlist_id, name, served, entries)
            .await?)
    }

    /// Rename a playlist the user owns.
    pub async fn rename_playlist(
        &self,
        user_id: &str,
        playlist_id: &str,
        name: &str,
    ) -> Result<(), CompatError> {
        Ok(self.service().rename(user_id, playlist_id, name).await?)
    }

    /// Flip visibility of a playlist the user owns.
    pub async fn set_playlist_public(
        &self,
        user_id: &str,
        playlist_id: &str,
        public: bool,
    ) -> Result<(), CompatError> {
        Ok(self
            .service()
            .set_public(user_id, playlist_id, public)
            .await?)
    }

    /// Delete a playlist the user owns.
    pub async fn delete_playlist(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<(), CompatError> {
        Ok(self.service().delete_playlist(user_id, playlist_id).await?)
    }

    /// Remove entries by id from a playlist the user owns.
    pub async fn remove_entries(
        &self,
        user_id: &str,
        playlist_id: &str,
        entry_ids: &[String],
    ) -> Result<(), CompatError> {
        self.service()
            .remove_entries(user_id, playlist_id, entry_ids)
            .await?;
        Ok(())
    }

    /// Move one entry of a playlist the user owns.
    pub async fn move_entry(
        &self,
        user_id: &str,
        playlist_id: &str,
        entry_id: &str,
        index: usize,
    ) -> Result<(), CompatError> {
        self.service()
            .move_entry(user_id, playlist_id, entry_id, index)
            .await?;
        Ok(())
    }

    /// Append library files to a playlist the user owns, as one write.
    pub async fn add_files(
        &self,
        user_id: &str,
        playlist_id: &str,
        file_ids: &[String],
    ) -> Result<(), CompatError> {
        let entries = self.file_entries(file_ids).await?;
        if entries.is_empty() {
            return Ok(());
        }
        self.service()
            .add_entries(user_id, playlist_id, None, entries)
            .await?;
        Ok(())
    }

    /// Playlist entries for library files, in order. Each entry keeps the
    /// file's names so the web UI shows it too. Quirk (v2): a file asked twice is
    /// added twice; unknown files are skipped.
    async fn file_entries(&self, file_ids: &[String]) -> Result<Vec<NewEntry>, CompatError> {
        let by_id = self
            .tracks_by_ids(&LibraryView::everything(), file_ids)
            .await?
            .into_iter()
            .map(|track| (track.id.clone(), track))
            .collect::<HashMap<_, _>>();
        Ok(file_ids
            .iter()
            .filter_map(|id| by_id.get(id).cloned())
            .map(|track| NewEntry {
                track_name: track.title,
                artist_name: track.artist_name,
                album_name: track.album_title,
                album_id: Some(track.album_id),
                artist_id: track.artist_id,
                track_source_id: Some(track.id.clone()),
                cover_url: None,
                source_type: "local".to_owned(),
                available_sources: Some(vec!["local".to_owned()]),
                format: Some(track.format),
                track_number: i32::try_from(track.track_number).ok(),
                disc_number: i32::try_from(track.disc_number).ok(),
                duration: track.duration_seconds,
                plex_rating_key: None,
                library_file_id: Some(track.id),
                recording_mbid: None,
                isrc: None,
            })
            .collect())
    }

    /// Cover of a readable playlist: the uploaded one, else a picture made
    /// from its tracks' albums as the web tile is (four covers tiled when
    /// four albums have one, else the first cover), or None when no track
    /// has a cover. Made on each request, never stored.
    pub async fn playlist_cover(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<Option<ImageBytes>, CompatError> {
        let Some(visible) = self.playlist(user_id, playlist_id).await? else {
            return Ok(None);
        };
        if visible.row.has_cover {
            return match self.service().cover(user_id, playlist_id).await {
                Ok(cover) => Ok(Some((cover.bytes, cover.content_type))),
                Err(CollectionsError::NotFound) => Ok(None),
                Err(other) => Err(other.into()),
            };
        }
        let file_ids = self
            .playlist_entries(user_id, playlist_id)
            .await?
            .into_iter()
            .filter_map(|(_, file_id)| file_id)
            .take(TILE_ENTRIES)
            .collect::<Vec<_>>();
        let album_of = self
            .tracks_by_ids(&LibraryView::everything(), &file_ids)
            .await?
            .into_iter()
            .map(|track| (track.id, track.album_id))
            .collect::<HashMap<_, _>>();
        let mut albums: Vec<&String> = Vec::new();
        for album_id in file_ids.iter().filter_map(|id| album_of.get(id)) {
            if !albums.contains(&album_id) {
                albums.push(album_id);
            }
        }
        self.tiled_cover(albums.into_iter().map(String::as_str))
            .await
    }

    /// A playlist-style picture from album covers (four tiled, else the first).
    pub async fn tiled_cover<'a>(
        &self,
        albums: impl IntoIterator<Item = &'a str>,
    ) -> Result<Option<ImageBytes>, CompatError> {
        let mut covers = Vec::new();
        for album_id in albums.into_iter().take(TILE_ALBUMS) {
            if let Some(cover) = self.album_cover(album_id, Some(TILE_SOURCE_SIZE)).await? {
                covers.push(cover);
                if covers.len() == TILE_COUNT {
                    break;
                }
            }
        }
        if covers.len() < TILE_COUNT {
            return Ok(covers.into_iter().next());
        }
        let first = covers.first().cloned();
        let tiled = self.artwork.playlist_mosaic(covers, TILE_SIDE).await;
        Ok(tiled.or(first))
    }

    /// Whether an album's own art comes before the Cover Art Archive,
    /// as the cover read decides it. Local art wins when the setting
    /// cannot be read.
    pub fn local_art_first(&self) -> bool {
        self.artwork.prefers_local_art()
    }

    /// Art for a local album: its own folder or embedded art, or the
    /// release group's Cover Art Archive front, per the local-art setting.
    pub async fn album_cover(
        &self,
        album_id: &str,
        size: Option<&str>,
    ) -> Result<Option<ImageBytes>, CompatError> {
        Ok(self
            .covers
            .album_cover(album_id, size)
            .await?
            .map(|cover| (cover.bytes, cover.content_type)))
    }

    /// An artist's picture: a linked artist's own image through its MBID
    /// (`size_px` wide), else the picture the web UI shows for an unlinked
    /// one, a mosaic of their albums' art, at the `size` bucket
    /// (250/500/1200). None when there is no picture.
    pub async fn artist_cover(
        &self,
        artist_id: &str,
        size_px: Option<u32>,
        size: &str,
    ) -> Result<Option<ImageBytes>, CompatError> {
        let Some(artist) = self
            .catalog
            .get_artist(&LibraryView::everything(), artist_id)
            .await?
        else {
            return Ok(None);
        };
        let Some(mbid) = artist.artist_mbid else {
            return Ok(self
                .covers
                .local_artist_art(&artist.id, Some(size))
                .await
                .map(|cover| (cover.bytes, cover.content_type)));
        };
        Ok(match self.covers.artist_image(&mbid, size_px).await {
            CoverLookup::Found(cover) => Some((cover.bytes, cover.content_type)),
            CoverLookup::Warming | CoverLookup::Missing => None,
        })
    }

    /// Which of `artist_ids` have an album with its own art (folder or
    /// embedded) to draw their picture from: the albums the catalog's
    /// artist mosaic reads, in one query. Lets a list say which unlinked
    /// artists have a picture without drawing one.
    pub async fn artists_with_local_art(
        &self,
        artist_ids: &[String],
    ) -> Result<HashSet<String>, CompatError> {
        if artist_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let ids = serde_json::to_string(artist_ids)
            .map_err(|error| CompatError::Internal(format!("artist ids: {error}")))?;
        let found = self
            .collections
            .db
            .read("compat.artist_art", move |conn| {
                let found = conn
                    .prepare_cached(sql::ARTISTS_WITH_LOCAL_ART.text())?
                    .query_map([&ids], |row| row.get(0))?
                    .collect::<rusqlite::Result<HashSet<String>>>()?;
                Ok(found)
            })
            .await?;
        Ok(found)
    }
}

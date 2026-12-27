//! Radio and playlist
//! suggestions.
//!
//! Three things share one set of building blocks:
//! - a radio shelf: albums seeded by an artist (similar artists' albums),
//!   an album (similar albums, then more by its artist) or a genre (the
//!   library's artists in that genre as seeds, sampled the same way all
//!   day);
//! - a radio plan: the next tracks of a station, which the player asks for
//!   again as it runs low, sending what it played and the person's steering
//!   (the server keeps no station). While sound analysis is on, a station
//!   from a track, an album, an artist or a playlist plays the library
//!   tracks that sound like its seed tracks ([`sound`], [`walk`]); else, and
//!   for a genre or a shelf, owned tracks by the seed artists and their
//!   similar artists. In hybrid mode, with a source an admin set up for
//!   tracks the library lacks, they are mixed about half and half with
//!   popular tracks (ListenBrainz, then iTunes) of the seed
//!   artists and their neighbours. A shelf of albums plays its owned tracks
//!   and album samples in shelf order. Every track carries its reason
//!   ([`reasons`]);
//! - playlist suggestions: albums by artists similar to the playlist's,
//!   plus albums in the playlist artists' genres.
//!
//! Similar-artist pools come from ListenBrainz, or from Last.fm while
//! ListenBrainz popularity is refused upstream. Every provider read may fail;
//! a failure shrinks the answer, it never fails the request. What the
//! person told Discover to hide ([`Feedback`]) is left out of shelves and
//! suggestions, no artist they hid is added to a plan's seeds, and a plan
//! plays nothing from an album they said no to.

pub mod library;
pub mod plan;
mod reasons;
pub mod sound;
pub(crate) mod sql;
mod suggestions;
pub mod walk;

use droppedneedle_providers::RequestPriority;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use super::engine::pool_store;
use super::feedback::Feedback;
use super::listening::{ArtistRow, Ask, ListenSource, ListeningData, SourcePolicy};
use super::ownership;
use super::page::build::daily_shuffler;
use super::page::library::{LibraryReads, fold};
use super::page::shelves;
use super::queue::build::{
    AlbumCard, BuildContext, VARIOUS_ARTISTS_MBID, is_various_artists, normalize,
    similar_artist_pools, similar_to, timed,
};
use super::queue::select::{MAX_PER_ARTIST, Shuffler, round_robin};
use super::queue::store::QueueDb;
use super::queue::{QueueSettings, SETTINGS_UNREADABLE};
use crate::discover::models::{
    ChartSection, PlaylistSuggestionsRequest, PlaylistSuggestionsResponse, RadioPlanRequest,
    RadioPlanResponse, RadioPlanTrack, RadioReason, RadioRequest, RadioSeedKind, SectionItem,
    SectionKind,
};
use crate::discover::ports::{BoxFuture, ProviderFailure, RadioFailure};
use crate::local::view::LibraryView;
use crate::metadata::Catalog;
use crate::metadata::error::CatalogError;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::{AdvancedSettings, YouTubeConnection};
use droppedneedle_library::sound::SoundSearch;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::preview::{PreviewClient, PreviewTrack};
use droppedneedle_providers::{Fetched, Policy, ProviderCacheStore};
use library::RadioLibrary;
use plan::MAX_SEED_ARTISTS;

/// Title of a plan built from a shelf of items.
const SHELF_TITLE: &str = "Radio: This Shelf";
/// Provider lookups one plan runs at once.
const LOOKUP_CONCURRENCY: usize = 6;
/// How long an artist's preview tracks or an album's samples are kept.
const PREVIEWS: Policy = Policy {
    fresh: Duration::from_secs(3600),
    miss: Duration::from_secs(3600),
};

/// Title of the playlist suggestions shelf.
const SUGGESTIONS_TITLE: &str = "Suggestions for your playlist";
/// Tracks of an artist or a playlist a station by sound grows from.
const SEED_TRACKS: usize = 20;
/// Most tracks of an album a station by sound grows from: all of them.
const ALBUM_SEED_TRACKS: i64 = 200;
/// What a station asks while the sound analysis settings cannot be read:
/// it waits rather than play as if analysis were off.
const SOUND_SETTINGS_UNREADABLE: &str =
    "The sound analysis settings cannot be read. An admin needs to save them again.";
/// What a hybrid station answers while the YouTube settings cannot be
/// read: it waits rather than play as if no source were set up.
const YOUTUBE_SETTINGS_UNREADABLE: &str =
    "The YouTube settings cannot be read. An admin needs to save them again.";

/// The library tracks the station has queued, in the order they play.
fn station_ids(request: &RadioPlanRequest) -> Vec<String> {
    request
        .station_tracks
        .iter()
        .filter_map(|track| track.local_track_id.clone())
        .collect()
}

/// How a station's library pool says where a track came from.
enum Pooled {
    /// From the station's artist and those similar to it.
    Similar,
    /// From the artists on this playlist.
    Playlist(String),
    /// From a genre's artists.
    Genre(String),
    /// From a shelf's artists.
    Shelf,
}

/// What a plan grows from.
struct Station {
    title: String,
    /// The name a seed reason gives it: a track, an album or an artist.
    seed_name: String,
    /// The artist a library pool starts from, with its similar artists.
    base: Option<(String, String)>,
    /// The artists a library pool spreads over when it has no base.
    artists: Vec<(String, String)>,
    pooled: Pooled,
    /// The library tracks a station by sound grows from.
    seed_tracks: Vec<RadioPlanTrack>,
}

impl Station {
    fn of_artists(title: &str, pooled: Pooled, artists: Vec<(String, String)>) -> Self {
        Self {
            title: title.to_owned(),
            seed_name: String::new(),
            base: None,
            artists,
            pooled,
            seed_tracks: Vec::new(),
        }
    }
}

/// An artist a station reads tracks of, and the reason they carry.
struct PoolArtist {
    mbid: String,
    name: String,
    reason: RadioReason,
}

/// What the radio reads from.
pub struct RadioInputs {
    /// Provider reads (shared with the page and the queue).
    pub listening: ListeningData,
    /// The queue tables (the Last.fm release-group map).
    pub queue_db: QueueDb,
    /// The advanced settings the queue settings come from, read per call.
    pub settings: Live<AdvancedSettings>,
    /// The catalog database.
    pub db: droppedneedle_kernel::db::Db,
    /// Album pages: similar albums, more by the artist, top songs.
    pub catalog: Catalog,
    /// Keyless previews via iTunes.
    pub previews: PreviewClient,
    /// The provider cache, which keeps preview titles.
    pub cache: ProviderCacheStore,
    /// Wall time, which picks the day's shuffle.
    pub clock: Arc<dyn Clock>,
    /// The search over how the library's tracks sound.
    pub sound: SoundSearch,
    /// The YouTube settings, which say whether tracks the library lacks
    /// can play.
    pub youtube: Live<YouTubeConnection>,
}

/// Radio over the live providers and the library.
pub struct LiveRadio {
    listening: ListeningData,
    queue_db: QueueDb,
    settings: Live<AdvancedSettings>,
    genres: LibraryReads,
    tracks: RadioLibrary,
    catalog: Catalog,
    previews: PreviewClient,
    cache: ProviderCacheStore,
    clock: Arc<dyn Clock>,
    sound: SoundSearch,
    youtube: Live<YouTubeConnection>,
}

/// A preview's title and artist: what a plan keeps of it. The preview
/// link itself expires, so it is never cached.
type PreviewTitle = (String, String);

fn titles(tracks: Vec<PreviewTrack>) -> Fetched<Vec<PreviewTitle>> {
    if tracks.is_empty() {
        Fetched::Missing
    } else {
        Fetched::Found(
            tracks
                .into_iter()
                .map(|track| (track.title, track.artist_name))
                .collect(),
        )
    }
}

/// The source a request follows: the one asked for, else the user's
/// primary, switched to the other when only that one is set up.
fn resolve_source(asked: Option<ListenSource>, policy: &SourcePolicy) -> ListenSource {
    match asked {
        Some(asked) => policy.asked(asked),
        None => policy.listening(),
    }
}

/// Title case by Python's `str.title()` rules. Quirk (v2): genre station
/// names are cased this way.
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = true;
    for ch in text.chars() {
        if ch.is_alphabetic() {
            if start {
                out.extend(ch.to_uppercase());
            } else {
                out.extend(ch.to_lowercase());
            }
            start = false;
        } else {
            out.push(ch);
            start = true;
        }
    }
    out
}

fn today(clock: &dyn Clock) -> String {
    time::OffsetDateTime::from_unix_timestamp(clock.now_unix())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
        .date()
        .to_string()
}

fn seed(mbid: &str, name: &str) -> ArtistRow {
    ArtistRow {
        name: name.to_owned(),
        mbid: Some(mbid.to_owned()),
        listen_count: None,
    }
}

fn empty_shelf(title: &str, source: ListenSource, message: Option<String>) -> ChartSection {
    ChartSection {
        title: title.to_owned(),
        kind: SectionKind::Albums,
        items: Vec::new(),
        source: Some(source.into()),
        fallback_message: message,
        radio_seed_type: None,
        radio_seed_id: None,
    }
}

/// A failed read of this server's own store: an honest failure, never an
/// empty answer.
fn store(cause: impl std::fmt::Display) -> RadioFailure {
    RadioFailure::Store(cause.to_string())
}

fn catalog_failure(error: CatalogError) -> RadioFailure {
    match error {
        CatalogError::NotFound => RadioFailure::NotFound,
        CatalogError::Invalid(message) => RadioFailure::Invalid(message),
        CatalogError::Unavailable(error) => {
            RadioFailure::Provider(ProviderFailure::Provider(error))
        }
        other => RadioFailure::Provider(ProviderFailure::failed(format!("radio catalog: {other}"))),
    }
}

impl LiveRadio {
    /// Radio over these inputs.
    pub fn new(inputs: RadioInputs) -> Self {
        Self {
            listening: inputs.listening,
            queue_db: inputs.queue_db,
            settings: inputs.settings,
            genres: LibraryReads::new(inputs.db.clone()),
            tracks: RadioLibrary::new(inputs.db),
            catalog: inputs.catalog,
            previews: inputs.previews,
            cache: inputs.cache,
            clock: inputs.clock,
            sound: inputs.sound,
            youtube: inputs.youtube,
        }
    }

    /// The queue settings now, or an honest refusal while they cannot be
    /// read.
    fn queue_settings(&self) -> Result<QueueSettings, RadioFailure> {
        QueueSettings::read(&self.settings).ok_or_else(|| {
            RadioFailure::Provider(ProviderFailure::not_configured(SETTINGS_UNREADABLE))
        })
    }

    /// What the person told Discover, as it stands now.
    async fn feedback(&self, user_id: &str) -> Feedback {
        Feedback::load_or_none(self.queue_db.db(), user_id, self.clock.now_ms(), "radio").await
    }

    /// One pool of albums per seed from its similar artists.
    async fn similar_pools(
        &self,
        user_id: &str,
        seeds: &[ArtistRow],
        similar_limit: usize,
        albums_per: usize,
    ) -> Result<Vec<Vec<AlbumCard>>, RadioFailure> {
        let settings = self.queue_settings()?;
        // A radio plan is built while the listener waits.
        let ctx = BuildContext {
            listening: &self.listening,
            db: &self.queue_db,
            settings: &settings,
            ask: Ask::build(RequestPriority::UserInitiated),
            now_ms: self.clock.now_ms(),
        };
        let excluded = HashSet::new();
        Ok(similar_artist_pools(&ctx, user_id, seeds, &excluded, similar_limit, albums_per).await)
    }

    /// Cards as album rows, marked owned or requested. A card is a release
    /// group, so it is matched by its group alone.
    async fn album_rows(&self, view: &LibraryView, cards: Vec<AlbumCard>) -> Vec<SectionItem> {
        let ids: Vec<String> = cards
            .iter()
            .map(|card| card.musicbrainz_id.to_ascii_lowercase())
            .collect();
        let local = self.catalog.local();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let marks = ownership::marks(self.queue_db.db(), view, &refs, &[], &[])
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "radio ownership read failed; rows show as not owned");
                ownership::Marks::default()
            });
        let requested = local.requested_albums(&ids).await.unwrap_or_else(|error| {
            tracing::warn!(%error, "radio request read failed; rows show as not requested");
            HashSet::new()
        });
        cards
            .into_iter()
            .map(|card| {
                let key = card.musicbrainz_id.to_ascii_lowercase();
                let mut album = shelves::album(
                    Some(&card.musicbrainz_id),
                    &card.title,
                    Some(&card.artist_name),
                    Some(&card.artist_id),
                    None,
                );
                marks.mark_album(&mut album);
                album.requested = !album.in_library && requested.contains(&key);
                SectionItem::Album(album)
            })
            .collect()
    }

    /// The artist's name from the library, else from their most played
    /// album; `None` when neither knows it.
    async fn artist_name(&self, user_id: &str, mbid: &str) -> Option<String> {
        match self.genres.artist_names(&[mbid.to_owned()]).await {
            Ok(names) => {
                if let Some(name) = names.into_values().find(|name| !name.is_empty()) {
                    return Some(name);
                }
            }
            Err(cause) => tracing::warn!(%cause, "radio artist name read failed"),
        }
        timed(
            "artist albums",
            self.listening
                .artist_albums(user_id, mbid, 1, &Ask::person()),
        )
        .await
        .into_iter()
        .next()
        .map(|ranked| ranked.album.artist_name)
        .filter(|name| !name.is_empty())
    }

    /// Up to `want` library artists in one genre, the same ones all day.
    async fn genre_seeds(
        &self,
        view: &LibraryView,
        genre: &str,
        parts: &[&str],
        want: usize,
    ) -> Vec<String> {
        let mut artists = match self
            .genres
            .artists_for_genres(view, &[genre.to_owned()])
            .await
        {
            Ok(mut by_genre) => by_genre.remove(&fold(genre)).unwrap_or_default(),
            Err(cause) => {
                tracing::warn!(%cause, "radio genre index read failed");
                Vec::new()
            }
        };
        daily_shuffler(&today(self.clock.as_ref()), parts).shuffle(&mut artists);
        artists.truncate(want);
        artists
    }

    async fn shelf_for(
        &self,
        view: &LibraryView,
        request: &RadioRequest,
    ) -> Result<ChartSection, RadioFailure> {
        let policy = self.listening.policy(view.user_id()).await;
        let source = resolve_source(request.source, &policy);
        if !policy.ready(source) {
            return Ok(empty_shelf(
                "Radio",
                source,
                Some("ListenBrainz is not connected for your account.".to_owned()),
            ));
        }
        let count = usize::try_from(request.count).unwrap_or(10);
        let (title, seed_id, mut items) = match request.seed_type {
            RadioSeedKind::Artist => {
                let mbid = normalize(Some(&request.seed_id))
                    .filter(|id| is_valid_mbid(id))
                    .ok_or(RadioFailure::NotFound)?;
                let name = self.artist_name(view.user_id(), &mbid).await;
                let pools = self
                    .similar_pools(
                        view.user_id(),
                        &[seed(&mbid, name.as_deref().unwrap_or(""))],
                        15,
                        3,
                    )
                    .await?;
                let picked = round_robin(pools, count, MAX_PER_ARTIST, &mut Shuffler::random());
                (
                    name.map_or_else(|| "Radio".to_owned(), |name| format!("Radio: {name}")),
                    mbid,
                    self.album_rows(view, picked).await,
                )
            }
            RadioSeedKind::Album => {
                let mbid = normalize(Some(&request.seed_id))
                    .filter(|id| is_valid_mbid(id))
                    .ok_or(RadioFailure::NotFound)?;
                let (title, items) = self.album_station(view, &mbid, count).await?;
                (title, mbid, items)
            }
            RadioSeedKind::Track | RadioSeedKind::Playlist => {
                return Err(RadioFailure::Invalid(
                    "A radio shelf starts from an artist, an album or a genre".to_owned(),
                ));
            }
            RadioSeedKind::Genre | RadioSeedKind::Items => {
                let genre = request.seed_id.trim().to_owned();
                let artists = self.genre_seeds(view, &genre, &[&genre], 5).await;
                if artists.is_empty() {
                    return Err(RadioFailure::Invalid(format!(
                        "No artists in your library are tagged '{genre}', so there is no \
                         station for it yet."
                    )));
                }
                let seeds: Vec<ArtistRow> = artists.iter().map(|id| seed(id, id)).collect();
                let pools = self.similar_pools(view.user_id(), &seeds, 10, 3).await?;
                let picked = round_robin(pools, count, MAX_PER_ARTIST, &mut Shuffler::random());
                (
                    format!("Radio: {}", title_case(&genre)),
                    request.seed_id.clone(),
                    self.album_rows(view, picked).await,
                )
            }
        };
        self.feedback(view.user_id()).await.keep_rows(&mut items);
        Ok(ChartSection {
            title,
            kind: SectionKind::Albums,
            items,
            source: Some(source.into()),
            fallback_message: None,
            radio_seed_type: Some(request.seed_type),
            radio_seed_id: Some(seed_id),
        })
    }

    /// Similar albums, then more by the album's artist, without repeats.
    async fn album_station(
        &self,
        view: &LibraryView,
        mbid: &str,
        count: usize,
    ) -> Result<(String, Vec<SectionItem>), RadioFailure> {
        let basic = self
            .catalog
            .album_basic(view, mbid)
            .await
            .map_err(catalog_failure)?;
        let title = format!("Radio: {}", basic.title);
        if basic.artist_id.is_empty() {
            return Ok((title, Vec::new()));
        }
        let limit = u32::try_from(count).unwrap_or(10);
        let (similar, more) = tokio::join!(
            self.catalog
                .similar_albums(view, mbid, &basic.artist_id, limit),
            self.catalog
                .more_by_artist(view, mbid, &basic.artist_id, limit),
        );
        let similar = similar.map(|found| found.albums).unwrap_or_else(|error| {
            tracing::warn!(%error, "album radio: similar albums unavailable");
            Vec::new()
        });
        let more = more.map(|found| found.albums).unwrap_or_else(|error| {
            tracing::warn!(%error, "album radio: more by the artist unavailable");
            Vec::new()
        });
        let mut seen = HashSet::from([mbid.to_ascii_lowercase()]);
        let mut items = Vec::new();
        for album in similar.into_iter().chain(more) {
            if items.len() >= count {
                break;
            }
            let Some(id) = album.musicbrainz_id.as_deref() else {
                continue;
            };
            if !seen.insert(id.to_ascii_lowercase()) {
                continue;
            }
            let mut row = shelves::album(
                Some(id),
                &album.title,
                album.artist_name.as_deref(),
                album.artist_id.as_deref(),
                None,
            );
            row.in_library = album.in_library;
            row.requested = album.requested;
            items.push(SectionItem::Album(row));
        }
        Ok((title, items))
    }

    /// What a plan grows from: its title, its library seed tracks, the
    /// name its reasons give the seed and the artists a library pool
    /// starts from.
    async fn station(
        &self,
        view: &LibraryView,
        request: &RadioPlanRequest,
    ) -> Result<Station, RadioFailure> {
        let seed_id = request.seed_id.as_deref().unwrap_or("").trim();
        match request.seed_type {
            RadioSeedKind::Items => {
                let mut seen = HashSet::new();
                let artists = request
                    .items
                    .iter()
                    .filter_map(|item| {
                        let mbid =
                            normalize(Some(&item.artist_mbid)).filter(|id| is_valid_mbid(id))?;
                        (mbid != VARIOUS_ARTISTS_MBID && seen.insert(mbid.clone()))
                            .then(|| (mbid, item.artist_name.clone()))
                    })
                    .take(MAX_SEED_ARTISTS)
                    .collect();
                Ok(Station::of_artists(SHELF_TITLE, Pooled::Shelf, artists))
            }
            RadioSeedKind::Genre => {
                let (artists, title) = self.genre_plan_seeds(view, seed_id).await;
                Ok(Station::of_artists(
                    &title,
                    Pooled::Genre(seed_id.to_owned()),
                    artists,
                ))
            }
            RadioSeedKind::Playlist => {
                let (found, artists) = match self
                    .tracks
                    .playlist_seeds(view.user_id(), seed_id)
                    .await
                    .map_err(store)?
                {
                    Some(found) => {
                        let (artists, _) = self
                            .tracks
                            .playlist_artists(view.user_id(), seed_id)
                            .await
                            .map_err(store)?
                            .unwrap_or_default();
                        (found, artists)
                    }
                    // One of the person's Daily Mixes plays as a
                    // playlist of its stored library tracks.
                    None => self
                        .tracks
                        .mix_seeds(view.user_id(), seed_id)
                        .await
                        .map_err(store)?
                        .ok_or(RadioFailure::NotFound)?,
                };
                let mut ids = found.track_ids;
                Shuffler::random().shuffle(&mut ids);
                ids.truncate(SEED_TRACKS);
                let artists = artists
                    .into_iter()
                    .take(MAX_SEED_ARTISTS)
                    .map(|mbid| (mbid, String::new()))
                    .collect();
                let mut station = Station::of_artists(
                    &format!("Radio: {}", found.name),
                    Pooled::Playlist(found.name),
                    artists,
                );
                station.seed_tracks = self.library_tracks(view, &ids).await?;
                Ok(station)
            }
            RadioSeedKind::Track => {
                let track = self
                    .library_tracks(view, &[seed_id.to_owned()])
                    .await?
                    .into_iter()
                    .next()
                    .ok_or(RadioFailure::NotFound)?;
                let base = normalize(Some(&track.artist_mbid))
                    .filter(|id| is_valid_mbid(id) && !is_various_artists(Some(id)))
                    .map(|mbid| (mbid, track.artist_name.clone()));
                Ok(Station {
                    title: format!("Radio: {}", track.track_name),
                    seed_name: track.track_name.clone(),
                    base,
                    artists: Vec::new(),
                    pooled: Pooled::Similar,
                    seed_tracks: vec![track],
                })
            }
            RadioSeedKind::Album | RadioSeedKind::Artist => {
                let mbid = normalize(Some(seed_id))
                    .filter(|id| is_valid_mbid(id))
                    .ok_or_else(|| {
                        RadioFailure::Invalid(format!("Unknown seed MBID: {seed_id}"))
                    })?;
                if request.seed_type == RadioSeedKind::Artist {
                    let name = self.artist_name(view.user_id(), &mbid).await;
                    let seed_tracks = self
                        .tracks
                        .tracks_by_artists(view, std::slice::from_ref(&mbid), SEED_TRACKS as i64)
                        .await
                        .map_err(store)?;
                    return Ok(Station {
                        title: name
                            .as_deref()
                            .map_or_else(|| "Radio".to_owned(), |name| format!("Radio: {name}")),
                        seed_name: name.clone().unwrap_or_default(),
                        base: Some((mbid, name.unwrap_or_default())),
                        artists: Vec::new(),
                        pooled: Pooled::Similar,
                        seed_tracks,
                    });
                }
                let basic = match self.catalog.album_basic(view, &mbid).await {
                    Ok(basic) => basic,
                    Err(CatalogError::NotFound) => {
                        return Ok(Station::of_artists("Radio", Pooled::Similar, Vec::new()));
                    }
                    Err(error) => return Err(catalog_failure(error)),
                };
                let seed_tracks = self
                    .tracks
                    .tracks_of_albums(view, std::slice::from_ref(&mbid), ALBUM_SEED_TRACKS)
                    .await
                    .map_err(store)?;
                Ok(Station {
                    title: format!("Radio: {}", basic.title),
                    seed_name: basic.title.clone(),
                    base: normalize(Some(&basic.artist_id))
                        .map(|artist| (artist, basic.artist_name.clone())),
                    artists: Vec::new(),
                    pooled: Pooled::Similar,
                    seed_tracks,
                })
            }
        }
    }

    /// The library tracks among `ids` that are in the library now, in the
    /// order asked.
    async fn library_tracks(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<RadioPlanTrack>, RadioFailure> {
        let found = self.tracks.tracks_by_ids(view, ids).await.map_err(store)?;
        let mut by_id: HashMap<String, RadioPlanTrack> = found
            .into_iter()
            .filter_map(|track| Some((track.local_file_id.clone()?, track)))
            .collect();
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
    }

    /// The artists a library pool spreads over: the station's artist, the
    /// artists of the tracks the person asked for more like and the
    /// station artist's similar artists; or the station's own artists.
    async fn pool_artists(
        &self,
        view: &LibraryView,
        station: &Station,
        more_like: &[RadioPlanTrack],
    ) -> Result<Vec<PoolArtist>, RadioFailure> {
        let feedback = self.feedback(view.user_id()).await;
        let mut seen = HashSet::new();
        let mut artists = Vec::new();
        let seed_reason = |name: &str| match &station.pooled {
            Pooled::Shelf => reasons::shelf(),
            Pooled::Genre(genre) => reasons::genre(genre),
            Pooled::Playlist(playlist) => reasons::on_playlist(playlist),
            Pooled::Similar => reasons::seed(if name.is_empty() {
                &station.seed_name
            } else {
                name
            }),
        };
        for (mbid, name) in station.base.iter().chain(&station.artists) {
            if seen.insert(mbid.clone()) {
                artists.push(PoolArtist {
                    mbid: mbid.clone(),
                    name: name.clone(),
                    reason: seed_reason(name),
                });
            }
        }
        for track in more_like {
            if let Some(mbid) = normalize(Some(&track.artist_mbid)).filter(|id| is_valid_mbid(id))
                && !is_various_artists(Some(&mbid))
                && seen.insert(mbid.clone())
            {
                artists.push(PoolArtist {
                    mbid,
                    name: track.artist_name.clone(),
                    reason: reasons::more_like(&track.track_name, None),
                });
            }
        }
        let Some((base, base_name)) = station.base.as_ref() else {
            return Ok(artists);
        };
        let settings = self.queue_settings()?;
        let ctx = BuildContext {
            listening: &self.listening,
            db: &self.queue_db,
            settings: &settings,
            ask: Ask::person(),
            now_ms: self.clock.now_ms(),
        };
        let similar = similar_to(
            &ctx,
            view.user_id(),
            &seed(base, base_name),
            MAX_SEED_ARTISTS + 1,
        )
        .await;
        for artist in similar.into_iter().map(|scored| scored.artist) {
            if artists.len() >= MAX_SEED_ARTISTS {
                break;
            }
            if let Some(mbid) = normalize(artist.mbid.as_deref())
                && !is_various_artists(Some(&mbid))
                && !feedback.hides_artist(Some(mbid.as_str()))
                && seen.insert(mbid.clone())
            {
                artists.push(PoolArtist {
                    reason: reasons::close_to_artist(&artist.name, base_name),
                    mbid,
                    name: artist.name,
                });
            }
        }
        Ok(artists)
    }

    /// The artists whose popular tracks join a station by sound: the seed
    /// tracks' artists, then the artists the person's Discover pool reaches
    /// from them.
    async fn sound_pool_artists(
        &self,
        view: &LibraryView,
        station: &Station,
        seeds: &[(&RadioPlanTrack, bool)],
    ) -> Result<Vec<PoolArtist>, RadioFailure> {
        let feedback = self.feedback(view.user_id()).await;
        let mut seen = HashSet::new();
        let mut artists: Vec<PoolArtist> = Vec::new();
        for (track, more_like) in seeds {
            if artists.len() >= MAX_SEED_ARTISTS / 2 {
                break;
            }
            if let Some(mbid) = normalize(Some(&track.artist_mbid)).filter(|id| is_valid_mbid(id))
                && !is_various_artists(Some(&mbid))
                && !feedback.hides_artist(Some(mbid.as_str()))
                && seen.insert(mbid.clone())
            {
                let reason = match (&station.pooled, more_like) {
                    (_, true) => reasons::more_like(&track.track_name, None),
                    (Pooled::Playlist(playlist), false) => reasons::on_playlist(playlist),
                    _ => reasons::seed(&track.artist_name),
                };
                artists.push(PoolArtist {
                    reason,
                    mbid,
                    name: track.artist_name.clone(),
                });
            }
        }
        let seed_names: HashMap<String, String> = artists
            .iter()
            .map(|artist| (artist.mbid.clone(), artist.name.clone()))
            .collect();
        let pool = pool_store::ranked(self.queue_db.db(), view.user_id(), self.clock.now_ms())
            .await
            .map_err(store)?;
        for candidate in pool {
            if artists.len() >= MAX_SEED_ARTISTS {
                break;
            }
            let Some(via) = candidate.paths.iter().find_map(|path| {
                let artist = path.artist.as_ref()?;
                seed_names.get(&artist.mbid)
            }) else {
                continue;
            };
            if seen.insert(candidate.artist_mbid.clone()) {
                artists.push(PoolArtist {
                    reason: reasons::close_to_artist(&candidate.artist_name, via),
                    mbid: candidate.artist_mbid,
                    name: candidate.artist_name,
                });
            }
        }
        Ok(artists)
    }
}

impl LiveRadio {
    /// The next tracks of a station for the user.
    pub fn plan<'a>(
        &'a self,
        view: &'a LibraryView,
        request: &'a RadioPlanRequest,
    ) -> BoxFuture<'a, Result<RadioPlanResponse, RadioFailure>> {
        Box::pin(async move {
            let mut plan = self.build_plan(view, request).await?;
            self.feedback(view.user_id())
                .await
                .keep_tracks(&mut plan.tracks);
            Ok(plan)
        })
    }

    /// One album shelf seeded by an artist, album or genre.
    pub fn shelf<'a>(
        &'a self,
        view: &'a LibraryView,
        request: &'a RadioRequest,
    ) -> BoxFuture<'a, Result<ChartSection, RadioFailure>> {
        Box::pin(self.shelf_for(view, request))
    }

    /// Albums that extend one playlist.
    pub fn playlist_suggestions<'a>(
        &'a self,
        view: &'a LibraryView,
        request: &'a PlaylistSuggestionsRequest,
    ) -> BoxFuture<'a, Result<PlaylistSuggestionsResponse, RadioFailure>> {
        Box::pin(self.suggestions(view, request))
    }
}

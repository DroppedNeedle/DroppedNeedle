//! Subsonic store catalog reads: browse, search, genres, album lists, IDs, and sound similarity.

use std::collections::HashMap;

use crate::library::{CompatError, SoundSeed, whole};
use crate::sound::CompatSound;
use crate::subsonic::ids::{IdKind, without_cover_version};
use crate::subsonic::records::AlbumSort;
use crate::subsonic::views::{ViewAlbum, ViewArtist, ViewGenre, ViewTrack};
use droppedneedle_catalog::collections::store::ratings::RatedKind;
use droppedneedle_catalog::local::player::{
    AlbumOrder, AlbumQuery, PlayerAlbum, PlayerTrack, TrackOrder, TrackQuery,
};
use droppedneedle_catalog::local::view::LibraryView;

use super::{Kept, SubsonicStore, iso_text, kind_name};

impl SubsonicStore {
    /// Artists page in name order, optional match query (None = match-all).
    /// No caller shows a total, so none is counted.
    pub async fn get_artists(
        &self,
        limit: usize,
        offset: usize,
        query: Option<&str>,
    ) -> Result<Vec<ViewArtist>, CompatError> {
        let artists = self
            .library
            .album_artist_page(self.view()?, query, false, limit as u64, offset as u64)
            .await?;
        self.artists_for_caller(artists).await
    }

    /// Artists page for search2/search3: like [`Self::get_artists`], but an
    /// empty query pages in insertion order (the sync order).
    pub async fn search_artists(
        &self,
        limit: usize,
        offset: usize,
        query: Option<&str>,
    ) -> Result<Vec<ViewArtist>, CompatError> {
        // The empty query is the sync: insertion order, stable while a scan
        // adds artists.
        let artists = self
            .library
            .album_artist_page(
                self.view()?,
                query,
                query.is_none(),
                limit as u64,
                offset as u64,
            )
            .await?;
        self.artists_for_caller(artists).await
    }

    /// Tracks whose title equals `title` (case-insensitive), for the legacy
    /// getLyrics lookup.
    pub async fn get_tracks_by_title(&self, title: &str) -> Result<Vec<ViewTrack>, CompatError> {
        let query = TrackQuery {
            title: Some(title.to_owned()),
            ..TrackQuery::default()
        };
        let tracks = self
            .library
            .track_page(self.view()?, &query, TrackOrder::Title, 500, 0)
            .await?;
        self.tracks_for_caller(tracks).await
    }

    /// When the caller's library last changed, for `lastModified`: the
    /// time, in milliseconds, this server first saw its current change key
    /// ([`crate::subsonic::changed`]).
    pub async fn get_library_changed_at(&self) -> Result<i64, CompatError> {
        let view = self.view()?;
        let (revision, library) = self.library.revision(view).await?;
        Ok(self
            .changed
            .at(view.user_id(), revision, library, self.users.clock.now_ms()))
    }

    /// Artist plus its albums, or None.
    pub async fn get_artist_with_albums(
        &self,
        artist_mbid: &str,
    ) -> Result<Option<(ViewArtist, Vec<ViewAlbum>)>, CompatError> {
        let view = self.view()?;
        let Some(artist) = self.library.artist(view, artist_mbid).await? else {
            return Ok(None);
        };
        let query = AlbumQuery {
            artist_id: Some(artist_mbid.to_owned()),
            ..AlbumQuery::default()
        };
        let albums = self
            .library
            .album_page(view, &query, AlbumOrder::Title, u64::MAX >> 1, 0)
            .await?;
        let Some(artist) = self.artists_for_caller(vec![artist]).await?.pop() else {
            return Ok(None);
        };
        Ok(Some((artist, self.albums_for_caller(albums).await?)))
    }

    /// The caller's play count and last play of an artist's tracks, or
    /// `None` before the first. Read for one artist's folder only: the
    /// artist lists carry no plays.
    pub async fn artist_plays(
        &self,
        artist_mbid: &str,
    ) -> Result<Option<(i64, Option<String>)>, CompatError> {
        let Some(user_id) = &self.caller else {
            return Ok(None);
        };
        let plays = self
            .library
            .plays(user_id, "artist", &[artist_mbid.to_owned()])
            .await?;
        Ok(plays.get(artist_mbid).map(|(count, last)| {
            (
                *count as i64,
                whole(*last).and_then(|at| iso_text(at.max(0) as u64)),
            )
        }))
    }

    /// Album by release-group mbid, or None.
    pub async fn get_album(&self, rg_mbid: &str) -> Result<Option<ViewAlbum>, CompatError> {
        let album = match &self.view {
            Some(view) => self.library.album_for(view, rg_mbid).await?,
            None => self.library.album(rg_mbid).await?,
        };
        let Some(album) = album else {
            return Ok(None);
        };
        if album.record.track_count == 0 {
            return Ok(None);
        }
        let tracks = self.album_tracks(rg_mbid).await?;
        let mut disc_titles: Vec<(i64, String)> = Vec::new();
        for track in &tracks {
            if let Some(title) = &track.disc_subtitle
                && !disc_titles
                    .iter()
                    .any(|(disc, _)| *disc == track.disc_number)
            {
                disc_titles.push((track.disc_number, title.clone()));
            }
        }
        let mut views = self.albums_for_caller(vec![album]).await?;
        Ok(views.pop().map(|mut view| {
            view.disc_titles = disc_titles;
            view
        }))
    }

    /// The songs the caller has of an album of theirs, or all of any other.
    async fn album_tracks(&self, id: &str) -> Result<Vec<PlayerTrack>, CompatError> {
        match &self.view {
            Some(view) => self.library.album_tracks_for(view, id).await,
            None => self.library.album_tracks(id).await,
        }
    }

    /// Tracks of an album, as [`Self::album_tracks`].
    pub async fn get_album_tracks(&self, rg_mbid: &str) -> Result<Vec<ViewTrack>, CompatError> {
        let tracks = self.album_tracks(rg_mbid).await?;
        self.tracks_for_caller(tracks).await
    }

    /// Track by file id, or None.
    pub async fn get_track(&self, file_id: &str) -> Result<Option<ViewTrack>, CompatError> {
        let Some(track) = self.library.track(file_id).await? else {
            return Ok(None);
        };
        Ok(self.tracks_for_caller(vec![track]).await?.pop())
    }

    /// Tracks by file ids (missing ids absent from the map), as `kept`
    /// keeps them.
    pub async fn get_tracks_by_file_ids(
        &self,
        kept: Kept,
        file_ids: &[String],
    ) -> Result<HashMap<String, ViewTrack>, CompatError> {
        let mut unique = file_ids.to_vec();
        unique.sort();
        unique.dedup();
        if unique.is_empty() {
            return Ok(HashMap::new());
        }
        let mut out = HashMap::with_capacity(unique.len());
        for chunk in unique.chunks(500) {
            let tracks = self.library.tracks_by_ids(&self.kept(kept)?, chunk).await?;
            for view in self.tracks_for_caller(tracks).await? {
                out.insert(view.file_id.clone(), view);
            }
        }
        Ok(out)
    }

    /// One ISRC of each of `file_ids` tracks whose tags carry any.
    pub async fn track_isrcs(
        &self,
        file_ids: &[String],
    ) -> Result<HashMap<String, String>, CompatError> {
        Ok(self.library.catalog.track_isrcs(file_ids).await?)
    }

    /// Artists by id in the order asked, skipping missing ids and those the
    /// caller's library leaves out, without loading their albums.
    pub async fn get_artists_by_ids(
        &self,
        artist_ids: &[String],
    ) -> Result<Vec<ViewArtist>, CompatError> {
        let mut unique = artist_ids.to_vec();
        unique.sort();
        unique.dedup();
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_id = HashMap::with_capacity(unique.len());
        for chunk in unique.chunks(500) {
            let artists = self.library.artists_by_ids(self.view()?, chunk).await?;
            for view in self.artists_for_caller(artists).await? {
                by_id.insert(view.artist_mbid.clone(), view);
            }
        }
        Ok(artist_ids
            .iter()
            .filter_map(|id| by_id.get(id).cloned())
            .collect())
    }

    /// Albums with at least one streamable track, by id in the order asked,
    /// skipping those the caller's library leaves out, without loading their
    /// tracks.
    pub async fn get_albums_by_ids(
        &self,
        album_ids: &[String],
    ) -> Result<Vec<ViewAlbum>, CompatError> {
        let mut unique = album_ids.to_vec();
        unique.sort();
        unique.dedup();
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_id = HashMap::with_capacity(unique.len());
        for chunk in unique.chunks(500) {
            let albums: Vec<PlayerAlbum> = self
                .library
                .albums_in_order(self.view()?, chunk)
                .await?
                .into_iter()
                .filter(|album| album.record.track_count > 0)
                .collect();
            for view in self.albums_for_caller(albums).await? {
                by_id.insert(view.rg_mbid.clone(), view);
            }
        }
        Ok(album_ids
            .iter()
            .filter_map(|id| by_id.get(id).cloned())
            .collect())
    }

    /// Tracks page, optional match query. None matches all, in insertion
    /// order (the search3 sync order); a query pages in album order.
    pub async fn get_tracks_page(
        &self,
        limit: usize,
        offset: usize,
        query: Option<&str>,
    ) -> Result<Vec<ViewTrack>, CompatError> {
        let order = if query.is_some() {
            TrackOrder::Album
        } else {
            TrackOrder::Natural
        };
        let query = TrackQuery {
            q: query.map(str::to_owned),
            ..TrackQuery::default()
        };
        let tracks = self
            .library
            .track_page(self.view()?, &query, order, limit as u64, offset as u64)
            .await?;
        self.tracks_for_caller(tracks).await
    }

    /// The caller's view of the library's copies of the songs a song link
    /// names, `None` when `query` is no song link.
    pub async fn song_link_tracks(
        &self,
        query: &str,
    ) -> Result<Option<Vec<ViewTrack>>, CompatError> {
        match self.library.song_link_tracks(self.view()?, query).await? {
            Some(tracks) => Ok(Some(self.tracks_for_caller(tracks).await?)),
            None => Ok(None),
        }
    }

    /// Albums page with sort, year bounds, genre, and match query.
    #[allow(clippy::too_many_arguments)]
    pub async fn get_albums_offset(
        &self,
        limit: usize,
        offset: usize,
        sort: AlbumSort,
        from_year: Option<i64>,
        to_year: Option<i64>,
        genre: Option<&str>,
        query: Option<&str>,
    ) -> Result<Vec<ViewAlbum>, CompatError> {
        let (low, high) = match (from_year, to_year) {
            (Some(from), Some(to)) => (Some(from.min(to)), Some(from.max(to))),
            other => other,
        };
        let query = AlbumQuery {
            q: query.map(str::to_owned),
            genre: genre.map(str::to_owned),
            year_from: low,
            year_to: high,
            ..AlbumQuery::default()
        };
        let order = match sort {
            AlbumSort::Recent => AlbumOrder::Newest,
            AlbumSort::Title => AlbumOrder::Title,
            AlbumSort::Artist => AlbumOrder::Artist,
            // Random pages share one shuffle per caller and filter, drawn
            // at offset 0.
            AlbumSort::Random => AlbumOrder::Shuffle(self.library.album_shuffle(
                self.caller.as_deref().unwrap_or(""),
                &query,
                offset as u64,
            )),
            AlbumSort::Natural => AlbumOrder::Natural,
            AlbumSort::YearAsc => AlbumOrder::YearAsc,
            AlbumSort::YearDesc => AlbumOrder::YearDesc,
        };
        let albums = self
            .library
            .album_page(self.view()?, &query, order, limit as u64, offset as u64)
            .await?;
        self.albums_for_caller(albums).await
    }

    /// Random songs with optional filters.
    pub async fn get_random_songs(
        &self,
        count: usize,
        genre: Option<&str>,
        from_year: Option<i64>,
        to_year: Option<i64>,
    ) -> Result<Vec<ViewTrack>, CompatError> {
        let query = TrackQuery {
            genre: genre.map(str::to_owned),
            year_from: from_year,
            year_to: to_year,
            ..TrackQuery::default()
        };
        let tracks = self
            .library
            .track_page(self.view()?, &query, TrackOrder::Random, count as u64, 0)
            .await?;
        self.tracks_for_caller(tracks).await
    }

    /// Recent (`frequent=false`) or frequent history albums: the caller's
    /// own plays of albums their library keeps.
    pub async fn get_history_albums(
        &self,
        user_id: &str,
        frequent: bool,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ViewAlbum>, CompatError> {
        let view = self.view()?;
        let ids = self
            .library
            .history_albums(view, user_id, frequent, limit as u64, offset as u64)
            .await?;
        let albums = self
            .library
            .albums_in_order_for(&LibraryView::everything(), view, &ids)
            .await?;
        self.albums_for_caller(albums).await
    }

    /// Starred albums page. A starred album that is gone is dropped
    /// before paging, so every page but the last is full.
    pub async fn get_starred_albums(
        &self,
        user_id: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ViewAlbum>, CompatError> {
        let ids = self
            .library
            .favorite_ids(user_id, "album")
            .await?
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        let wanted = offset.saturating_add(limit);
        let mut found = Vec::new();
        for chunk in ids.chunks(500) {
            if found.len() >= wanted {
                break;
            }
            found.extend(self.library.albums_in_order(self.view()?, chunk).await?);
        }
        let albums = found.into_iter().skip(offset).take(limit).collect();
        self.albums_for_caller(albums).await
    }

    /// Albums the user rated, highest first. A rated album that is gone
    /// is dropped before paging, so every page but the last is full.
    pub async fn get_highest_albums(
        &self,
        user_id: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ViewAlbum>, CompatError> {
        let ids = self.library.rated_ids(user_id, RatedKind::Album).await?;
        let wanted = offset.saturating_add(limit);
        let mut albums = Vec::new();
        for chunk in ids.chunks(500) {
            if albums.len() >= wanted {
                break;
            }
            albums.extend(self.library.albums_in_order(self.view()?, chunk).await?);
        }
        let page = albums.into_iter().skip(offset).take(limit).collect();
        self.albums_for_caller(page).await
    }

    /// All genres.
    pub async fn get_genres(&self) -> Result<Vec<ViewGenre>, CompatError> {
        Ok(self
            .library
            .genres(self.view()?)
            .await?
            .into_iter()
            .map(|genre| ViewGenre {
                name: genre.name,
                song_count: genre.track_count as i64,
                album_count: genre.album_count as i64,
            })
            .collect())
    }

    /// Songs of a genre page.
    pub async fn get_songs_by_genre(
        &self,
        genre: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ViewTrack>, CompatError> {
        let query = TrackQuery {
            genre: Some(genre.to_owned()),
            ..TrackQuery::default()
        };
        let tracks = self
            .library
            .track_page(
                self.view()?,
                &query,
                TrackOrder::Album,
                limit as u64,
                offset as u64,
            )
            .await?;
        self.tracks_for_caller(tracks).await
    }

    /// The id an album, artist or track has now: `id` itself while it is
    /// live, else the live one a merge or an alias points it at; `None`
    /// when no live album or artist holds it. An album id nothing holds
    /// is tried again without a cover version. A track nothing holds
    /// answers `id`, and other kinds answer `id` unchanged.
    pub async fn current_id(&self, kind: IdKind, id: &str) -> Result<Option<String>, CompatError> {
        match kind {
            IdKind::Album | IdKind::Artist | IdKind::Track => {
                let name = kind_name(kind);
                let found = self.library.catalog.current_id(name, id).await?;
                match (found, kind, without_cover_version(id)) {
                    (None, IdKind::Album, Some(bare)) => {
                        Ok(self.library.catalog.current_id(name, bare).await?)
                    }
                    (found, _, _) => Ok(found),
                }
            }
            _ => Ok(Some(id.to_owned())),
        }
    }

    /// Track ids as they are now, in order: the old id of a missing track
    /// that continued into another becomes the one that holds it, and an id
    /// nothing holds is kept. One read per 500 ids; both queue savers and
    /// the playlist writes map ids through here.
    pub async fn current_tracks(&self, file_ids: Vec<String>) -> Result<Vec<String>, CompatError> {
        let now = self
            .library
            .catalog
            .current_ids(kind_name(IdKind::Track), &file_ids)
            .await?;
        Ok(file_ids
            .into_iter()
            .map(|id| now.get(&id).cloned().unwrap_or(id))
            .collect())
    }

    /// Whether an album, artist or track is in the library under exactly
    /// `id`, an alias not counted, in one indexed read. Other kinds never
    /// are.
    pub async fn exists(&self, kind: IdKind, id: &str) -> Result<bool, CompatError> {
        if !matches!(kind, IdKind::Album | IdKind::Artist | IdKind::Track) {
            return Ok(false);
        }
        let found = self
            .library
            .catalog
            .existing(kind_name(kind), &[id.to_owned()])
            .await?;
        Ok(found.contains(id))
    }

    /// Subset of (kind, internal id) targets missing from the library.
    pub async fn missing_targets(
        &self,
        targets: &[(IdKind, String)],
    ) -> Result<Vec<(IdKind, String)>, CompatError> {
        let mut existing: HashMap<&'static str, std::collections::HashSet<String>> = HashMap::new();
        for kind in ["artist", "album", "track"] {
            let ids = targets
                .iter()
                .filter(|(target, _)| kind_name(*target) == kind)
                .map(|(_, id)| id.clone())
                .collect::<Vec<_>>();
            if !ids.is_empty() {
                existing.insert(kind, self.library.catalog.existing(kind, &ids).await?);
            }
        }
        let mut missing = Vec::new();
        for (kind, id) in targets {
            let present = match kind {
                // Never a favourite or rating target: `setRating` refuses
                // the kind whatever this answers.
                IdKind::Playlist | IdKind::SmartPlaylist | IdKind::Jam => false,
                IdKind::Genre => true,
                other => existing
                    .get(kind_name(*other))
                    .is_some_and(|ids| ids.contains(id)),
            };
            if !present {
                missing.push((*kind, id.clone()));
            }
        }
        Ok(missing)
    }

    /// Top songs for an exact artist name.
    pub async fn get_top_songs(
        &self,
        artist: &str,
        user_id: &str,
        count: usize,
    ) -> Result<Vec<ViewTrack>, CompatError> {
        let query = TrackQuery {
            artist_name: Some(artist.to_owned()),
            ..TrackQuery::default()
        };
        let pool = (count.max(1) * 4) as u64;
        let tracks = self
            .library
            .track_page(self.view()?, &query, TrackOrder::Newest, pool, 0)
            .await?;
        let ids = tracks
            .iter()
            .map(|track| track.id.clone())
            .collect::<Vec<_>>();
        let plays = self.library.plays(user_id, "track", &ids).await?;
        let mut ranked = tracks;
        // Stable: most played first, newest import breaks ties.
        ranked.sort_by_key(|track| {
            std::cmp::Reverse(plays.get(&track.id).map(|(count, _)| *count).unwrap_or(0))
        });
        ranked.truncate(count);
        self.tracks_for_caller(ranked).await
    }

    /// The sound engine apps read.
    pub fn sound(&self) -> &CompatSound {
        &self.library.sound
    }

    /// Up to `count` tracks of the caller's library that sound like
    /// `seed`, in a station's walking order; empty while the engine does
    /// not answer.
    pub async fn sound_similar(
        &self,
        seed: SoundSeed<'_>,
        count: usize,
    ) -> Result<Vec<ViewTrack>, CompatError> {
        let ids = self
            .library
            .sound_similar(self.view()?, seed, count)
            .await?;
        self.get_tracks_in_order(&ids).await
    }

    /// The tracks of the caller's library by file id, in the order asked;
    /// missing ids and those their library leaves out drop out.
    pub async fn get_tracks_in_order(&self, ids: &[String]) -> Result<Vec<ViewTrack>, CompatError> {
        let tracks = self.library.tracks_in_order(self.view()?, ids).await?;
        self.tracks_for_caller(tracks).await
    }

    /// Up to `count` library artists like the artist with MusicBrainz id
    /// `artist_mbid`, from kept rows only.
    pub async fn similar_artists(
        &self,
        artist_mbid: &str,
        count: usize,
    ) -> Result<Vec<ViewArtist>, CompatError> {
        let artists = self
            .library
            .similar_artists(self.view()?, artist_mbid, count)
            .await?;
        self.artists_for_caller(artists).await
    }

    /// Similar songs for an artist mbid.
    pub async fn get_similar_songs(
        &self,
        artist_mbid: &str,
        _user_id: &str,
        count: usize,
    ) -> Result<Vec<ViewTrack>, CompatError> {
        let query = TrackQuery {
            artist_ids: vec![artist_mbid.to_owned()],
            ..TrackQuery::default()
        };
        let tracks = self
            .library
            .track_page(self.view()?, &query, TrackOrder::Random, count as u64, 0)
            .await?;
        self.tracks_for_caller(tracks).await
    }
}

//! Navidrome catalog browsing: albums, artists, tracks, search, favorites, genres, and index.

use super::super::models::{
    AlbumView, ArtistIndexEntry, ArtistView, FavoritesView, SearchResults, TrackView,
};
use super::super::navidrome_models::Album;
use super::super::shared::params;
use super::super::source::{AdapterError, AlbumBrowse, ArtistBrowse, RemotePage, TrackBrowse};
use super::super::warmup::{INDEX_MAX_PAGES, INDEX_PAGE, IndexedAlbum, indexed};
use super::{
    NavidromeAdapter, album_view, artist_view, empty_favorites, empty_page, known_name, songs,
    track_view,
};

impl NavidromeAdapter {
    /// One page of albums. Quirk (v2): the total is the stats total
    /// when the page is full, `offset + len` otherwise.
    pub async fn albums(
        &self,
        browse: &AlbumBrowse,
    ) -> Result<RemotePage<AlbumView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_page());
        }
        let list_type = if !browse.genre.is_empty() {
            "byGenre"
        } else {
            match browse.sort_by.as_str() {
                "date_added" => "newest",
                "year" => "byYear",
                _ => "alphabeticalByName",
            }
        };
        let span = if browse.descending {
            (9999, 0)
        } else {
            (0, 9999)
        };
        let years = (list_type == "byYear").then_some(span);
        let genre = (!browse.genre.is_empty()).then_some(browse.genre.as_str());
        let mut raw = self
            .album_list(list_type, browse.limit, browse.offset, genre, years)
            .await?;
        if needs_reverse(&browse.sort_by, browse.descending, genre.is_some()) {
            raw.reverse();
        }
        let items: Vec<AlbumView> = raw
            .iter()
            .filter(|album| known_name(album.display_name()))
            .map(album_view)
            .collect();
        let total = if items.len() as i64 >= browse.limit {
            self.stats()
                .await
                .map(|stats| stats.total_albums)
                .unwrap_or_else(|_| browse.offset + items.len() as i64 + 1)
        } else {
            browse.offset + items.len() as i64
        };
        Ok(RemotePage { items, total })
    }

    /// One album by id. Out-of-scope ids read as absent, and an empty scope
    /// reads every detail as absent.
    pub async fn album_detail(&self, id: &str) -> Result<Option<AlbumView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(None);
        }
        let Some(album) = self.get_album(id).await? else {
            return Ok(None);
        };
        if self.folder_ids.is_some() && !self.album_in_scope(&album).await? {
            return Ok(None);
        }
        Ok(Some(album_view(&album)))
    }

    /// Album tracks in track order.
    pub async fn album_tracks(&self, id: &str) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .get_album(id)
            .await?
            .map(|album| album.song.iter().map(track_view).collect())
            .unwrap_or_default())
    }

    /// One page of artists. Navidrome answers the whole artist list, so
    /// paging slices client-side after an optional name filter.
    pub async fn artists(
        &self,
        browse: &ArtistBrowse,
    ) -> Result<RemotePage<ArtistView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_page());
        }
        let mut artists = self.artist_list().await?;
        if !browse.search.is_empty() {
            let needle = browse.search.to_lowercase();
            artists.retain(|artist| artist.name.to_lowercase().contains(&needle));
        }
        artists.sort_by(|left, right| left.name.cmp(&right.name));
        if browse.descending {
            artists.reverse();
        }
        let total = artists.len() as i64;
        let items = artists
            .into_iter()
            .skip(browse.offset.max(0) as usize)
            .take(browse.limit.max(0) as usize)
            .collect();
        Ok(RemotePage { items, total })
    }

    /// Alphabetic artist index straight from `getArtists`.
    pub async fn artist_index(&self) -> Result<Vec<ArtistIndexEntry>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(Vec::new());
        }
        let body = self.request("/rest/getArtists", &[]).await?;
        Ok(body
            .artists
            .unwrap_or_default()
            .index
            .into_iter()
            .map(|bucket| ArtistIndexEntry {
                name: bucket.name,
                artists: bucket.artist.iter().map(artist_view).collect(),
            })
            .collect())
    }

    /// One artist by id. Out-of-scope ids read as absent.
    pub async fn artist_detail(&self, id: &str) -> Result<Option<ArtistView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(None);
        }
        if self.folder_ids.is_some() {
            let artists = self.artist_list().await?;
            if !artists.iter().any(|artist| artist.id == id) {
                return Ok(None);
            }
        }
        let body = self
            .unscoped_request("/rest/getArtist", &params(&[("id", id)]))
            .await?;
        Ok(body.artist.as_ref().map(artist_view))
    }

    /// Track browse via `search3`. An empty query is spelled `""`, and the
    /// total follows the same stats-or-heuristic rule as albums.
    pub async fn tracks(
        &self,
        browse: &TrackBrowse,
    ) -> Result<RemotePage<TrackView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_page());
        }
        let query = if browse.search.is_empty() {
            "\"\""
        } else {
            browse.search.as_str()
        };
        let limit = browse.limit.to_string();
        let offset = browse.offset.to_string();
        let pairs = params(&[
            ("query", query),
            ("artistCount", "0"),
            ("albumCount", "0"),
            ("songCount", &limit),
            ("songOffset", &offset),
        ]);
        let body = self.request("/rest/search3", &pairs).await?;
        let items: Vec<TrackView> = body
            .search_result3
            .unwrap_or_default()
            .song
            .iter()
            .map(track_view)
            .collect();
        let total = if items.len() as i64 >= browse.limit {
            self.stats()
                .await
                .map(|stats| stats.total_tracks)
                .unwrap_or_else(|_| browse.offset + items.len() as i64 + 1)
        } else {
            browse.offset + items.len() as i64
        };
        Ok(RemotePage { items, total })
    }

    /// Unified search across the three `search3` buckets.
    pub async fn search(&self, query: &str, limit: i64) -> Result<SearchResults, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(SearchResults {
                artists: Vec::new(),
                albums: Vec::new(),
                tracks: Vec::new(),
            });
        }
        let limit = limit.to_string();
        let pairs = params(&[
            ("query", query),
            ("artistCount", &limit),
            ("albumCount", &limit),
            ("songCount", &limit),
        ]);
        let result = self
            .request("/rest/search3", &pairs)
            .await?
            .search_result3
            .unwrap_or_default();
        Ok(SearchResults {
            artists: result.artist.iter().map(artist_view).collect(),
            albums: result.album.iter().map(album_view).collect(),
            tracks: result.song.iter().map(track_view).collect(),
        })
    }

    /// Recently played albums via `getAlbumList2 type=recent`.
    pub async fn recent(&self, limit: i64) -> Result<Vec<AlbumView>, AdapterError> {
        self.album_feed("recent", limit).await
    }

    /// Recently added albums via `getAlbumList2 type=newest`.
    pub async fn recently_added(&self, limit: i64) -> Result<Vec<AlbumView>, AdapterError> {
        self.album_feed("newest", limit).await
    }

    /// Starred artists, albums, and songs via `getStarred2`, up to `limit`
    /// of each (the endpoint answers everything at once).
    pub async fn favorites(&self, limit: i64) -> Result<FavoritesView, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(empty_favorites());
        }
        let limit = limit.max(0) as usize;
        let starred = self
            .request("/rest/getStarred2", &[])
            .await?
            .starred2
            .unwrap_or_default();
        Ok(FavoritesView {
            artists: starred.artist.iter().take(limit).map(artist_view).collect(),
            albums: starred
                .album
                .iter()
                .filter(|album| known_name(album.display_name()))
                .take(limit)
                .map(album_view)
                .collect(),
            tracks: starred.song.iter().take(limit).map(track_view).collect(),
        })
    }

    /// Genre labels via `getGenres`, unscoped.
    pub async fn genres(&self) -> Result<Vec<String>, AdapterError> {
        self.require_configured()?;
        let body = self.unscoped_request("/rest/getGenres", &[]).await?;
        Ok(body
            .genres
            .unwrap_or_default()
            .genre
            .into_iter()
            .filter_map(|genre| genre.value.or(genre.name))
            .filter(|name| !name.is_empty())
            .collect())
    }

    /// Songs carrying one genre via `getSongsByGenre`.
    pub async fn genre_songs(
        &self,
        genre: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(Vec::new());
        }
        let (limit, offset) = (limit.to_string(), offset.to_string());
        let pairs = params(&[("genre", genre), ("count", &limit), ("offset", &offset)]);
        let body = self.request("/rest/getSongsByGenre", &pairs).await?;
        Ok(songs(body.songs_by_genre))
    }

    /// The first `search3` album carrying `mbid` as its `musicBrainzId`,
    /// inside the folder scope.
    pub async fn mbid_search(&self, mbid: &str) -> Result<Option<String>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(None);
        }
        let pairs = params(&[
            ("query", mbid),
            ("artistCount", "0"),
            ("albumCount", "50"),
            ("songCount", "0"),
        ]);
        let result = self
            .request("/rest/search3", &pairs)
            .await?
            .search_result3
            .unwrap_or_default();
        Ok(result
            .album
            .iter()
            .find(|album| album.music_brainz_id.as_deref() == Some(mbid))
            .map(|album| album.id.clone()))
    }

    /// Every album that carries a `musicBrainzId`, listed folder by folder
    /// with `getAlbumList2` so each entry records its folder, at most `cap`
    /// entries.
    pub async fn album_index(&self, cap: usize) -> Result<Vec<IndexedAlbum>, AdapterError> {
        let mut index = Vec::new();
        let mut pages = 0;
        for (folder, _) in self.music_folders().await? {
            let lister = self.in_folder(&folder);
            let mut offset = 0;
            while index.len() < cap && pages < INDEX_MAX_PAGES {
                pages += 1;
                let page = lister
                    .album_list("alphabeticalByName", INDEX_PAGE, offset, None, None)
                    .await?;
                for album in &page {
                    if let Some(entry) = album
                        .music_brainz_id
                        .as_deref()
                        .and_then(|mbid| indexed(mbid, &album.id, Some(&folder)))
                    {
                        index.push(entry);
                    }
                }
                if (page.len() as i64) < INDEX_PAGE {
                    break;
                }
                offset += INDEX_PAGE;
            }
        }
        index.truncate(cap);
        Ok(index)
    }

    /// One album feed (`recent`, `newest`), named albums only.
    async fn album_feed(
        &self,
        list_type: &str,
        limit: i64,
    ) -> Result<Vec<AlbumView>, AdapterError> {
        self.require_configured()?;
        if self.scope_is_empty() {
            return Ok(Vec::new());
        }
        let raw = self.album_list(list_type, limit, 0, None, None).await?;
        Ok(raw
            .iter()
            .filter(|album| known_name(album.display_name()))
            .map(album_view)
            .collect())
    }

    /// `getAlbum`, unscoped. None is absence.
    async fn get_album(&self, id: &str) -> Result<Option<Album>, AdapterError> {
        match self
            .unscoped_request("/rest/getAlbum", &params(&[("id", id)]))
            .await
        {
            Ok(body) => Ok(body.album),
            Err(AdapterError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Scoped `getAlbumList2` with the genre/year parameter rules.
    pub(super) async fn album_list(
        &self,
        list_type: &str,
        size: i64,
        offset: i64,
        genre: Option<&str>,
        years: Option<(i32, i32)>,
    ) -> Result<Vec<Album>, AdapterError> {
        let mut pairs = vec![
            ("type".to_owned(), list_type.to_owned()),
            ("size".to_owned(), size.to_string()),
            ("offset".to_owned(), offset.to_string()),
        ];
        if list_type == "byGenre"
            && let Some(genre) = genre
        {
            pairs.push(("genre".to_owned(), genre.to_owned()));
        }
        if list_type == "byYear" {
            let (from, to) = years.unwrap_or((0, 9999));
            pairs.push(("fromYear".to_owned(), from.to_string()));
            pairs.push(("toYear".to_owned(), to.to_string()));
        }
        let body = self.request("/rest/getAlbumList2", &pairs).await?;
        Ok(body.album_list2.unwrap_or_default().album)
    }

    /// Full scoped artist list, flattened out of the index buckets.
    pub(super) async fn artist_list(&self) -> Result<Vec<ArtistView>, AdapterError> {
        let body = self.request("/rest/getArtists", &[]).await?;
        Ok(body
            .artists
            .unwrap_or_default()
            .index
            .iter()
            .flat_map(|bucket| bucket.artist.iter().map(artist_view))
            .collect())
    }

    /// Scope check for album detail: the album must appear in a scoped
    /// name search.
    async fn album_in_scope(&self, album: &Album) -> Result<bool, AdapterError> {
        let name = album.display_name();
        if !known_name(name) {
            return Ok(false);
        }
        let pairs = params(&[
            ("query", name),
            ("artistCount", "0"),
            ("albumCount", "500"),
            ("songCount", "0"),
        ]);
        let result = self
            .request("/rest/search3", &pairs)
            .await?
            .search_result3
            .unwrap_or_default();
        Ok(result
            .album
            .iter()
            .any(|candidate| candidate.id == album.id))
    }
}

/// Client-side reversal rule for album sorts: descending name and
/// non-descending recency both reverse.
fn needs_reverse(sort_by: &str, descending: bool, has_genre: bool) -> bool {
    if has_genre {
        return false;
    }
    matches!(
        (sort_by, descending),
        ("name", true) | ("date_added", false)
    )
}

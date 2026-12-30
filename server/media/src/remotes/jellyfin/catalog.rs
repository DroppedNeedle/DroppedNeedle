//! Jellyfin catalog browsing: albums, artists, tracks, search, favorites, genres, facets, and index.

use super::super::jellyfin_models::{Item, NamedPage, QueryFilters};
use super::super::models::{
    AlbumView, ArtistIndexEntry, ArtistView, FavoritesView, FilterFacetsView, SearchResults,
    TrackView,
};
use super::super::shared::params;
use super::super::source::{AdapterError, AlbumBrowse, ArtistBrowse, RemotePage, TrackBrowse};
use super::super::transport::request_id;
use super::super::warmup::{INDEX_MAX_PAGES, IndexedAlbum, indexed};
use super::{
    ArtistPlays, JellyfinAdapter, MBID_BATCH, album_view, artist_view, page_of, track_view,
};

impl JellyfinAdapter {
    /// Every album that carries a release-group or release id, 500 rows per
    /// page, at most `cap` entries. Jellyfin has no folder scope here: the
    /// caller's account is checked by reading the album with it.
    pub async fn album_index(&self, cap: usize) -> Result<Vec<IndexedAlbum>, AdapterError> {
        let mut index = Vec::new();
        let mut offset: i64 = 0;
        for _ in 0..INDEX_MAX_PAGES {
            if index.len() >= cap {
                break;
            }
            let mut query = params(&[
                ("includeItemTypes", "MusicAlbum"),
                ("recursive", "true"),
                ("Fields", "ProviderIds"),
            ]);
            query.extend(self.paged_params(MBID_BATCH, offset));
            let page = self.items("/Items", &query).await?;
            if page.items.is_empty() {
                break;
            }
            for item in &page.items {
                for key in ["MusicBrainzReleaseGroup", "MusicBrainzAlbum"] {
                    if let Some(entry) = item
                        .provider(key)
                        .and_then(|mbid| indexed(&mbid, &item.id, None))
                    {
                        index.push(entry);
                    }
                }
            }
            offset += MBID_BATCH;
            if offset >= page.total_record_count.unwrap_or(0) {
                break;
            }
        }
        index.truncate(cap);
        Ok(index)
    }

    /// One page of albums with genre and year filters.
    pub async fn albums(
        &self,
        browse: &AlbumBrowse,
    ) -> Result<RemotePage<AlbumView>, AdapterError> {
        self.require_configured()?;
        let mut query = params(&[
            ("includeItemTypes", "MusicAlbum"),
            ("recursive", "true"),
            ("sortBy", sort_or(&browse.sort_by, "SortName")),
            ("sortOrder", order_word(browse.descending)),
            ("enableUserData", "true"),
            ("Fields", "ProviderIds,ChildCount"),
        ]);
        query.push(("limit".to_owned(), browse.limit.to_string()));
        query.push(("startIndex".to_owned(), browse.offset.to_string()));
        if !browse.genre.is_empty() {
            query.push(("genres".to_owned(), browse.genre.clone()));
        }
        if let Some(year) = browse.year {
            query.push(("years".to_owned(), year.to_string()));
        }
        if !browse.tags.is_empty() {
            query.push(("tags".to_owned(), browse.tags.clone()));
        }
        if !browse.studios.is_empty() {
            query.push(("studios".to_owned(), browse.studios.clone()));
        }
        let page = self.items("/Items", &query).await?;
        Ok(page_of(page, album_view))
    }

    /// One album by id. None is absence (404).
    pub async fn album_detail(&self, id: &str) -> Result<Option<AlbumView>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let item: Option<Item> = self
            .get(
                &format!("/Items/{id}"),
                &params(&[("Fields", "ProviderIds,ChildCount")]),
            )
            .await?;
        Ok(item.as_ref().map(album_view))
    }

    /// Album tracks in index order.
    pub async fn album_tracks(&self, id: &str) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let query = params(&[
            ("albumIds", id),
            ("includeItemTypes", "Audio"),
            ("sortBy", "IndexNumber"),
            ("sortOrder", "Ascending"),
            ("recursive", "true"),
            ("enableUserData", "true"),
            ("Fields", "ProviderIds,MediaStreams"),
        ]);
        let page = self.items("/Items", &query).await?;
        Ok(page.items.iter().map(track_view).collect())
    }

    /// One page of artists.
    pub async fn artists(
        &self,
        browse: &ArtistBrowse,
    ) -> Result<RemotePage<ArtistView>, AdapterError> {
        self.require_configured()?;
        let mut query = params(&[
            ("sortBy", sort_or(&browse.sort_by, "SortName")),
            ("sortOrder", order_word(browse.descending)),
            ("enableUserData", "true"),
            ("Fields", "ProviderIds"),
        ]);
        query.push(("limit".to_owned(), browse.limit.to_string()));
        query.push(("startIndex".to_owned(), browse.offset.to_string()));
        if !browse.search.is_empty() {
            query.push(("searchTerm".to_owned(), browse.search.clone()));
        }
        let page = self.items("/Artists", &query).await?;
        Ok(page_of(page, artist_view))
    }

    /// Full alphabetic artist index, bucketed client-side.
    pub async fn artist_index(&self) -> Result<Vec<ArtistIndexEntry>, AdapterError> {
        self.require_configured()?;
        let mut entries: Vec<ArtistView> = Vec::new();
        let mut offset: i64 = 0;
        loop {
            let page = self
                .artists(&ArtistBrowse {
                    limit: 500,
                    offset,
                    ..ArtistBrowse::default()
                })
                .await?;
            if page.items.is_empty() {
                break;
            }
            entries.extend(page.items);
            offset += 500;
            if offset >= page.total {
                break;
            }
        }
        Ok(bucket_index(entries))
    }

    /// One artist by id. None is absence (404).
    pub async fn artist_detail(&self, id: &str) -> Result<Option<ArtistView>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let item: Option<Item> = self
            .get(
                &format!("/Items/{id}"),
                &params(&[("Fields", "ProviderIds")]),
            )
            .await?;
        Ok(item.as_ref().map(artist_view))
    }

    /// One page of tracks.
    pub async fn tracks(
        &self,
        browse: &TrackBrowse,
    ) -> Result<RemotePage<TrackView>, AdapterError> {
        self.require_configured()?;
        let mut query = params(&[
            ("includeItemTypes", "Audio"),
            ("recursive", "true"),
            ("sortBy", sort_or(&browse.sort_by, "SortName")),
            ("sortOrder", order_word(browse.descending)),
            ("enableUserData", "true"),
            ("Fields", "ProviderIds,MediaStreams"),
        ]);
        query.push(("limit".to_owned(), browse.limit.to_string()));
        query.push(("startIndex".to_owned(), browse.offset.to_string()));
        if !browse.search.is_empty() {
            query.push(("searchTerm".to_owned(), browse.search.clone()));
        }
        if !browse.genre.is_empty() {
            query.push(("genres".to_owned(), browse.genre.clone()));
        }
        let page = self.items("/Items", &query).await?;
        Ok(page_of(page, track_view))
    }

    /// Free-text search via `/Search/Hints`, bucketed by item type.
    pub async fn search(&self, query: &str, limit: i64) -> Result<SearchResults, AdapterError> {
        self.require_configured()?;
        let mut pairs = params(&[
            ("searchTerm", query),
            ("includeItemTypes", "MusicAlbum,Audio,MusicArtist"),
            ("Fields", "ProviderIds"),
        ]);
        pairs.push(("limit".to_owned(), limit.to_string()));
        let hints = self.hints(&pairs).await?;
        let mut results = SearchResults {
            artists: Vec::new(),
            albums: Vec::new(),
            tracks: Vec::new(),
        };
        for hint in &hints {
            match hint.kind.as_deref().unwrap_or("") {
                "MusicArtist" => results.artists.push(artist_view(hint)),
                "MusicAlbum" => results.albums.push(album_view(hint)),
                "Audio" => results.tracks.push(track_view(hint)),
                _ => {}
            }
        }
        Ok(results)
    }

    /// Recently played albums: played Audio items, album ids deduped in
    /// play order, details fetched per album.
    pub async fn recent(&self, limit: i64) -> Result<Vec<AlbumView>, AdapterError> {
        self.require_configured()?;
        if self.user_id.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = params(&[
            ("includeItemTypes", "Audio"),
            ("sortBy", "DatePlayed"),
            ("sortOrder", "Descending"),
            ("isPlayed", "true"),
            ("enableUserData", "true"),
            ("recursive", "true"),
            ("Fields", "ProviderIds"),
        ]);
        query.push(("limit".to_owned(), limit.to_string()));
        let page = self.items("/Items", &query).await?;
        let mut seen = std::collections::HashSet::new();
        let mut album_ids: Vec<String> = Vec::new();
        for item in &page.items {
            let album_id = item
                .album_id
                .clone()
                .or_else(|| item.parent_id.clone())
                .unwrap_or_default();
            if album_id.is_empty() || !seen.insert(album_id.clone()) {
                continue;
            }
            album_ids.push(album_id);
            if album_ids.len() as i64 >= limit {
                break;
            }
        }
        let mut albums = Vec::new();
        for album_id in album_ids {
            if let Some(album) = self.album_detail(&album_id).await? {
                albums.push(album);
            }
        }
        Ok(albums)
    }

    /// Recently added albums via `/Items/Latest`.
    pub async fn recently_added(&self, limit: i64) -> Result<Vec<AlbumView>, AdapterError> {
        self.require_configured()?;
        if self.user_id.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = params(&[
            ("includeItemTypes", "MusicAlbum"),
            ("enableUserData", "true"),
        ]);
        query.push(("limit".to_owned(), limit.to_string()));
        let items: Option<Vec<Item>> = self.get("/Items/Latest", &query).await?;
        Ok(items.unwrap_or_default().iter().map(album_view).collect())
    }

    /// Favorite artists, albums, and tracks, up to `limit` of each.
    pub async fn favorites(&self, limit: i64) -> Result<FavoritesView, AdapterError> {
        self.require_configured()?;
        if self.user_id.is_empty() {
            return Ok(FavoritesView {
                artists: Vec::new(),
                albums: Vec::new(),
                tracks: Vec::new(),
            });
        }
        let limit = limit.to_string();
        let mut artist_query = params(&[
            ("isFavorite", "true"),
            ("enableUserData", "true"),
            ("Fields", "ProviderIds"),
        ]);
        artist_query.push(("limit".to_owned(), limit.clone()));
        let mut album_query = params(&[
            ("includeItemTypes", "MusicAlbum"),
            ("isFavorite", "true"),
            ("enableUserData", "true"),
            ("recursive", "true"),
        ]);
        album_query.push(("limit".to_owned(), limit.clone()));
        let mut track_query = params(&[
            ("includeItemTypes", "Audio"),
            ("isFavorite", "true"),
            ("enableUserData", "true"),
            ("recursive", "true"),
            ("Fields", "ProviderIds,MediaStreams"),
        ]);
        track_query.push(("limit".to_owned(), limit));
        let artists = self.items("/Artists", &artist_query).await?;
        let albums = self.items("/Items", &album_query).await?;
        let tracks = self.items("/Items", &track_query).await?;
        Ok(FavoritesView {
            artists: artists.items.iter().map(artist_view).collect(),
            albums: albums.items.iter().map(album_view).collect(),
            tracks: tracks.items.iter().map(track_view).collect(),
        })
    }

    /// Most-played artists: `PlayCount` sort with the zero-play filter.
    pub async fn most_played_artists(&self, limit: i64) -> Result<Vec<ArtistView>, AdapterError> {
        self.require_configured()?;
        if self.user_id.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = params(&[
            ("sortBy", "PlayCount"),
            ("sortOrder", "Descending"),
            ("enableUserData", "true"),
        ]);
        query.push(("limit".to_owned(), limit.to_string()));
        let page = self.items("/Artists", &query).await?;
        Ok(page
            .items
            .iter()
            .filter(|item| item.play_count() > 0)
            .map(artist_view)
            .collect())
    }

    /// Most-played artists with the play data behind them: play count and
    /// the last play, shaped the way Rediscover reads it.
    pub async fn most_played_artist_plays(
        &self,
        limit: i64,
    ) -> Result<Vec<ArtistPlays>, AdapterError> {
        self.require_configured()?;
        if self.user_id.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = params(&[
            ("sortBy", "PlayCount"),
            ("sortOrder", "Descending"),
            ("enableUserData", "true"),
        ]);
        query.push(("limit".to_owned(), limit.to_string()));
        let page = self.items("/Artists", &query).await?;
        Ok(page
            .items
            .iter()
            .filter(|item| item.play_count() > 0)
            .map(|item| ArtistPlays {
                artist: artist_view(item),
                play_count: item.play_count(),
                last_played: item
                    .user_data
                    .as_ref()
                    .and_then(|data| data.last_played_date.clone()),
            })
            .collect())
    }

    /// Album filter facets via `/Items/Filters`:
    /// years newest first, tags and studios sorted, empty studios dropped.
    pub async fn filter_facets(&self) -> Result<FilterFacetsView, AdapterError> {
        self.require_configured()?;
        let filters: Option<QueryFilters> = self
            .get(
                "/Items/Filters",
                &params(&[("includeItemTypes", "MusicAlbum")]),
            )
            .await?;
        let filters = filters.unwrap_or_default();
        let mut years: Vec<i32> = filters
            .years
            .into_iter()
            .filter_map(|year| i32::try_from(year).ok())
            .collect();
        years.sort_unstable_by(|left, right| right.cmp(left));
        let mut tags: Vec<String> = filters
            .tags
            .into_iter()
            .filter(|tag| !tag.is_empty())
            .collect();
        tags.sort();
        let mut studios: Vec<String> = filters
            .studios
            .into_iter()
            .filter(|studio| !studio.is_empty())
            .collect();
        studios.sort();
        Ok(FilterFacetsView {
            years,
            tags,
            studios,
        })
    }

    /// Genre labels via `/MusicGenres`.
    pub async fn genres(&self) -> Result<Vec<String>, AdapterError> {
        self.require_configured()?;
        let page: Option<NamedPage> = self.get("/MusicGenres", &[]).await?;
        Ok(page
            .map(|page| page.items)
            .unwrap_or_default()
            .into_iter()
            .map(|genre| genre.name)
            .filter(|name| !name.is_empty())
            .collect())
    }

    /// Tracks carrying one genre label.
    pub async fn genre_songs(
        &self,
        genre: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<TrackView>, AdapterError> {
        let page = self
            .tracks(&TrackBrowse {
                limit,
                offset,
                genre: genre.to_owned(),
                ..TrackBrowse::default()
            })
            .await?;
        Ok(page.items)
    }

    /// The first `/Search/Hints` album carrying `mbid` as its
    /// `MusicBrainzReleaseGroup` or `MusicBrainzAlbum` id.
    pub async fn mbid_search(&self, mbid: &str) -> Result<Option<String>, AdapterError> {
        self.require_configured()?;
        let query = params(&[
            ("searchTerm", mbid),
            ("includeItemTypes", "MusicAlbum"),
            ("limit", "50"),
            ("Fields", "ProviderIds"),
        ]);
        let hints = self.hints(&query).await?;
        Ok(hints
            .iter()
            .find(|hint| {
                hint.provider("MusicBrainzReleaseGroup").as_deref() == Some(mbid)
                    || hint.provider("MusicBrainzAlbum").as_deref() == Some(mbid)
            })
            .map(|hint| hint.id.clone()))
    }
}

fn order_word(descending: bool) -> &'static str {
    if descending {
        "Descending"
    } else {
        "Ascending"
    }
}

fn sort_or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

fn bucket_index(mut artists: Vec<ArtistView>) -> Vec<ArtistIndexEntry> {
    artists.sort_by(|left, right| left.name.cmp(&right.name));
    let mut buckets: Vec<ArtistIndexEntry> = Vec::new();
    for artist in artists {
        let key = artist
            .name
            .chars()
            .next()
            .map(|letter| letter.to_uppercase().to_string())
            .unwrap_or_else(|| "#".to_owned());
        match buckets.last_mut() {
            Some(bucket) if bucket.name == key => bucket.artists.push(artist),
            _ => buckets.push(ArtistIndexEntry {
                name: key,
                artists: vec![artist],
            }),
        }
    }
    buckets
}

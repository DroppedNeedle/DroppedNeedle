//! Plex catalog browsing: albums, artists, tracks, search, recent feeds, taxonomy, and index.

use std::collections::HashSet;

use super::super::models::{
    AlbumView, ArtistIndexEntry, ArtistView, DiscoveryHubView, DiscoveryView, FavoritesView,
    SearchResults, SourceName, TrackView,
};
use super::super::plex_models::{Container, Metadata};
use super::super::shared::params;
use super::super::source::{AdapterError, AlbumBrowse, ArtistBrowse, RemotePage, TrackBrowse};
use super::super::transport::request_id;
use super::super::warmup::{INDEX_MAX_PAGES, INDEX_PAGE, IndexedAlbum, indexed};
use super::{
    PlexAdapter, album_view, album_views, artist_view, empty_page, track_view, track_views,
};

/// Album list filters for one section query.
#[derive(Debug, Clone, Copy)]
struct AlbumFilters<'a> {
    /// Genre label, empty for none.
    genre: &'a str,
    /// Decade in `"2020s"` spelling, empty for none.
    decade: &'a str,
    /// Exact year, empty for none. Wins over the decade.
    exact_year: &'a str,
    /// Mood label, empty for none.
    mood: &'a str,
}

impl PlexAdapter {
    /// One page of albums. A single section pages upstream; several merge
    /// client-side (fetch `offset + size` per section, dedupe, sort, slice).
    pub async fn albums(
        &self,
        browse: &AlbumBrowse,
    ) -> Result<RemotePage<AlbumView>, AdapterError> {
        let sections = self.resolve_sections().await?;
        self.albums_in(&sections, browse).await
    }

    pub(super) async fn albums_in(
        &self,
        sections: &[String],
        browse: &AlbumBrowse,
    ) -> Result<RemotePage<AlbumView>, AdapterError> {
        if sections.is_empty() {
            return Ok(empty_page());
        }
        let sort = plex_sort(&browse.sort_by, browse.descending);
        // An exact year filters exactly; the "2020s" decade spelling
        // expands to a year list only when no exact year is set.
        let (exact_year, decade) = match browse.year {
            Some(year) => (year.to_string(), String::new()),
            None => (String::new(), browse.decade.clone()),
        };
        let filters = AlbumFilters {
            genre: &browse.genre,
            decade: &decade,
            exact_year: &exact_year,
            mood: &browse.mood,
        };
        if let [section] = sections {
            let container = self
                .section_albums(section, browse.limit, browse.offset, &sort, filters)
                .await?;
            let total = container
                .total_size
                .unwrap_or(container.metadata.len() as i64);
            let items = album_views(container.metadata.iter().filter(|row| known_title(row)))?;
            return Ok(RemotePage { items, total });
        }
        let fetch = browse.offset + browse.limit;
        let mut merged: Vec<Metadata> = Vec::new();
        let mut seen = HashSet::new();
        let mut total: i64 = 0;
        for section in sections {
            let container = self
                .section_albums(section, fetch, 0, &sort, filters)
                .await?;
            total += container
                .total_size
                .unwrap_or(container.metadata.len() as i64);
            for album in container.metadata {
                if seen.insert(album.rating_key().unwrap_or_default().to_owned()) {
                    merged.push(album);
                }
            }
        }
        sort_albums(&mut merged, &sort);
        if let Some(year) = browse.year {
            merged.retain(|album| album.year == Some(i64::from(year)));
            total = merged.len() as i64;
        } else if let Some((start, end)) = parse_decade(&decade) {
            merged.retain(|album| album.year.is_some_and(|year| year >= start && year <= end));
            total = merged.len() as i64;
        }
        let page = merged
            .iter()
            .skip(browse.offset.max(0) as usize)
            .take(browse.limit.max(0) as usize)
            .filter(|row| known_title(row));
        Ok(RemotePage {
            items: album_views(page)?,
            total,
        })
    }

    /// One album by rating key. None is absence.
    pub async fn album_detail(&self, id: &str) -> Result<Option<AlbumView>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let container = self
            .request(&format!("/library/metadata/{id}"), &[])
            .await?;
        container.metadata.first().map(album_view).transpose()
    }

    /// Album tracks via the metadata children endpoint.
    pub async fn album_tracks(&self, id: &str) -> Result<Vec<TrackView>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let container = self
            .request(&format!("/library/metadata/{id}/children"), &[])
            .await?;
        track_views(container.metadata.iter())
    }

    /// One page of artists, merged over the resolved sections.
    pub async fn artists(
        &self,
        browse: &ArtistBrowse,
    ) -> Result<RemotePage<ArtistView>, AdapterError> {
        let sections = self.resolve_sections().await?;
        if sections.is_empty() {
            return Ok(empty_page());
        }
        if let [section] = sections.as_slice() {
            return self.section_artists(section, browse).await;
        }
        let fetch = browse.offset + browse.limit;
        let mut merged: Vec<ArtistView> = Vec::new();
        let mut seen = HashSet::new();
        for section in &sections {
            let page = self
                .section_artists(
                    section,
                    &ArtistBrowse {
                        limit: fetch,
                        offset: 0,
                        search: browse.search.clone(),
                        ..ArtistBrowse::default()
                    },
                )
                .await?;
            for artist in page.items {
                if seen.insert(artist.id.clone()) {
                    merged.push(artist);
                }
            }
        }
        merged.sort_by(|left, right| left.name.cmp(&right.name));
        if browse.descending {
            merged.reverse();
        }
        let total = merged.len() as i64;
        let items = merged
            .into_iter()
            .skip(browse.offset.max(0) as usize)
            .take(browse.limit.max(0) as usize)
            .collect();
        Ok(RemotePage { items, total })
    }

    /// Full alphabetic artist index, bucketed client-side.
    pub async fn artist_index(&self) -> Result<Vec<ArtistIndexEntry>, AdapterError> {
        let page = self
            .artists(&ArtistBrowse {
                limit: 10_000,
                ..ArtistBrowse::default()
            })
            .await?;
        Ok(bucket_index(page.items))
    }

    /// One artist by rating key. None is absence.
    pub async fn artist_detail(&self, id: &str) -> Result<Option<ArtistView>, AdapterError> {
        self.require_configured()?;
        let id = request_id(id)?;
        let container = self
            .request(&format!("/library/metadata/{id}"), &[])
            .await?;
        container.metadata.first().map(artist_view).transpose()
    }

    /// One page of tracks, merged over the resolved sections.
    pub async fn tracks(
        &self,
        browse: &TrackBrowse,
    ) -> Result<RemotePage<TrackView>, AdapterError> {
        let sections = self.resolve_sections().await?;
        if sections.is_empty() {
            return Ok(empty_page());
        }
        let sort = plex_sort(&browse.sort_by, browse.descending);
        if let [section] = sections.as_slice() {
            return self.section_tracks(section, browse, &sort).await;
        }
        let fetch = browse.offset + browse.limit;
        let mut merged: Vec<TrackView> = Vec::new();
        let mut seen = HashSet::new();
        let mut total: i64 = 0;
        for section in &sections {
            let page = self
                .section_tracks(
                    section,
                    &TrackBrowse {
                        limit: fetch,
                        offset: 0,
                        search: browse.search.clone(),
                        genre: browse.genre.clone(),
                        ..TrackBrowse::default()
                    },
                    &sort,
                )
                .await?;
            total += page.total;
            for track in page.items {
                if seen.insert(track.id.clone()) {
                    merged.push(track);
                }
            }
        }
        merged.sort_by(|left, right| left.title.cmp(&right.title));
        if browse.descending {
            merged.reverse();
        }
        let items = merged
            .into_iter()
            .skip(browse.offset.max(0) as usize)
            .take(browse.limit.max(0) as usize)
            .collect();
        Ok(RemotePage { items, total })
    }

    /// Unified search over the typed hub array.
    pub async fn search(&self, query: &str, limit: i64) -> Result<SearchResults, AdapterError> {
        let sections = self.resolve_sections().await?;
        let mut results = SearchResults {
            artists: Vec::new(),
            albums: Vec::new(),
            tracks: Vec::new(),
        };
        let mut seen = HashSet::new();
        let targets: Vec<Option<String>> = if sections.is_empty() {
            vec![None]
        } else {
            sections.into_iter().map(Some).collect()
        };
        let limit = limit.to_string();
        for section in targets {
            let mut pairs = params(&[("query", query), ("limit", &limit)]);
            if let Some(section) = &section {
                pairs.push(("sectionId".to_owned(), section.clone()));
            }
            let container = self.request("/hubs/search", &pairs).await?;
            for hub in &container.hub {
                let hub_type = hub.kind.as_deref().unwrap_or("");
                for item in &hub.metadata {
                    let key = format!("{hub_type}:{}", item.rating_key()?);
                    if !seen.insert(key) {
                        continue;
                    }
                    match hub_type {
                        "album" => results.albums.push(album_view(item)?),
                        "track" => results.tracks.push(track_view(item)?),
                        "artist" => results.artists.push(artist_view(item)?),
                        _ => {}
                    }
                }
            }
        }
        Ok(results)
    }

    /// Recently viewed albums, newest first, falling back to recently added
    /// when nothing was viewed yet.
    pub async fn recent(&self, limit: i64) -> Result<Vec<AlbumView>, AdapterError> {
        let sections = self.resolve_sections().await?;
        self.recent_in(&sections, limit).await
    }

    pub(super) async fn recent_in(
        &self,
        sections: &[String],
        limit: i64,
    ) -> Result<Vec<AlbumView>, AdapterError> {
        let viewed = self
            .album_feed_in(sections, "recentlyViewed", limit, |album| {
                album.last_viewed_at
            })
            .await?;
        if !viewed.is_empty() {
            return Ok(viewed);
        }
        self.recently_added_in(sections, limit).await
    }

    /// Recently added albums via `recentlyAdded`, newest first.
    pub async fn recently_added(&self, limit: i64) -> Result<Vec<AlbumView>, AdapterError> {
        let sections = self.resolve_sections().await?;
        self.recently_added_in(&sections, limit).await
    }

    pub(super) async fn recently_added_in(
        &self,
        sections: &[String],
        limit: i64,
    ) -> Result<Vec<AlbumView>, AdapterError> {
        self.album_feed_in(sections, "recentlyAdded", limit, |album| album.added_at)
            .await
    }

    /// Plex exposes no favorites endpoint; the unified shape stays empty.
    pub async fn favorites(&self, _limit: i64) -> Result<FavoritesView, AdapterError> {
        self.require_configured()?;
        Ok(FavoritesView {
            artists: Vec::new(),
            albums: Vec::new(),
            tracks: Vec::new(),
        })
    }

    /// Genre labels unioned over the resolved sections.
    pub async fn genres(&self) -> Result<Vec<String>, AdapterError> {
        self.taxonomy("genre").await
    }

    /// Mood labels unioned over the resolved sections.
    pub async fn moods(&self) -> Result<Vec<String>, AdapterError> {
        self.taxonomy("mood").await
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

    /// Discovery shelves via `/hubs/sections/{section}?count=`, album-type
    /// hubs only: the first configured section, `Metadata` rows as albums.
    /// Empty shelves when nothing resolves or the hubs call is declined.
    pub async fn discovery(&self, count: i64) -> Result<DiscoveryView, AdapterError> {
        self.require_configured()?;
        let empty = || DiscoveryView {
            source: SourceName::Plex,
            hubs: Vec::new(),
        };
        let sections = self.resolve_sections().await?;
        let Some(section) = sections.first() else {
            return Ok(empty());
        };
        let count = count.to_string();
        let container = match self
            .request(
                &format!("/hubs/sections/{section}"),
                &params(&[("count", &count)]),
            )
            .await
        {
            Ok(container) => container,
            Err(AdapterError::Api(detail)) => {
                tracing::debug!(%detail, "plex declined the discovery hubs");
                return Ok(empty());
            }
            Err(other) => return Err(other),
        };
        let mut hubs = Vec::new();
        for hub in &container.hub {
            if hub.kind.as_deref() != Some("album") {
                continue;
            }
            let albums = album_views(hub.metadata.iter())?;
            if albums.is_empty() {
                continue;
            }
            hubs.push(DiscoveryHubView {
                title: hub.title.clone().unwrap_or_default(),
                hub_type: "album".to_owned(),
                albums,
            });
        }
        Ok(DiscoveryView {
            source: SourceName::Plex,
            hubs,
        })
    }

    /// The first album in the per-section search for `mbid` whose `mbid://`
    /// guid carries it.
    pub async fn mbid_search(&self, mbid: &str) -> Result<Option<String>, AdapterError> {
        let results = self.search(mbid, 50).await?;
        Ok(results
            .albums
            .into_iter()
            .find(|album| {
                album.release_mbid.as_deref() == Some(mbid)
                    || album.release_group_mbid.as_deref() == Some(mbid)
            })
            .map(|album| album.id))
    }

    /// Every album with an `mbid://` guid, section by section, at most `cap`
    /// entries, each recording its section.
    pub async fn album_index(&self, cap: usize) -> Result<Vec<IndexedAlbum>, AdapterError> {
        let size = INDEX_PAGE.to_string();
        let mut index = Vec::new();
        let mut pages = 0;
        for section in self.resolve_sections().await? {
            let mut offset = 0;
            while index.len() < cap && pages < INDEX_MAX_PAGES {
                pages += 1;
                let start = offset.to_string();
                // List answers leave out the `Guid` children unless asked
                // for them with `includeGuids=1`, as python-plexapi does. Not
                // verified against a live server: none was reachable here.
                let container = self
                    .request(
                        &format!("/library/sections/{section}/all"),
                        &params(&[
                            ("type", "9"),
                            ("X-Plex-Container-Start", &start),
                            ("X-Plex-Container-Size", &size),
                            ("sort", "titleSort"),
                            ("includeGuids", "1"),
                        ]),
                    )
                    .await?;
                for album in &container.metadata {
                    let (Some(mbid), Ok(id)) = (album.mbid(), album.rating_key()) else {
                        continue;
                    };
                    if let Some(entry) = indexed(&mbid, id, Some(&section)) {
                        index.push(entry);
                    }
                }
                offset += INDEX_PAGE;
                let total = container.total_size.unwrap_or(0);
                if (container.metadata.len() as i64) < INDEX_PAGE || offset >= total {
                    break;
                }
            }
        }
        index.truncate(cap);
        Ok(index)
    }

    /// Whether an album listed under section `scope` is inside the pinned
    /// sections, or any music section when nothing is pinned.
    pub async fn holds(&self, scope: Option<&str>) -> Result<bool, AdapterError> {
        let Some(section) = scope else {
            return Ok(false);
        };
        Ok(self
            .resolve_sections()
            .await?
            .iter()
            .any(|key| key == section))
    }

    /// One album feed (`recentlyViewed`, `recentlyAdded`) merged over the
    /// sections, newest first by `stamp`, named albums only.
    async fn album_feed_in(
        &self,
        sections: &[String],
        feed: &str,
        limit: i64,
        stamp: fn(&Metadata) -> Option<i64>,
    ) -> Result<Vec<AlbumView>, AdapterError> {
        let size = limit.to_string();
        let mut rows: Vec<Metadata> = Vec::new();
        for section in sections {
            let container = self
                .request(
                    &format!("/library/sections/{section}/{feed}"),
                    &params(&[("type", "9"), ("X-Plex-Container-Size", &size)]),
                )
                .await?;
            rows.extend(container.metadata);
        }
        rows.sort_by_key(|row| std::cmp::Reverse(stamp(row).unwrap_or(0)));
        album_views(
            rows.iter()
                .take(limit.max(0) as usize)
                .filter(|row| known_title(row)),
        )
    }

    /// Labels from one section taxonomy (`genre`, `mood`), unioned and
    /// sorted.
    async fn taxonomy(&self, kind: &str) -> Result<Vec<String>, AdapterError> {
        let sections = self.resolve_sections().await?;
        self.taxonomy_in(&sections, kind).await
    }

    pub(super) async fn taxonomy_in(
        &self,
        sections: &[String],
        kind: &str,
    ) -> Result<Vec<String>, AdapterError> {
        let mut labels = HashSet::new();
        for section in sections {
            let container = self
                .request(&format!("/library/sections/{section}/{kind}"), &[])
                .await?;
            for directory in container.directory {
                if let Some(title) = directory.title.filter(|title| !title.is_empty()) {
                    labels.insert(title);
                }
            }
        }
        let mut sorted: Vec<String> = labels.into_iter().collect();
        sorted.sort();
        Ok(sorted)
    }

    async fn section_albums(
        &self,
        section: &str,
        size: i64,
        offset: i64,
        sort: &str,
        filters: AlbumFilters<'_>,
    ) -> Result<Container, AdapterError> {
        let (offset, size) = (offset.to_string(), size.to_string());
        let mut pairs = params(&[
            ("type", "9"),
            ("X-Plex-Container-Start", &offset),
            ("X-Plex-Container-Size", &size),
            ("sort", sort),
        ]);
        if !filters.genre.is_empty() {
            pairs.push(("genre".to_owned(), filters.genre.to_owned()));
        }
        if !filters.mood.is_empty() {
            pairs.push(("mood".to_owned(), filters.mood.to_owned()));
        }
        if !filters.exact_year.is_empty() {
            pairs.push(("year".to_owned(), filters.exact_year.to_owned()));
        } else if let Some(years) = decade_years(filters.decade) {
            pairs.push(("year".to_owned(), years));
        }
        self.request(&format!("/library/sections/{section}/all"), &pairs)
            .await
    }

    async fn section_artists(
        &self,
        section: &str,
        browse: &ArtistBrowse,
    ) -> Result<RemotePage<ArtistView>, AdapterError> {
        let (offset, limit) = (browse.offset.to_string(), browse.limit.to_string());
        let mut pairs = params(&[
            ("type", "8"),
            ("X-Plex-Container-Start", &offset),
            ("X-Plex-Container-Size", &limit),
        ]);
        if !browse.search.is_empty() {
            pairs.push(("title".to_owned(), browse.search.clone()));
        }
        let container = self
            .request(&format!("/library/sections/{section}/all"), &pairs)
            .await?;
        let total = container
            .total_size
            .unwrap_or(container.metadata.len() as i64);
        let mut items = container
            .metadata
            .iter()
            .map(artist_view)
            .collect::<Result<Vec<_>, _>>()?;
        if browse.descending {
            items.reverse();
        }
        Ok(RemotePage { items, total })
    }

    async fn section_tracks(
        &self,
        section: &str,
        browse: &TrackBrowse,
        sort: &str,
    ) -> Result<RemotePage<TrackView>, AdapterError> {
        let (offset, limit) = (browse.offset.to_string(), browse.limit.to_string());
        let mut pairs = params(&[
            ("type", "10"),
            ("sort", sort),
            ("X-Plex-Container-Start", &offset),
            ("X-Plex-Container-Size", &limit),
        ]);
        if !browse.search.is_empty() {
            pairs.push(("title".to_owned(), browse.search.clone()));
        }
        if !browse.genre.is_empty() {
            pairs.push(("genre".to_owned(), browse.genre.clone()));
        }
        let container = self
            .request(&format!("/library/sections/{section}/all"), &pairs)
            .await?;
        let total = container
            .total_size
            .unwrap_or(container.metadata.len() as i64);
        Ok(RemotePage {
            items: track_views(container.metadata.iter())?,
            total,
        })
    }
}

/// UI sort names to Plex `field:direction`.
fn plex_sort(sort_by: &str, descending: bool) -> String {
    let field = match sort_by {
        "name" | "" => "titleSort",
        "date_added" => "addedAt",
        "year" => "year",
        "play_count" => "viewCount",
        "rating" => "userRating",
        "last_played" => "lastViewedAt",
        other => other,
    };
    let direction = if descending { "desc" } else { "asc" };
    format!("{field}:{direction}")
}

/// Parse a `"2020s"` decade to its inclusive year range.
fn parse_decade(decade: &str) -> Option<(i64, i64)> {
    if decade.is_empty() {
        return None;
    }
    let start: i64 = decade.trim_end_matches('s').parse().ok()?;
    Some((start, start + 9))
}

/// `"2020s"` to `"2020,...,2029"`. Unparseable input disables the filter.
fn decade_years(decade: &str) -> Option<String> {
    let (start, end) = parse_decade(decade)?;
    Some(
        (start..=end)
            .map(|year| year.to_string())
            .collect::<Vec<_>>()
            .join(","),
    )
}

/// Client-side album sort for merged multi-section pages.
fn sort_albums(albums: &mut [Metadata], sort: &str) {
    let mut parts = sort.splitn(2, ':');
    let field = parts.next().unwrap_or("titleSort");
    let reverse = parts.next().unwrap_or("asc") == "desc";
    match field {
        "addedAt" => albums.sort_by_key(|album| album.added_at.unwrap_or(0)),
        "year" => albums.sort_by_key(|album| album.year.unwrap_or(0)),
        "viewCount" => albums.sort_by_key(|album| album.view_count.unwrap_or(0)),
        "lastViewedAt" => albums.sort_by_key(|album| album.last_viewed_at.unwrap_or(0)),
        "userRating" => albums.sort_by(|left, right| {
            left.user_rating
                .unwrap_or(0.0)
                .partial_cmp(&right.user_rating.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        _ => albums.sort_by_key(|album| album.title.clone().unwrap_or_default().to_lowercase()),
    }
    if reverse {
        albums.reverse();
    }
}

fn known_title(album: &Metadata) -> bool {
    album
        .title
        .as_deref()
        .is_some_and(|title| !title.is_empty() && title != "Unknown")
}

fn bucket_index(artists: Vec<ArtistView>) -> Vec<ArtistIndexEntry> {
    let mut sorted = artists;
    sorted.sort_by(|left, right| left.name.cmp(&right.name));
    let mut buckets: Vec<ArtistIndexEntry> = Vec::new();
    for artist in sorted {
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

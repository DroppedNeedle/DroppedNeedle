//! Home charts from ListenBrainz statistics.
//!
//! Chart range pages. Every row is marked when the
//! library holds it (best effort: a failed lookup leaves rows unmarked).
//! Every read goes through the listening data, so a chart shares its cache
//! with home and Discover: sitewide pages are kept twelve hours, a user's
//! own six.
//!
//! Trending artists and popular albums come from the ListenBrainz sitewide
//! stats, and "your top albums" from the user's own stats through their
//! linked ListenBrainz account, or, while their imported ListenBrainz
//! history is current, from their plays in the app when those name a few
//! albums. One row more than asked for tells whether another page follows,
//! and a page shows each release group once, with its higher count. Artists
//! without an MBID are dropped (they cannot link anywhere). A user without
//! ListenBrainz linked gets an empty "your top albums" page. Genre pages
//! are served by the genre pages in front of this source.

use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Db;

use super::engine::history;
use super::ownership::{owned_albums, owned_artists};
use crate::discover::listening::{
    ArtistRow, Ask, ListenSource, ListenedAlbum, ListeningData, StatsRange, one_per_group,
};
use crate::discover::{
    models::{AlbumRef, ArtistRef, ChartPage},
    ports::{BoxFuture, ProviderFailure},
};

/// The fewest albums played in the app over a range for "your top albums"
/// to be made from them.
const PLAYED_TOP_MIN: i64 = 3;

/// Live charts over the listening data and the catalog.
pub struct LiveCharts {
    listening: ListeningData,
    db: Db,
    clock: Arc<dyn Clock>,
}

impl LiveCharts {
    /// Charts over `listening`, marked against the catalog in `db`, at the
    /// time `clock` tells.
    pub fn new(listening: ListeningData, db: Db, clock: Arc<dyn Clock>) -> Self {
        Self {
            listening,
            db,
            clock,
        }
    }

    async fn artist_page(
        &self,
        range: StatsRange,
        limit: i64,
        offset: i64,
        mut artists: Vec<ArtistRef>,
    ) -> Result<ChartPage<ArtistRef>, ProviderFailure> {
        let mbids: Vec<&str> = artists
            .iter()
            .filter_map(|a| a.musicbrainz_id.as_deref())
            .collect();
        let owned = best_effort(owned_artists(&self.db, &mbids).await);
        for artist in &mut artists {
            if let Some(local) = artist
                .musicbrainz_id
                .as_deref()
                .and_then(|mbid| owned.get(&mbid.to_ascii_lowercase()))
            {
                artist.in_library = true;
                artist.local_id = Some(local.clone());
            }
        }
        let has_more = artists.len() as i64 > limit;
        artists.truncate(usize::try_from(limit).unwrap_or(0));
        Ok(ChartPage {
            range_key: range,
            label: range.label().to_owned(),
            items: artists,
            offset,
            limit,
            has_more,
        })
    }

    async fn album_page(
        &self,
        range: StatsRange,
        limit: i64,
        offset: i64,
        mut albums: Vec<AlbumRef>,
    ) -> Result<ChartPage<AlbumRef>, ProviderFailure> {
        let mbids: Vec<&str> = albums
            .iter()
            .filter_map(|a| a.musicbrainz_id.as_deref())
            .collect();
        let owned = best_effort(owned_albums(&self.db, &mbids).await);
        for album in &mut albums {
            if let Some(local) = album
                .musicbrainz_id
                .as_deref()
                .and_then(|mbid| owned.get(&mbid.to_ascii_lowercase()))
            {
                album.in_library = true;
                album.local_id = Some(local.clone());
            }
        }
        let has_more = albums.len() as i64 > limit;
        albums.truncate(usize::try_from(limit).unwrap_or(0));
        // After the page is cut, so a repeated group never ends the list.
        let albums = one_per_group(
            albums,
            |album| album.musicbrainz_id.as_deref(),
            |album| album.listen_count.unwrap_or(0),
        );
        Ok(ChartPage {
            range_key: range,
            label: range.label().to_owned(),
            items: albums,
            offset,
            limit,
            has_more,
        })
    }
}

fn listenbrainz_artists(rows: Vec<ArtistRow>) -> Vec<ArtistRef> {
    rows.into_iter()
        .filter_map(|row| {
            let mbid = row.mbid?;
            Some(ArtistRef {
                name: row.name,
                musicbrainz_id: Some(mbid),
                local_id: None,
                image_url: None,
                listen_count: row.listen_count,
                in_library: false,
            })
        })
        .collect()
}

fn listenbrainz_albums(rows: Vec<ListenedAlbum>) -> Vec<AlbumRef> {
    rows.into_iter()
        .map(|row| AlbumRef {
            title: row.title,
            musicbrainz_id: row.release_group_mbid,
            local_id: None,
            artist_name: Some(row.artist_name),
            artist_id: row.artist_mbid,
            cover_url: None,
            release_date: None,
            year: None,
            release_type: None,
            listen_count: Some(row.listen_count),
            in_library: false,
            requested: false,
        })
        .collect()
}

/// Ownership marks are a nicety: a failed lookup is logged and the page
/// renders unmarked.
fn best_effort(
    owned: Result<std::collections::HashMap<String, String>, ProviderFailure>,
) -> std::collections::HashMap<String, String> {
    owned.unwrap_or_else(|failure| {
        tracing::warn!(%failure, "chart ownership lookup failed; rows stay unmarked");
        std::collections::HashMap::new()
    })
}

/// One row past the page tells whether another page follows.
fn window(limit: i64, offset: i64) -> (u32, u32) {
    (
        u32::try_from(limit + 1).unwrap_or(u32::MAX),
        u32::try_from(offset).unwrap_or(0),
    )
}

impl LiveCharts {
    /// One trending-artists page for the user.
    pub fn trending_artists<'a>(
        &'a self,
        _user_id: &'a str,
        range: StatsRange,
        limit: i64,
        offset: i64,
        source: ListenSource,
    ) -> BoxFuture<'a, Result<ChartPage<ArtistRef>, ProviderFailure>> {
        Box::pin(async move {
            let ListenSource::Listenbrainz = source;
            let (count, skip) = window(limit, offset);
            let rows = self
                .listening
                .sitewide_artists(range, count, skip, &Ask::person())
                .await?;
            let artists = listenbrainz_artists(rows);
            self.artist_page(range, limit, offset, artists).await
        })
    }

    /// One popular-albums page.
    pub fn popular_albums<'a>(
        &'a self,
        _user_id: &'a str,
        range: StatsRange,
        limit: i64,
        offset: i64,
        source: ListenSource,
    ) -> BoxFuture<'a, Result<ChartPage<AlbumRef>, ProviderFailure>> {
        Box::pin(async move {
            let ListenSource::Listenbrainz = source;
            let (count, skip) = window(limit, offset);
            let albums = listenbrainz_albums(
                self.listening
                    .sitewide_albums(range, count, skip, &Ask::person())
                    .await?,
            );
            self.album_page(range, limit, offset, albums).await
        })
    }

    /// One your-top-albums page for the user.
    pub fn your_top_albums<'a>(
        &'a self,
        user_id: &'a str,
        range: StatsRange,
        limit: i64,
        offset: i64,
        source: ListenSource,
    ) -> BoxFuture<'a, Result<ChartPage<AlbumRef>, ProviderFailure>> {
        Box::pin(async move {
            let ListenSource::Listenbrainz = source;
            let ask = Ask::person();
            let policy = self.listening.policy(user_id).await;
            let albums = match &policy.user().listenbrainz {
                Some(listenbrainz) => {
                    let (count, skip) = window(limit, offset);
                    if let Some(played) = self.played_top(user_id, range, count, skip).await {
                        return self.album_page(range, limit, offset, played).await;
                    }
                    let rows = self
                        .listening
                        .user_albums(listenbrainz, range, count, skip, &ask)
                        .await?;
                    listenbrainz_albums(rows)
                }
                None => Vec::new(),
            };
            self.album_page(range, limit, offset, albums).await
        })
    }

    /// The user's most played albums in the app over `range`, `count` from
    /// `skip`, while their imported ListenBrainz history is current and
    /// they played at least [`PLAYED_TOP_MIN`] albums in it; `None` sends
    /// the page to ListenBrainz's statistics. Imported listens name no
    /// album, so only plays in the app count.
    async fn played_top(
        &self,
        user_id: &str,
        range: StatsRange,
        count: u32,
        skip: u32,
    ) -> Option<Vec<AlbumRef>> {
        let read = async {
            if !history::import_current(&self.db, user_id).await? {
                return Ok(None);
            }
            let since = history::range_start(range, self.clock.now_ms());
            let (rows, albums) = history::top_albums(&self.db, user_id, since, count, skip).await?;
            Ok::<_, droppedneedle_kernel::db::DbError>(
                (albums >= PLAYED_TOP_MIN).then(|| listenbrainz_albums(rows)),
            )
        };
        read.await.unwrap_or_else(|error| {
            tracing::warn!(%error, "plays in the app unreadable; asking listenbrainz");
            None
        })
    }
}

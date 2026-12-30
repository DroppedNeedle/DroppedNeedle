//! Indexed player favorite queries over `catalog_user_favorites`.
//!
//! Used by Jellyfin's `IsFavorite=true` browse routes so combined filters
//! (`ParentId`, `ArtistIds`, `AlbumArtistIds`, `ContributingArtistIds`,
//! `SearchTerm`, `IsPlayed`, `SortBy`, `SortOrder`, `StartIndex`, `Limit`)
//! execute in SQL against the user's favorited items instead of loading all
//! favorites into memory.

pub(crate) mod sql;

use std::collections::HashMap;

use droppedneedle_kernel::db::fold_text;
use rusqlite::types::Value;

use self::sql::{FavAlbumOrder, FavArtistOrder, FavArtistScope, FavTrackOrder};
use super::player::{
    AlbumOrder, AlbumQuery, OrderKey, PlayedFilter, PlayerAlbum, PlayerTrack, TrackOrder,
    TrackQuery,
};
use super::sql::track_shuffle_values;
use super::sqlite::like_pattern;
use super::store::{LocalCatalog, count};
use super::stores::{ArtistRecord, ArtistScope, StoreError};
use super::view::LibraryView;

/// Filter and sort options for [`LocalCatalog::favorite_player_artists`].
#[derive(Debug, Clone, Copy)]
pub struct FavoriteArtistQuery<'a> {
    /// Artist scope (album artists or all artists with music).
    pub scope: ArtistScope,
    /// Optional whitespace-separated search terms.
    pub search: Option<&'a str>,
    /// Page ordering.
    pub order: FavoriteArtistOrder,
}

/// Sort order for favorite artist pages (carries the shuffle seed when random).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FavoriteArtistOrder {
    /// Most recently favorited first.
    FavoritedDesc,
    /// Name ascending.
    NameAsc,
    /// Name descending.
    NameDesc,
    /// Date added ascending.
    AddedAsc,
    /// Date added descending.
    AddedDesc,
    /// Deterministic seeded shuffle.
    Shuffle(u32),
}

fn search_words_json(query: Option<&str>) -> Result<Value, StoreError> {
    let Some(raw) = query else {
        return Ok(Value::Null);
    };
    let patterns: Vec<String> = raw
        .split_whitespace()
        .map(fold_text)
        .filter(|word| !word.is_empty())
        .map(|word| like_pattern(&word))
        .collect();
    if patterns.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::to_string(&patterns)
        .map(Value::Text)
        .map_err(|error| StoreError::Internal(format!("favorite search words: {error}")))
}

fn id_list_json(ids: &[String]) -> Result<Value, StoreError> {
    if ids.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::to_string(ids)
        .map(Value::Text)
        .map_err(|error| StoreError::Internal(format!("favorite id list: {error}")))
}

fn played_choice(played: Option<bool>) -> PlayedFilter {
    match played {
        None => PlayedFilter::Any,
        Some(true) => PlayedFilter::Played,
        Some(false) => PlayedFilter::Unplayed,
    }
}

fn fav_track_order(order: TrackOrder) -> (FavTrackOrder, Option<u32>) {
    match order {
        TrackOrder::Favorited => (FavTrackOrder::FavoritedDesc, None),
        TrackOrder::Disc => (FavTrackOrder::Disc, None),
        TrackOrder::Title | TrackOrder::By(OrderKey::Title, false) => {
            (FavTrackOrder::TitleAsc, None)
        }
        TrackOrder::By(OrderKey::Title, true) => (FavTrackOrder::TitleDesc, None),
        TrackOrder::By(OrderKey::Added, false) => (FavTrackOrder::AddedAsc, None),
        TrackOrder::Newest | TrackOrder::By(OrderKey::Added, true) => {
            (FavTrackOrder::AddedDesc, None)
        }
        TrackOrder::By(OrderKey::Year, false) => (FavTrackOrder::YearAsc, None),
        TrackOrder::By(OrderKey::Year, true) => (FavTrackOrder::YearDesc, None),
        TrackOrder::By(OrderKey::LastPlayed, false) => (FavTrackOrder::LastPlayedAsc, None),
        TrackOrder::By(OrderKey::LastPlayed, true) => (FavTrackOrder::LastPlayedDesc, None),
        TrackOrder::By(OrderKey::PlayCount, false) => (FavTrackOrder::PlayCountAsc, None),
        TrackOrder::By(OrderKey::PlayCount, true) => (FavTrackOrder::PlayCountDesc, None),
        TrackOrder::Shuffle(seed) => (FavTrackOrder::Shuffle, Some(seed)),
        TrackOrder::Album | TrackOrder::Natural | TrackOrder::Random => {
            (FavTrackOrder::TitleAsc, None)
        }
    }
}

fn fav_album_order(order: AlbumOrder) -> (FavAlbumOrder, Option<u32>) {
    match order {
        AlbumOrder::Favorited => (FavAlbumOrder::FavoritedDesc, None),
        AlbumOrder::Title | AlbumOrder::By(OrderKey::Title, false) => {
            (FavAlbumOrder::TitleAsc, None)
        }
        AlbumOrder::By(OrderKey::Title, true) => (FavAlbumOrder::TitleDesc, None),
        AlbumOrder::By(OrderKey::Added, false) => (FavAlbumOrder::AddedAsc, None),
        AlbumOrder::Newest | AlbumOrder::By(OrderKey::Added, true) => {
            (FavAlbumOrder::AddedDesc, None)
        }
        AlbumOrder::YearAsc | AlbumOrder::By(OrderKey::Year, false) => {
            (FavAlbumOrder::YearAsc, None)
        }
        AlbumOrder::YearDesc | AlbumOrder::By(OrderKey::Year, true) => {
            (FavAlbumOrder::YearDesc, None)
        }
        AlbumOrder::By(OrderKey::LastPlayed, false) => (FavAlbumOrder::LastPlayedAsc, None),
        AlbumOrder::By(OrderKey::LastPlayed, true) => (FavAlbumOrder::LastPlayedDesc, None),
        AlbumOrder::By(OrderKey::PlayCount, false) => (FavAlbumOrder::PlayCountAsc, None),
        AlbumOrder::By(OrderKey::PlayCount, true) => (FavAlbumOrder::PlayCountDesc, None),
        AlbumOrder::Shuffle(seed) => (FavAlbumOrder::Shuffle, Some(seed)),
        AlbumOrder::Artist | AlbumOrder::Natural => (FavAlbumOrder::TitleAsc, None),
    }
}

impl LocalCatalog {
    /// One page of a user's favorited tracks filtered, sorted, and paginated in SQL.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn favorite_player_tracks(
        &self,
        view: &LibraryView,
        user_id: &str,
        query: &TrackQuery,
        order: TrackOrder,
        limit: u64,
        offset: u64,
        counted: bool,
    ) -> Result<(Vec<PlayerTrack>, Option<u64>), StoreError> {
        let played = played_choice(query.played);
        let (fav_order, seed) = fav_track_order(order);
        let album_id = query
            .album_id
            .as_deref()
            .map_or(Value::Null, |id| Value::Text(id.to_owned()));
        let album_artists = id_list_json(&query.album_artist_ids)?;
        let artists = id_list_json(&query.artist_ids)?;
        let words = search_words_json(query.q.as_deref())?;

        let filter_binds = vec![
            album_id.clone(),
            album_id,
            album_artists.clone(),
            album_artists.clone(),
            album_artists,
            artists.clone(),
            artists,
            words.clone(),
            words,
        ];

        let mut page_binds = Vec::with_capacity(filter_binds.len() + 6);
        page_binds.push(Value::Text(user_id.to_owned()));
        if let Some(seed) = seed {
            page_binds.extend(track_shuffle_values(seed));
        }
        page_binds.extend(filter_binds.iter().cloned());
        page_binds.push(count(limit));
        page_binds.push(count(offset));

        // Matches non-favorite track browsing: opening one album by id shows its tracks directly.
        let everything = LibraryView::everything();
        let active_view = if query.album_id.is_some() {
            &everything
        } else {
            view
        };

        let (ids, seen) = self
            .kept_ids(
                "player.favorites.tracks",
                active_view,
                move |seen| sql::player_favorite_track_page(fav_order, played, seen.keep()),
                page_binds,
            )
            .await?;
        let tracks = self.hydrate_tracks(&ids).await?;
        let total = if counted {
            let mut count_binds = Vec::with_capacity(filter_binds.len() + 1);
            count_binds.push(Value::Text(user_id.to_owned()));
            count_binds.extend(filter_binds);
            Some(
                self.seen_count(
                    "player.favorites.tracks.count",
                    &seen,
                    sql::player_favorite_track_count(played, seen.keep()),
                    count_binds,
                )
                .await?,
            )
        } else {
            None
        };
        Ok((tracks, total))
    }

    /// One page of a user's favorited albums filtered, sorted, and paginated in SQL.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn favorite_player_albums(
        &self,
        view: &LibraryView,
        user_id: &str,
        query: &AlbumQuery,
        order: AlbumOrder,
        limit: u64,
        offset: u64,
        counted: bool,
    ) -> Result<(Vec<PlayerAlbum>, Option<u64>), StoreError> {
        let played = played_choice(query.played);
        let (fav_order, seed) = fav_album_order(order);
        let mut combined_artists = query.album_artist_ids.clone();
        if let Some(artist) = &query.artist_id
            && !combined_artists.contains(artist)
        {
            combined_artists.push(artist.clone());
        }
        let album_artists = id_list_json(&combined_artists)?;
        let appears = id_list_json(&query.appears_on)?;
        let words = search_words_json(query.q.as_deref())?;

        let filter_binds = vec![
            album_artists.clone(),
            album_artists.clone(),
            album_artists,
            appears.clone(),
            appears.clone(),
            appears.clone(),
            appears,
            words.clone(),
            words,
        ];

        let mut page_binds = Vec::with_capacity(filter_binds.len() + 6);
        page_binds.push(Value::Text(user_id.to_owned()));
        if let Some(seed) = seed {
            page_binds.extend(track_shuffle_values(seed));
        }
        page_binds.extend(filter_binds.iter().cloned());
        page_binds.push(count(limit));
        page_binds.push(count(offset));

        let (ids, seen) = self
            .kept_ids(
                "player.favorites.albums",
                view,
                move |seen| sql::player_favorite_album_page(fav_order, played, seen.keep()),
                page_binds,
            )
            .await?;
        let mut by_id = self
            .albums_in(&LibraryView::everything(), view, &ids)
            .await?;
        let albums = ids.iter().filter_map(|id| by_id.remove(id)).collect();
        let total = if counted {
            let mut count_binds = Vec::with_capacity(filter_binds.len() + 1);
            count_binds.push(Value::Text(user_id.to_owned()));
            count_binds.extend(filter_binds);
            Some(
                self.seen_count(
                    "player.favorites.albums.count",
                    &seen,
                    sql::player_favorite_album_count(played, seen.keep()),
                    count_binds,
                )
                .await?,
            )
        } else {
            None
        };
        Ok((albums, total))
    }

    /// One page of a user's favorited artists in `query.scope`, filtered and sorted in SQL.
    pub async fn favorite_player_artists(
        &self,
        view: &LibraryView,
        query: FavoriteArtistQuery<'_>,
        limit: u64,
        offset: u64,
        counted: bool,
    ) -> Result<(Vec<ArtistRecord>, Option<u64>), StoreError> {
        let user_id = view.user_id();
        let fav_scope = match query.scope {
            ArtistScope::AlbumArtists => FavArtistScope::Album,
            _ => FavArtistScope::All,
        };
        let (fav_order, seed) = match query.order {
            FavoriteArtistOrder::FavoritedDesc => (FavArtistOrder::FavoritedDesc, None),
            FavoriteArtistOrder::NameAsc => (FavArtistOrder::NameAsc, None),
            FavoriteArtistOrder::NameDesc => (FavArtistOrder::NameDesc, None),
            FavoriteArtistOrder::AddedAsc => (FavArtistOrder::AddedAsc, None),
            FavoriteArtistOrder::AddedDesc => (FavArtistOrder::AddedDesc, None),
            FavoriteArtistOrder::Shuffle(seed) => (FavArtistOrder::Shuffle, Some(seed)),
        };
        let words = search_words_json(query.search)?;
        let filter_binds = vec![words.clone(), words];

        let mut page_binds = Vec::with_capacity(filter_binds.len() + 6);
        page_binds.push(Value::Text(user_id.to_owned()));
        if let Some(seed) = seed {
            page_binds.extend(track_shuffle_values(seed));
        }
        page_binds.extend(filter_binds.iter().cloned());
        page_binds.push(count(limit));
        page_binds.push(count(offset));

        let (ids, seen) = self
            .kept_ids(
                "player.favorites.artists",
                view,
                move |seen| {
                    sql::player_favorite_artist_page(fav_scope, fav_order, seen.mine_rule())
                },
                page_binds,
            )
            .await?;
        let found = self
            .artists_by_ids(&LibraryView::everything(), &ids)
            .await?;
        let mut by_id: HashMap<String, ArtistRecord> = found
            .into_iter()
            .map(|artist| (artist.id.clone(), artist))
            .collect();
        let artists = ids.iter().filter_map(|id| by_id.remove(id)).collect();
        let total = if counted {
            let mut count_binds = Vec::with_capacity(filter_binds.len() + 1);
            count_binds.push(Value::Text(user_id.to_owned()));
            count_binds.extend(filter_binds);
            Some(
                self.seen_count(
                    "player.favorites.artists.count",
                    &seen,
                    sql::player_favorite_artist_count(fav_scope, seen.mine_rule()),
                    count_binds,
                )
                .await?,
            )
        } else {
            None
        };
        Ok((artists, total))
    }
}

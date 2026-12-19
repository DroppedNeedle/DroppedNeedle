//! Pure shaping for the home page: rows into shelves, and the
//! connect-a-service cards.

use super::super::listening::LovedTrack;
use super::library::{HomeAlbum, HomeArtist, Play, PlayedAlbum};
use crate::artwork::covers::preferred_album_cover_url;
use crate::discover::listening::{ArtistRow, ListenSource, RankedAlbum};
use crate::discover::models::{
    AlbumRef, ArtistRef, ChartSection, PromptService, SectionItem, SectionKind, ServicePrompt,
    ShelfSource, TrackRef,
};
use crate::discover::page::shelves::{album, shelf};
use crate::local::models::LibraryPlace;

/// Maximum items per Home shelf so a 3-row wide shelf (up to 21 covers at
/// 1440px) has headroom without starving.
pub(super) const HOME_SHELF_SIZE: usize = 24;

/// A library album row and its preferred cover.
pub fn library_album(row: &HomeAlbum) -> AlbumRef {
    let mut item = album(
        row.release_group_mbid.as_deref(),
        &row.title,
        row.artist_name.as_deref(),
        row.artist_mbid.as_deref(),
        None,
    );
    let has_cover = row.art_version.is_some()
        || row
            .release_group_mbid
            .as_deref()
            .is_some_and(|group| !group.trim().is_empty());
    item.cover_url =
        has_cover.then(|| preferred_album_cover_url(&row.local_id, 500, row.art_version));
    item.local_id = Some(row.local_id.clone());
    item.release_date = row.year.map(|year| year.to_string());
    item.in_library = true;
    item.place = LibraryPlace::Yours;
    item
}

/// A library artist row; the count is the artist's albums.
pub fn library_artist(row: &HomeArtist) -> ArtistRef {
    ArtistRef {
        name: row.name.clone(),
        musicbrainz_id: row.mbid.clone(),
        local_id: Some(row.local_id.clone()),
        image_url: None,
        listen_count: Some(row.album_count),
        in_library: true,
        place: LibraryPlace::Yours,
    }
}

/// Recently Added: the newest library albums.
pub fn recently_added(albums: &[HomeAlbum]) -> Option<ChartSection> {
    shelf(
        "Recently Added",
        SectionKind::Albums,
        albums
            .iter()
            .take(HOME_SHELF_SIZE)
            .map(|row| SectionItem::Album(library_album(row)))
            .collect(),
        Some(ShelfSource::Library),
    )
}

/// Your Albums: the same newest albums, newest release first.
pub fn your_albums(albums: &[HomeAlbum]) -> Option<ChartSection> {
    let mut sorted: Vec<&HomeAlbum> = albums.iter().collect();
    sorted.sort_by(|a, b| (b.year.unwrap_or(0), &b.title).cmp(&(a.year.unwrap_or(0), &a.title)));
    shelf(
        "Your Albums",
        SectionKind::Albums,
        sorted
            .into_iter()
            .take(HOME_SHELF_SIZE)
            .map(|row| SectionItem::Album(library_album(row)))
            .collect(),
        Some(ShelfSource::Library),
    )
}

/// Latest Releases: library albums ordered by release year, newest first.
pub fn latest_releases(albums: &[HomeAlbum]) -> Option<ChartSection> {
    shelf(
        "Latest Releases",
        SectionKind::Albums,
        albums
            .iter()
            .take(HOME_SHELF_SIZE)
            .map(|row| SectionItem::Album(library_album(row)))
            .collect(),
        Some(ShelfSource::Library),
    )
}

/// Milestone Anniversaries: library albums turning 10, 20, 25, ... years
/// old in `this_year`, oldest first.
pub fn anniversaries(albums: &[HomeAlbum], this_year: i64) -> Option<ChartSection> {
    let mut sorted: Vec<&HomeAlbum> = albums.iter().collect();
    let age = |row: &HomeAlbum| this_year - row.year.unwrap_or(this_year);
    sorted.sort_by(|a, b| age(b).cmp(&age(a)).then(b.year.cmp(&a.year)));
    shelf(
        "Milestone Anniversaries",
        SectionKind::Albums,
        sorted
            .into_iter()
            .take(ANNIVERSARY_ROWS)
            .map(|row| SectionItem::Album(library_album(row)))
            .collect(),
        Some(ShelfSource::Library),
    )
}

/// Albums Milestone Anniversaries shows.
pub const ANNIVERSARY_ROWS: usize = 12;

/// Your Artists: the library artists with the most albums.
pub fn your_artists(artists: &[HomeArtist]) -> Option<ChartSection> {
    shelf(
        "Your Artists",
        SectionKind::Artists,
        artists
            .iter()
            .take(HOME_SHELF_SIZE)
            .map(|row| SectionItem::Artist(library_artist(row)))
            .collect(),
        Some(ShelfSource::Library),
    )
}

/// Trending Artists from one chart. Rows need an artist id to link to.
pub fn trending_artists(rows: &[ArtistRow], source: ListenSource) -> Option<ChartSection> {
    let items = rows
        .iter()
        .filter(|row| row.mbid.is_some())
        .take(HOME_SHELF_SIZE)
        .map(|row| {
            SectionItem::Artist(ArtistRef {
                musicbrainz_id: row.mbid.clone(),
                listen_count: row.listen_count,
                ..ArtistRef::named(row.name.clone())
            })
        })
        .collect();
    shelf(
        "Trending Artists",
        SectionKind::Artists,
        items,
        Some(source.into()),
    )
}

fn ranked_albums(title: &str, rows: &[RankedAlbum]) -> Option<ChartSection> {
    shelf(
        title,
        SectionKind::Albums,
        rows.iter()
            .take(HOME_SHELF_SIZE)
            .map(|row| {
                SectionItem::Album(album(
                    Some(&row.album.release_group_mbid),
                    &row.album.title,
                    Some(&row.album.artist_name),
                    row.album.artist_mbid.as_deref(),
                    Some(row.listen_count),
                ))
            })
            .collect(),
        Some(ShelfSource::Listenbrainz),
    )
}

/// Popular Right Now: this week's most played albums on ListenBrainz.
pub fn popular_albums(rows: &[RankedAlbum]) -> Option<ChartSection> {
    ranked_albums("Popular Right Now", rows)
}

/// Your Top Albums from ListenBrainz (this month).
pub fn your_top_albums(rows: &[RankedAlbum]) -> Option<ChartSection> {
    ranked_albums("Your Top Albums", rows)
}

/// Your Top Albums from the user's own plays in DroppedNeedle, each with
/// their plays.
pub fn your_top_albums_local(rows: &[PlayedAlbum]) -> Option<ChartSection> {
    shelf(
        "Your Top Albums",
        SectionKind::Albums,
        rows.iter()
            .take(HOME_SHELF_SIZE)
            .map(|row| {
                let mut item = library_album(&row.album);
                item.listen_count = Some(row.plays);
                item.place = row.place;
                SectionItem::Album(item)
            })
            .collect(),
        Some(ShelfSource::Local),
    )
}

/// Your Favorites: the user's loved tracks.
pub fn favorites(rows: &[LovedTrack], source: ListenSource) -> Option<ChartSection> {
    shelf(
        "Your Favorites",
        SectionKind::Tracks,
        rows.iter()
            .take(HOME_SHELF_SIZE)
            .map(|row| {
                SectionItem::Track(TrackRef {
                    title: row.name.clone(),
                    musicbrainz_id: row.recording_mbid.clone(),
                    artist_name: Some(row.artist_name.clone()),
                    artist_id: row.artist_mbid.clone(),
                    album_name: row.album_name.clone(),
                    listen_count: None,
                    listened_at: None,
                    cover_url: row.image_url.clone(),
                    local_album_id: None,
                    local_artist_id: None,
                })
            })
            .collect(),
        Some(source.into()),
    )
}

/// Recently Played: the user's own plays in DroppedNeedle. Release-group
/// fallback cover URLs are omitted for any lowercased group in `missing_covers`.
pub fn recently_played(
    plays: &[Play],
    missing_covers: &std::collections::HashSet<String>,
) -> Option<ChartSection> {
    shelf(
        "Recently Played",
        SectionKind::Tracks,
        plays
            .iter()
            .take(HOME_SHELF_SIZE)
            .map(|play| {
                let cover_url = match play.local_album_id.as_deref() {
                    Some(album_id) => {
                        if play.art_version.is_some() {
                            Some(preferred_album_cover_url(album_id, 250, play.art_version))
                        } else {
                            play.release_group_mbid
                                .as_deref()
                                .map(str::trim)
                                .filter(|group| !group.is_empty())
                                .and_then(|group| {
                                    let lower = group.to_ascii_lowercase();
                                    (!missing_covers.contains(&lower))
                                        .then(|| preferred_album_cover_url(album_id, 250, None))
                                })
                        }
                    }
                    None => play
                        .release_group_mbid
                        .as_deref()
                        .map(str::trim)
                        .filter(|group| !group.is_empty())
                        .and_then(|group| {
                            let lower = group.to_ascii_lowercase();
                            (!missing_covers.contains(&lower))
                                .then(|| format!("/api/v3/covers/release-group/{lower}?size=250"))
                        }),
                };
                SectionItem::Track(TrackRef {
                    title: play.track_name.clone(),
                    musicbrainz_id: play.recording_mbid.clone(),
                    artist_name: Some(play.artist_name.clone()),
                    artist_id: play.artist_mbid.clone(),
                    album_name: play.album_name.clone(),
                    listen_count: None,
                    listened_at: Some(play.played_at.clone()),
                    cover_url,
                    local_album_id: play.local_album_id.clone(),
                    local_artist_id: play.local_artist_id.clone(),
                })
            })
            .collect(),
        Some(ShelfSource::Local),
    )
}

fn prompt(
    service: PromptService,
    title: &str,
    description: &str,
    icon: &str,
    color: &str,
    features: [&str; 4],
) -> ServicePrompt {
    ServicePrompt {
        service,
        title: title.to_owned(),
        description: description.to_owned(),
        icon: icon.to_owned(),
        color: color.to_owned(),
        features: features.iter().map(|text| (*text).to_owned()).collect(),
    }
}

/// The connect-a-service cards home shows: a download client when none is
/// set up, and ListenBrainz while it is not linked and its reads are on
/// (`listenbrainz_on`).
pub fn service_prompts(
    listenbrainz: bool,
    listenbrainz_on: bool,
    download_client: bool,
) -> Vec<ServicePrompt> {
    let mut prompts = Vec::new();
    if !download_client {
        prompts.push(prompt(
            PromptService::DownloadClient,
            "Connect a download client",
            "DroppedNeedle needs a download source (slskd for Soulseek, or SABnzbd with an indexer for Usenet) to fetch the albums and tracks you request. Add one in Settings to start downloading into your library.",
            "DL",
            "accent",
            [
                "Automatic downloads",
                "Direct-to-library imports",
                "Queue management",
                "Quality upgrades",
            ],
        ));
    }
    if !listenbrainz && listenbrainz_on {
        prompts.push(prompt(
            PromptService::Listenbrainz,
            "Connect ListenBrainz",
            "Shows each artist's popular albums and songs, and recommends music from what you play.",
            "LB",
            "primary",
            [
                "Popular albums and songs",
                "Personalized recommendations",
                "New release alerts",
                "Top genres",
            ],
        ));
    }
    prompts
}

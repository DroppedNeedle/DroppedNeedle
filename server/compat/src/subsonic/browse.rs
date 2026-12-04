//! Browse handlers: ping through search.

use std::collections::BTreeMap;

use super::error::{NOT_FOUND, SubsonicError};
use super::ids::{IdKind, cover_id, decode, decode_expect, encode};
use super::library::current_id;
use super::models::{
    SArtistID3, SArtistsID3, SChild, SDirectory, SIndex, SIndexID3, SIndexes, SLicense,
    SMusicFolder, SOpenSubsonicExtension, SSearchResult, Wrap,
};
use super::records::AlbumSort;
use super::{Ctx, Outcome};

/// Articles stripped for A-Z bucketing.
pub const IGNORED_ARTICLES: &str = "The El La Los Las Le Les";

/// Album-list types.
pub const ALBUMLIST_TYPES: &[&str] = &[
    "newest",
    "alphabeticalByName",
    "alphabeticalByArtist",
    "random",
    "recent",
    "frequent",
    "starred",
    "byYear",
    "byGenre",
    "highest",
];

/// Bucket letter for an artist name: strip one leading article, take
/// the first char uppercased, non-alpha (or empty) -> `#`.
pub fn index_letter(name: &str) -> char {
    let trimmed = name.trim();
    let lower = trimmed.to_lowercase();
    let mut rest = trimmed;
    for article in IGNORED_ARTICLES.split(' ') {
        let prefix = format!("{article} ", article = article.to_lowercase());
        if lower.starts_with(&prefix) {
            rest = trimmed[prefix.len()..].trim();
            break;
        }
    }
    match rest.chars().next() {
        Some(ch) if ch.is_alphabetic() => ch.to_uppercase().next().unwrap_or('#'),
        _ => '#',
    }
}

/// Only folder 1 exists; any other musicFolderId is 70. Repeated-same
/// ids are accepted (Navidrome 0.62.0 probe behavior).
pub fn validate_music_folder(
    params: &super::params::SubsonicParameters,
) -> Result<(), SubsonicError> {
    for folder_id in params.strings("musicFolderId")? {
        if folder_id != "1" {
            return Err(SubsonicError::new(NOT_FOUND, "Music folder not found"));
        }
    }
    Ok(())
}

/// Missing/empty query means match-all. Quirk: Arpeggi's "all songs" view and
/// Symfonium's full-library sync send the literal `""` (verified in the
/// sentriz/gonic#229 request logs), so surrounding quotes strip before the empty check
/// (Symfonium #129).
pub fn normalize_search_query(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let query = raw.trim().trim_matches(['"', '\'']).trim();
    // DSub-style clients send `*` (or `term*`) for "everything" or a prefix;
    // matching is substring anyway, so the star adds nothing.
    let query = query.trim_end_matches('*').trim();
    (!query.is_empty()).then(|| query.to_owned())
}

/// Auth probe: bare ok.
pub async fn ping(_ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    Ok(Outcome::ok())
}

/// Static license.
pub async fn license(_ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    Outcome::keyed("license", SLicense { valid: true })
}

/// Advertised OpenSubsonic extensions (songLyrics 1 and 2, the rest v1).
/// Public (no auth).
/// The set is owned by `compat::shared::extensions`: every served
/// extension.
pub async fn extensions(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let sonic = ctx.store.sound().serves().await;
    Outcome::keyed(
        "openSubsonicExtensions",
        crate::shared::extensions::advertised(sonic)
            .iter()
            .map(|ext| SOpenSubsonicExtension {
                name: ext.name.to_string(),
                versions: ext
                    .versions
                    .iter()
                    .map(|version| i64::from(*version))
                    .collect(),
            })
            .collect::<Vec<_>>(),
    )
}

/// Single music folder (id 1, named for the server).
pub async fn music_folders(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let folder = SMusicFolder {
        id: 1,
        name: ctx.settings.server_name.clone(),
    };
    Outcome::keyed("musicFolders", Wrap("musicFolder", vec![folder]))
}

/// ID3 artists in A-Z buckets.
pub async fn artists(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    validate_music_folder(&ctx.params)?;
    let changed_at = ctx
        .store
        .get_library_changed_at()
        .await
        .map_err(Ctx::store_err)?;
    let artists = ctx
        .store
        .get_artists(100_000, 0, None)
        .await
        .map_err(Ctx::store_err)?;
    let mut buckets: BTreeMap<char, Vec<SArtistID3>> = BTreeMap::new();
    for artist in &artists {
        buckets
            .entry(index_letter(&artist.name))
            .or_default()
            .push(ctx.artist_id3(artist));
    }
    let index = buckets
        .into_iter()
        .map(|(name, artist)| SIndexID3 {
            name: name.to_string(),
            artist,
        })
        .collect();
    Outcome::keyed(
        "artists",
        SArtistsID3 {
            lastModified: changed_at,
            ignoredArticles: IGNORED_ARTICLES.to_owned(),
            index,
        },
    )
}

/// File-structure artist indexes, with freshness short-circuit.
pub async fn indexes(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    validate_music_folder(&ctx.params)?;
    let changed_at = ctx
        .store
        .get_library_changed_at()
        .await
        .map_err(Ctx::store_err)?;
    let since = ctx.pint("ifModifiedSince", None, Some(0), None)?;
    // Only an echo of lastModified means unchanged: an app that sends its
    // own clock time gets the full index, however its clock is set.
    if since == Some(changed_at) {
        return Outcome::keyed(
            "indexes",
            SIndexes {
                lastModified: changed_at,
                ignoredArticles: IGNORED_ARTICLES.to_owned(),
                index: vec![],
            },
        );
    }
    let artists = ctx
        .store
        .get_artists(100_000, 0, None)
        .await
        .map_err(Ctx::store_err)?;
    let mut buckets: BTreeMap<char, Vec<super::models::SArtist>> = BTreeMap::new();
    for artist in &artists {
        buckets
            .entry(index_letter(&artist.name))
            .or_default()
            .push(ctx.artist_file(artist));
    }
    let index = buckets
        .into_iter()
        .map(|(name, artist)| SIndex {
            name: name.to_string(),
            artist,
        })
        .collect();
    Outcome::keyed(
        "indexes",
        SIndexes {
            lastModified: changed_at,
            ignoredArticles: IGNORED_ARTICLES.to_owned(),
            index,
        },
    )
}

/// Artist detail (embeds albums).
pub async fn artist(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let mbid = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Artist)?;
    let mbid = current_id(ctx, IdKind::Artist, mbid).await?;
    let (artist, albums) = ctx
        .store
        .get_artist_with_albums(&mbid)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Artist not found"))?;
    let mut rendered = ctx.artist_id3(&artist);
    rendered.album = Some(albums.iter().map(super::views::to_album_id3).collect());
    Outcome::keyed("artist", rendered)
}

/// Album detail (embeds songs).
pub async fn album(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let rg = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Album)?;
    let rg = current_id(ctx, IdKind::Album, rg).await?;
    let album = ctx
        .store
        .get_album(&rg)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Album not found"))?;
    let tracks = ctx
        .store
        .get_album_tracks(&rg)
        .await
        .map_err(Ctx::store_err)?;
    let mut rendered = super::views::to_album_id3(&album);
    rendered.song = Some(tracks.iter().map(|track| ctx.child(track)).collect());
    Outcome::keyed("album", rendered)
}

/// Song detail.
pub async fn song(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let fid = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Track)?;
    let fid = current_id(ctx, IdKind::Track, fid).await?;
    let track = ctx
        .store
        .get_track(&fid)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Song not found"))?;
    Outcome::keyed("song", ctx.child(&track))
}

/// Shared album-list query.
pub async fn album_list_query(
    ctx: &Ctx<'_>,
) -> Result<Vec<super::views::ViewAlbum>, SubsonicError> {
    validate_music_folder(&ctx.params)?;
    let list_type = ctx.params.one_of("type", ALBUMLIST_TYPES, None)?;
    let list_type = list_type.ok_or_else(|| SubsonicError::missing("type"))?;
    let size = ctx
        .pint("size", Some(10), Some(1), Some(500))?
        .unwrap_or(10)
        .max(1) as usize;
    let offset = ctx
        .pint("offset", Some(0), Some(0), Some(2_147_483_647))?
        .unwrap_or(0)
        .max(0) as usize;
    let user_id = ctx.user()?.user_id().to_owned();
    if list_type == "recent" || list_type == "frequent" {
        return ctx
            .store
            .get_history_albums(&user_id, list_type == "frequent", size, offset)
            .await
            .map_err(Ctx::store_err);
    }
    if list_type == "starred" {
        return ctx
            .store
            .get_starred_albums(&user_id, size, offset)
            .await
            .map_err(Ctx::store_err);
    }
    // The albums the caller rated, as Navidrome 0.62.0 lists them
    // (recorded `getAlbumList2.highest`): an unrated album is left out.
    if list_type == "highest" {
        return ctx
            .store
            .get_highest_albums(&user_id, size, offset)
            .await
            .map_err(Ctx::store_err);
    }
    let mut sort = match list_type.as_str() {
        "newest" => AlbumSort::Recent,
        "alphabeticalByName" => AlbumSort::Title,
        "alphabeticalByArtist" => AlbumSort::Artist,
        "random" => AlbumSort::Random,
        _ => AlbumSort::Recent,
    };
    let (mut from_year, mut to_year) = (None, None);
    let mut genre: Option<String> = None;
    if list_type == "byYear" {
        // Clients use year 0 as an unbounded endpoint; param ORDER sets
        // the direction.
        let first = ctx.pint("fromYear", None, Some(0), Some(9999))?;
        let last = ctx.pint("toYear", None, Some(0), Some(9999))?;
        match (first, last) {
            (Some(first), Some(last)) => {
                sort = if first <= last {
                    AlbumSort::YearAsc
                } else {
                    AlbumSort::YearDesc
                };
                let bounds: Vec<i64> = [first, last]
                    .into_iter()
                    .filter(|year| *year != 0)
                    .collect();
                if bounds.len() == 2 {
                    from_year = Some(bounds[0].min(bounds[1]));
                    to_year = Some(bounds[0].max(bounds[1]));
                } else if bounds.len() == 1 {
                    to_year = Some(bounds[0]);
                }
            }
            _ => {
                return Err(SubsonicError::new(
                    10,
                    "fromYear and toYear are required for byYear",
                ));
            }
        }
    } else if ctx.p("fromYear")?.is_some() || ctx.p("toYear")?.is_some() {
        return Err(SubsonicError::new(
            10,
            "fromYear and toYear require type=byYear",
        ));
    }
    if list_type == "byGenre" {
        let value = ctx.p("genre")?.unwrap_or_default();
        if value.trim().is_empty() {
            return Err(SubsonicError::new(10, "genre is required for byGenre"));
        }
        genre = Some(value);
    } else if ctx.p("genre")?.is_some() {
        return Err(SubsonicError::new(10, "genre requires type=byGenre"));
    }
    let albums = ctx
        .store
        .get_albums_offset(
            size,
            offset,
            sort,
            from_year,
            to_year,
            genre.as_deref(),
            None,
        )
        .await
        .map_err(Ctx::store_err)?;
    Ok(albums)
}

/// ID3 album list.
pub async fn album_list2(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let albums = album_list_query(ctx).await?;
    Outcome::keyed(
        "albumList2",
        Wrap(
            "album",
            albums
                .iter()
                .map(super::views::to_album_id3)
                .collect::<Vec<_>>(),
        ),
    )
}

/// File-structure album list.
pub async fn album_list(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let albums = album_list_query(ctx).await?;
    Outcome::keyed(
        "albumList",
        Wrap(
            "album",
            albums
                .iter()
                .map(super::views::to_album_child)
                .collect::<Vec<_>>(),
        ),
    )
}

/// Random songs with filters.
pub async fn random_songs(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    validate_music_folder(&ctx.params)?;
    let size = ctx
        .pint("size", Some(10), Some(1), Some(500))?
        .unwrap_or(10)
        .max(1) as usize;
    let tracks = ctx
        .store
        .get_random_songs(
            size,
            ctx.p("genre")?.as_deref(),
            ctx.pint("fromYear", None, None, None)?,
            ctx.pint("toYear", None, None, None)?,
        )
        .await
        .map_err(Ctx::store_err)?;
    Outcome::keyed(
        "randomSongs",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}

/// File-structure directory: id 1 -> artists, artist -> albums, album
/// -> songs; anything else is 70 ("Not a directory").
pub async fn music_directory(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let sid = ctx.p("id")?.unwrap_or_default();
    if sid == "1" {
        let artists = ctx
            .store
            .get_artists(100_000, 0, None)
            .await
            .map_err(Ctx::store_err)?;
        let children = artists
            .iter()
            .map(|artist| {
                let aid = encode(IdKind::Artist, &artist.artist_mbid);
                SChild {
                    id: aid.clone(),
                    isDir: true,
                    title: artist.name.clone(),
                    artist: Some(artist.name.clone()),
                    coverArt: Some(aid),
                    ..SChild::default()
                }
            })
            .collect();
        return Outcome::keyed(
            "directory",
            SDirectory {
                id: "1".to_owned(),
                name: ctx.settings.server_name.clone(),
                child: children,
                ..SDirectory::default()
            },
        );
    }
    let (kind, internal) = decode(&sid)?;
    let internal = current_id(ctx, kind, internal).await?;
    let sid = encode(kind, &internal);
    match kind {
        IdKind::Artist => {
            let (artist, albums) = ctx
                .store
                .get_artist_with_albums(&internal)
                .await
                .map_err(Ctx::store_err)?
                .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Artist not found"))?;
            let children = albums.iter().map(super::views::to_album_child).collect();
            let plays = ctx
                .store
                .artist_plays(&internal)
                .await
                .map_err(Ctx::store_err)?;
            let (play_count, played) = plays.unzip();
            Outcome::keyed(
                "directory",
                SDirectory {
                    id: sid,
                    name: artist.name,
                    albumCount: Some(albums.len()),
                    playCount: play_count,
                    played: played.flatten(),
                    child: children,
                    ..SDirectory::default()
                },
            )
        }
        IdKind::Album => {
            let album = ctx
                .store
                .get_album(&internal)
                .await
                .map_err(Ctx::store_err)?
                .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Album not found"))?;
            let tracks = ctx
                .store
                .get_album_tracks(&internal)
                .await
                .map_err(Ctx::store_err)?;
            let children = tracks.iter().map(|track| ctx.child(track)).collect();
            Outcome::keyed(
                "directory",
                SDirectory {
                    id: sid,
                    parent: album
                        .artist_mbid
                        .as_ref()
                        .map(|mbid| encode(IdKind::Artist, mbid)),
                    name: album.title,
                    coverArt: Some(cover_id(&internal, album.cover_version.as_deref())),
                    albumCount: None,
                    songCount: Some(tracks.len()),
                    playCount: album.play_count,
                    played: super::views::played_iso(album.played_at.as_deref()),
                    child: children,
                },
            )
        }
        _ => Err(SubsonicError::new(NOT_FOUND, "Not a directory")),
    }
}

/// Largest artistCount, albumCount and songCount that search2 and search3
/// accept. Syncing clients page a library through these counts; a count
/// above this answers the parameter error, never a shorter page.
const MAX_SEARCH_COUNT: i64 = 2000;

/// Shared search query with per-type count+offset.
pub async fn search_query(
    ctx: &Ctx<'_>,
) -> Result<
    (
        Vec<super::views::ViewArtist>,
        Vec<super::views::ViewAlbum>,
        Vec<super::views::ViewTrack>,
    ),
    SubsonicError,
> {
    validate_music_folder(&ctx.params)?;
    let query = normalize_search_query(ctx.p("query")?.as_deref());
    let artist_count = ctx
        .pint("artistCount", Some(20), Some(0), Some(MAX_SEARCH_COUNT))?
        .unwrap_or(0)
        .max(0) as usize;
    let artist_offset = ctx
        .pint("artistOffset", Some(0), Some(0), Some(2_147_483_647))?
        .unwrap_or(0)
        .max(0) as usize;
    let album_count = ctx
        .pint("albumCount", Some(20), Some(0), Some(MAX_SEARCH_COUNT))?
        .unwrap_or(0)
        .max(0) as usize;
    let album_offset = ctx
        .pint("albumOffset", Some(0), Some(0), Some(2_147_483_647))?
        .unwrap_or(0)
        .max(0) as usize;
    let song_count = ctx
        .pint("songCount", Some(20), Some(0), Some(MAX_SEARCH_COUNT))?
        .unwrap_or(0)
        .max(0) as usize;
    let song_offset = ctx
        .pint("songOffset", Some(0), Some(0), Some(2_147_483_647))?
        .unwrap_or(0)
        .max(0) as usize;
    // A song link finds the library's copies of the songs it names, and
    // nothing else.
    if song_count > 0
        && let Some(query) = query.as_deref()
        && let Some(songs) = ctx
            .store
            .song_link_tracks(query)
            .await
            .map_err(Ctx::store_err)?
    {
        let songs = songs
            .into_iter()
            .skip(song_offset)
            .take(song_count)
            .collect();
        return Ok((Vec::new(), Vec::new(), songs));
    }
    let mut artists = Vec::new();
    if artist_count > 0 {
        artists = ctx
            .store
            .search_artists(artist_count, artist_offset, query.as_deref())
            .await
            .map_err(Ctx::store_err)?;
    }
    let mut albums = Vec::new();
    if album_count > 0 {
        albums = ctx
            .store
            .get_albums_offset(
                album_count,
                album_offset,
                // The empty-query sync pages in insertion order, so pages
                // already read stay put while a scan adds albums.
                if query.is_some() {
                    AlbumSort::Recent
                } else {
                    AlbumSort::Natural
                },
                None,
                None,
                None,
                query.as_deref(),
            )
            .await
            .map_err(Ctx::store_err)?;
    }
    let mut songs = Vec::new();
    if song_count > 0 {
        songs = ctx
            .store
            .get_tracks_page(song_count, song_offset, query.as_deref())
            .await
            .map_err(Ctx::store_err)?;
    }
    Ok((artists, albums, songs))
}

/// ID3 search.
pub async fn search3(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let (artists, albums, songs) = search_query(ctx).await?;
    Outcome::keyed(
        "searchResult3",
        SSearchResult {
            artist: artists
                .iter()
                .map(|artist| ctx.artist_id3(artist))
                .collect(),
            album: albums.iter().map(super::views::to_album_id3).collect(),
            song: songs.iter().map(|track| ctx.child(track)).collect(),
        },
    )
}

/// File-structure search.
pub async fn search2(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let (artists, albums, songs) = search_query(ctx).await?;
    Outcome::keyed(
        "searchResult2",
        SSearchResult {
            artist: artists
                .iter()
                .map(|artist| ctx.artist_file(artist))
                .collect(),
            album: albums.iter().map(super::views::to_album_child).collect(),
            song: songs.iter().map(|track| ctx.child(track)).collect(),
        },
    )
}

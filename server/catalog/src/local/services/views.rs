//! Shared domain errors, cover-missing checks, pagination/cursor helpers,
//! and album/track view builders for local library reads.

use std::collections::{HashMap, HashSet};

use droppedneedle_providers::musicbrainz::is_valid_mbid;
use rusqlite::types::Value;

use crate::artwork::KnownMissing;
use crate::local::LibraryDeps;
use crate::local::cursor::{Cursor, fresh_seed};
use crate::local::edition_tracks;
use crate::local::models::{
    AlbumListSort, AlbumPage, AlbumView, ArtistListScope, ArtistListSort, LetterBucket,
    LetterIndex, LetterKey, ListOrder, ListPageQuery, PlayStatView, RatingMode, TrackListSort,
    TrackView,
};
use crate::local::rules::validate_cursor_clock;
use crate::local::sqlite::PlacedPage;
use crate::local::stores::{
    After, AlbumRecord, AlbumSort, ArtistRecord, ArtistScope, ArtistSort, KeyedPage, RatingBound,
    StoreError, TrackRecord, TrackSort,
};
use crate::local::view::LibraryView;
use crate::local::view::marks::place_of;

/// Domain failures. Handlers convert these; nothing here names HTTP.
#[derive(Debug, PartialEq, Eq)]
pub enum LibraryFailure {
    /// Unknown id, or a track whose file is missing or excluded.
    NotFound,
    /// Bad input. The message is user-facing.
    InvalidInput(String),
    /// Not allowed. The message is user-facing.
    Forbidden(String),
    /// The database was too busy to answer in time. Names the operation.
    Busy(String),
    /// Store or port fault. The string goes to the log only.
    Internal(String),
}

impl From<StoreError> for LibraryFailure {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Busy(operation) => Self::Busy(operation),
            StoreError::Internal(cause) => Self::Internal(cause),
        }
    }
}

/// What the cover cache knows is missing.
fn known_missing(deps: &LibraryDeps) -> KnownMissing<'_> {
    deps.covers.known_missing()
}

/// The albums, by id, whose cover the web UI would ask for in vain:
/// no art of their own, and either no release group, or one whose cover
/// the cover cache knows is missing and that no live copy with art of its
/// own is identified as. Each album is `(id, own art, release group)`.
pub(crate) async fn albums_without_art_from<'a>(
    covers: &crate::artwork::ArtworkService,
    catalog: &crate::local::store::LocalCatalog,
    albums: impl IntoIterator<Item = (&'a str, bool, Option<&'a str>)>,
) -> Result<HashSet<String>, crate::local::stores::StoreError> {
    let known = covers.known_missing();
    let mut missing = HashSet::new();
    let mut asking: Vec<(String, String)> = Vec::new();
    for (id, own_art, group) in albums {
        if own_art {
            continue;
        }
        match group.filter(|group| !group.trim().is_empty()) {
            None => {
                missing.insert(id.to_owned());
            }
            Some(group) if known.release_group_cover(group) => {
                asking.push((id.to_owned(), group.to_owned()));
            }
            Some(_) => {}
        }
    }
    if asking.is_empty() {
        return Ok(missing);
    }
    let mut groups: Vec<String> = asking.iter().map(|(_, group)| group.clone()).collect();
    groups.sort();
    groups.dedup();
    let with_art = catalog.release_groups_with_art(&groups).await?;
    missing.extend(
        asking
            .into_iter()
            .filter(|(_, group)| !with_art.contains(&group.to_ascii_lowercase()))
            .map(|(id, _)| id),
    );
    Ok(missing)
}

/// [`albums_without_art_from`] for callers holding [`LibraryDeps`].
pub(crate) async fn albums_without_art<'a>(
    deps: &LibraryDeps,
    albums: impl IntoIterator<Item = (&'a str, bool, Option<&'a str>)>,
) -> Result<HashSet<String>, LibraryFailure> {
    Ok(albums_without_art_from(&deps.covers, &deps.catalog, albums).await?)
}

/// [`albums_without_art`] for album records.
async fn albums_missing_art(
    deps: &LibraryDeps,
    records: &[AlbumRecord],
) -> Result<HashSet<String>, LibraryFailure> {
    albums_without_art(
        deps,
        records.iter().map(|record| {
            (
                record.id.as_str(),
                record.cover_available,
                record.release_group_mbid.as_deref(),
            )
        }),
    )
    .await
}

/// [`albums_without_art`] for the albums of track records, by album id.
pub(super) async fn track_albums_missing_art(
    deps: &LibraryDeps,
    records: &[TrackRecord],
) -> Result<HashSet<String>, LibraryFailure> {
    albums_without_art(
        deps,
        records.iter().map(|record| {
            (
                record.album_id.as_str(),
                record.cover_available,
                record.release_group_mbid.as_deref(),
            )
        }),
    )
    .await
}

/// The artists, by id, whose picture the web UI would ask for in vain:
/// a linked artist whose picture the cover cache knows is missing, or
/// an unlinked one with no album art for the library artist route to draw.
pub(crate) async fn artists_missing_art(
    deps: &LibraryDeps,
    records: &[ArtistRecord],
) -> Result<HashSet<String>, LibraryFailure> {
    let known = known_missing(deps);
    let mut missing = HashSet::new();
    let mut unlinked = Vec::new();
    for record in records {
        match record.artist_mbid.as_deref() {
            Some(mbid) if is_valid_mbid(&mbid.trim().to_ascii_lowercase()) => {
                if known.artist_image(mbid) {
                    missing.insert(record.id.clone());
                }
            }
            _ => unlinked.push(record.id.clone()),
        }
    }
    if unlinked.is_empty() {
        return Ok(missing);
    }
    let with_art = deps.catalog.artists_with_album_art(&unlinked).await?;
    missing.extend(unlinked.into_iter().filter(|id| !with_art.contains(id)));
    Ok(missing)
}

/// Parse `limit`/`offset`: defaults, then range.
pub(super) fn page(
    limit: Option<i64>,
    offset: Option<i64>,
    default: u64,
    max: u64,
) -> Result<(u64, u64), LibraryFailure> {
    let limit = limit.map_or(Ok(default), |value| {
        if (1..=max as i64).contains(&value) {
            Ok(value as u64)
        } else {
            Err(LibraryFailure::InvalidInput(format!(
                "limit must be 1-{max}"
            )))
        }
    })?;
    let offset = offset.map_or(Ok(0), |value| {
        if value >= 0 {
            Ok(value as u64)
        } else {
            Err(LibraryFailure::InvalidInput(
                "offset must be 0 or more".to_owned(),
            ))
        }
    })?;
    Ok((limit, offset))
}

/// Whether the list runs largest first. Absent is ascending, except in the
/// favourites order, which starts from the newest.
pub(super) fn descending(order: Option<ListOrder>, favorited: bool) -> bool {
    match order {
        None => favorited,
        Some(ListOrder::Asc) => false,
        Some(ListOrder::Desc) => true,
    }
}

/// The user whose favourites a list is narrowed to, if asked.
pub(super) fn favorites_of(favorites: Option<bool>, user_id: &str) -> Option<String> {
    favorites.unwrap_or(false).then(|| user_id.to_owned())
}

/// The cursor tag of a list: its order, whether it lists favourites, and
/// which part of the library when not the caller's own.
pub(super) fn list_order(order: String, favorites: bool, view: &LibraryView) -> String {
    let favorites = if favorites { "/favorites" } else { "" };
    format!("{order}{favorites}{}", view.kind().tag())
}

pub(super) fn album_sort(sort: Option<AlbumListSort>, favorites: bool) -> AlbumSort {
    match sort {
        None if favorites => AlbumSort::Favorited,
        None | Some(AlbumListSort::Name) => AlbumSort::Name,
        Some(AlbumListSort::DateAdded) => AlbumSort::DateAdded,
        Some(AlbumListSort::Year) => AlbumSort::Year,
        Some(AlbumListSort::Artist) => AlbumSort::Artist,
        Some(AlbumListSort::Random) => AlbumSort::Random,
        Some(AlbumListSort::Rediscover) => AlbumSort::Rediscover,
        Some(AlbumListSort::ServerPlays) => AlbumSort::ServerPlays,
    }
}

pub(super) fn artist_sort(sort: Option<ArtistListSort>, favorites: bool) -> ArtistSort {
    match sort {
        None if favorites => ArtistSort::Favorited,
        None | Some(ArtistListSort::Name) => ArtistSort::Name,
        Some(ArtistListSort::AlbumCount) => ArtistSort::AlbumCount,
        Some(ArtistListSort::AppearanceCount) => ArtistSort::AppearanceCount,
        Some(ArtistListSort::DateAdded) => ArtistSort::DateAdded,
        Some(ArtistListSort::MyPlays) => ArtistSort::MyPlays,
        Some(ArtistListSort::ServerPlays) => ArtistSort::ServerPlays,
    }
}

pub(super) fn track_sort(sort: Option<TrackListSort>, favorites: bool) -> TrackSort {
    match sort {
        None if favorites => TrackSort::Favorited,
        None | Some(TrackListSort::Title) => TrackSort::Title,
        Some(TrackListSort::DateAdded) => TrackSort::DateAdded,
        Some(TrackListSort::Artist) => TrackSort::Artist,
        Some(TrackListSort::Album) => TrackSort::Album,
        Some(TrackListSort::Random) => TrackSort::Random,
        Some(TrackListSort::ServerPlays) => TrackSort::ServerPlays,
    }
}

fn decode_cursor(text: &str, order: &str, width: usize) -> Result<Cursor, LibraryFailure> {
    Cursor::decode(text, order, width).map_err(|_| {
        LibraryFailure::InvalidInput(
            "after is not a cursor from this list and order; start from the first page".to_owned(),
        )
    })
}

/// Where a page of the list taken in `order` starts: the first page, or
/// after the cursor's row. A first page in random order draws its seed.
/// A cursor from another list or order (or carrying a clock pin where none
/// belongs) is bad input.
pub(super) fn start_after(
    after: Option<&str>,
    order: &str,
    width: usize,
    random: bool,
) -> Result<After, LibraryFailure> {
    let Some(text) = after else {
        return Ok(After {
            seed: if random { fresh_seed() } else { 0 },
            key: None,
            offset: 0,
        });
    };
    let cursor = decode_cursor(text, order, width)?;
    if cursor.at.is_some() {
        return Err(LibraryFailure::InvalidInput(
            "after is not a cursor from this list and order; start from the first page".to_owned(),
        ));
    }
    Ok(After {
        seed: cursor.seed,
        key: Some(cursor.key),
        offset: 0,
    })
}

/// Where a page of a long list taken in `order` starts: the first page,
/// after the cursor's row, or at a position. A random order reads its
/// shuffle from the cursor, else from `seed`, else draws one. A cursor
/// sent with a position or a seed, or a negative position, is bad input.
pub(crate) fn start(
    page: &ListPageQuery,
    order: &str,
    width: usize,
    random: bool,
) -> Result<After, LibraryFailure> {
    if page.after.is_some() && (page.offset.is_some() || page.seed.is_some()) {
        return Err(LibraryFailure::InvalidInput(
            "after reads on from its own place; send it without offset or seed".to_owned(),
        ));
    }
    let offset = match page.offset {
        None => 0,
        Some(offset) => u64::try_from(offset)
            .map_err(|_| LibraryFailure::InvalidInput("offset must be 0 or more".to_owned()))?,
    };
    let mut after = start_after(page.after.as_deref(), order, width, random)?;
    if after.key.is_none() {
        after.offset = offset;
        if let (true, Some(seed)) = (random, page.seed) {
            after.seed = seed;
        }
    }
    Ok(after)
}

/// Like [`start`], plus snapshot clock pinning when a track filter uses
/// clock-dependent `last_played` rules. Returns `(after, snapshot_at, next_at)`.
pub(super) fn start_with_clock(
    page: &ListPageQuery,
    order: &str,
    width: usize,
    random: bool,
    uses_clock: bool,
    now_ms: i64,
) -> Result<(After, i64, Option<i64>), LibraryFailure> {
    if !uses_clock {
        let after = start(page, order, width, random)?;
        return Ok((after, now_ms, None));
    }
    if page.after.is_some() && (page.offset.is_some() || page.seed.is_some()) {
        return Err(LibraryFailure::InvalidInput(
            "after reads on from its own place; send it without offset or seed".to_owned(),
        ));
    }
    if let Some(text) = page.after.as_deref() {
        let cursor = decode_cursor(text, order, width)?;
        let Some(at) = cursor.at else {
            return Err(LibraryFailure::InvalidInput(
                "after is not a cursor from this list and order; start from the first page"
                    .to_owned(),
            ));
        };
        let snapshot_at = validate_cursor_clock(at, now_ms)
            .map_err(|message| LibraryFailure::InvalidInput(message.to_owned()))?;
        return Ok((
            After {
                seed: cursor.seed,
                key: Some(cursor.key),
                offset: 0,
            },
            snapshot_at,
            Some(snapshot_at),
        ));
    }
    let after = start(page, order, width, random)?;
    Ok((after, now_ms, Some(now_ms)))
}

/// A list's letter index from its rows per letter, ascending, turned the
/// way the list runs: each letter's first position and count, letters
/// with no rows left out.
pub(super) fn letter_index(counts: Vec<u64>, descending: bool) -> LetterIndex {
    let mut letters: Vec<(LetterKey, u64)> = LetterKey::ALL.into_iter().zip(counts).collect();
    if descending {
        letters.reverse();
    }
    let mut position = 0;
    LetterIndex {
        letters: letters
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(key, count)| {
                let bucket = LetterBucket {
                    key,
                    position,
                    count,
                };
                position += count;
                bucket
            })
            .collect(),
    }
}

/// The cursor of the page after one that started at `after`.
pub(super) fn next_cursor(
    order: String,
    after: &After,
    at: Option<i64>,
    key: Option<Vec<Value>>,
) -> Option<String> {
    key.map(|key| {
        Cursor {
            order,
            seed: after.seed,
            at,
            key,
        }
        .encode()
    })
}

/// A page of a list of albums, marked for the caller.
pub(super) async fn album_page(
    deps: &LibraryDeps,
    view: &LibraryView,
    order: String,
    after: &After,
    page: KeyedPage<AlbumRecord>,
) -> Result<AlbumPage, LibraryFailure> {
    Ok(AlbumPage {
        server_plays: None,
        items: album_views_for(deps, view, page.items, true).await?,
        total: page.total,
        next: next_cursor(order, after, None, page.next),
    })
}

pub(super) fn artist_scope(scope: Option<ArtistListScope>) -> ArtistScope {
    match scope {
        None | Some(ArtistListScope::All) => ArtistScope::All,
        Some(ArtistListScope::AlbumArtists) => ArtistScope::AlbumArtists,
        Some(ArtistListScope::Contributors) => ArtistScope::Contributors,
    }
}

/// Blank filter text reads as absent.
pub(super) fn clean_q(q: Option<&str>) -> Option<String> {
    q.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Blank format reads as absent; the rest lowercases so `FLAC` and `flac`
/// match the same rows.
/// The formats an album list keeps or hides, lowercased: `formats`
/// (comma-separated), else the one `format`. Blanks drop out.
pub(super) fn clean_formats(formats: Option<&str>, format: Option<&str>) -> Vec<String> {
    let mut cleaned: Vec<String> = formats
        .or(format)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_lowercase)
        .collect();
    cleaned.sort_unstable();
    cleaned.dedup();
    cleaned
}

/// A minimum track count is 1-10000; 1 keeps everything, so it reads as
/// absent.
pub(super) fn check_min_tracks(min: Option<u32>) -> Result<Option<u32>, LibraryFailure> {
    match min {
        None | Some(1) => Ok(None),
        Some(min @ 2..=10_000) => Ok(Some(min)),
        Some(other) => Err(LibraryFailure::InvalidInput(format!(
            "min_tracks {other} out of range: want 1-10000"
        ))),
    }
}

/// The caller's star span a list keeps: `rating` 1-5, and that many stars
/// or more, or with `at_most` that many or fewer. Items the caller did not
/// rate are never kept. No `rating` keeps everything.
pub(super) fn rating_bound(
    rating: Option<u8>,
    mode: Option<RatingMode>,
    user_id: &str,
) -> Result<Option<RatingBound>, LibraryFailure> {
    let at_most = mode == Some(RatingMode::AtMost);
    match rating {
        None => Ok(None),
        Some(stars @ 1..=5) => {
            let (low, high) = if at_most { (1, stars) } else { (stars, 5) };
            Ok(Some(RatingBound {
                user_id: user_id.to_owned(),
                low,
                high,
            }))
        }
        Some(other) => Err(LibraryFailure::InvalidInput(format!(
            "rating {other} out of range: want 1-5"
        ))),
    }
}

/// Decade start years are multiples of ten in a sane range.
pub(super) fn check_decade(decade: Option<i64>) -> Result<Option<i64>, LibraryFailure> {
    match decade {
        None => Ok(None),
        Some(year) if (1800..=2100).contains(&year) && year % 10 == 0 => Ok(Some(year)),
        Some(year) => Err(LibraryFailure::InvalidInput(format!(
            "unknown decade '{year}': want a start year like 1990"
        ))),
    }
}

/// Release year bounds are 1800..=2100 and `year_from <= year_to` when both are set.
pub(super) fn check_year_range(
    year_from: Option<i64>,
    year_to: Option<i64>,
) -> Result<(Option<i64>, Option<i64>), LibraryFailure> {
    let check_one = |label: &str, value: Option<i64>| match value {
        None => Ok(None),
        Some(year) if (1800..=2100).contains(&year) => Ok(Some(year)),
        Some(year) => Err(LibraryFailure::InvalidInput(format!(
            "{label} {year} out of range: want 1800-2100"
        ))),
    };
    let from = check_one("year_from", year_from)?;
    let to = check_one("year_to", year_to)?;
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        return Err(LibraryFailure::InvalidInput(
            "year_from must be less than or equal to year_to".to_owned(),
        ));
    }
    Ok((from, to))
}

/// Album records as the pages show them: the caller's favorite flags, how
/// Album records as the caller sees them, in order: each with whether the
/// caller favorited it, whether its cover is known missing, how many tracks
/// each album's edition has and its place in `view` (all `Yours` when
/// `mine_list` is true on a `Mine` view; otherwise read in the same snapshot
/// as favorites).
pub(in crate::local) async fn album_views_for(
    deps: &LibraryDeps,
    view: &LibraryView,
    records: Vec<AlbumRecord>,
    mine_list: bool,
) -> Result<Vec<AlbumView>, LibraryFailure> {
    let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
    let PlacedPage {
        favorites,
        places,
        hidden_songs,
        ..
    } = deps
        .catalog
        .filter_favorites_and_places(view, "album", &ids, &ids, mine_list)
        .await?;
    let missing = albums_missing_art(deps, &records).await?;
    let tracks = edition_tracks::album_tracks(&deps.catalog, &deps.releases, &ids).await?;
    Ok(records
        .into_iter()
        .map(|record| {
            let favorite = favorites.contains(&record.id);
            let art_missing = missing.contains(&record.id);
            let expected = tracks.get(&record.id).and_then(|tracks| tracks.expected);
            let place = place_of(&places, &record.id, record.track_count > 0);
            let mine = hidden_songs
                .get(&record.id)
                .map(|hidden| record.track_count.saturating_sub(*hidden));
            AlbumView {
                expected_track_count: expected,
                mine_track_count: mine,
                ..AlbumView::from((record, favorite, art_missing, place))
            }
        })
        .collect())
}

/// Subset of the stored `Release` JSON needed for a short edition label.
#[derive(serde::Deserialize)]
struct StoredReleaseLabelMeta {
    date: Option<String>,
    country: Option<String>,
    disambiguation: Option<String>,
    #[serde(default)]
    media: Vec<StoredMediumFormat>,
}

#[derive(serde::Deserialize)]
struct StoredMediumFormat {
    format: Option<String>,
}

/// Populate `sample_track_title`, `edition_label`, and (for administrators)
/// `folder_path` on a small set of album views (album detail and copy listings
/// only; never bulk album lists). Reads strictly from local SQLite and the
/// metadata cache with zero network calls.
pub(super) async fn attach_copy_hints(
    deps: &LibraryDeps,
    views: &mut [AlbumView],
    is_admin: bool,
) -> Result<(), LibraryFailure> {
    if views.is_empty() {
        return Ok(());
    }
    let album_ids: Vec<String> = views.iter().map(|view| view.id.clone()).collect();
    let sample_tracks = deps.catalog.album_sample_tracks(&album_ids).await?;

    let mut release_mbids: Vec<String> = views
        .iter()
        .filter(|view| !view.guess_contradicted)
        .filter_map(|view| view.release_mbid.as_deref())
        .map(|mbid| mbid.trim().to_ascii_lowercase())
        .filter(|mbid| !mbid.is_empty())
        .collect();
    release_mbids.sort_unstable();
    release_mbids.dedup();

    let mut edition_labels: HashMap<String, String> = HashMap::new();
    if !release_mbids.is_empty() {
        let docs = deps
            .catalog
            .stored_release_documents(&release_mbids)
            .await?;
        for (release_mbid, json) in docs {
            if let Ok(meta) = serde_json::from_str::<StoredReleaseLabelMeta>(&json) {
                let formats: Vec<String> = meta
                    .media
                    .into_iter()
                    .filter_map(|medium| medium.format)
                    .collect();
                if let Some(label) = crate::metadata::album::format_edition_label(
                    meta.date.as_deref(),
                    meta.country.as_deref(),
                    &formats,
                    meta.disambiguation.as_deref(),
                ) {
                    edition_labels.insert(release_mbid, label);
                }
            }
        }
        let missing_pairs: Vec<(String, String)> = views
            .iter()
            .filter(|view| !view.guess_contradicted)
            .filter_map(|view| {
                let group = view.release_group_mbid.as_deref()?.trim();
                let release = view.release_mbid.as_deref()?.trim().to_ascii_lowercase();
                if group.is_empty() || release.is_empty() || edition_labels.contains_key(&release) {
                    return None;
                }
                Some((group.to_owned(), release))
            })
            .collect();
        if !missing_pairs.is_empty() {
            edition_labels.extend(deps.releases.held_edition_labels(&missing_pairs).await);
        }
    }

    for view in views {
        if let Some((title, path)) = sample_tracks.get(&view.id) {
            view.sample_track_title = title.clone();
            if is_admin {
                view.folder_path = path.as_deref().and_then(|raw| {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return None;
                    }
                    match trimmed.rsplit_once('/') {
                        Some((dir, _)) if !dir.is_empty() => Some(dir.to_owned()),
                        _ => Some(trimmed.to_owned()),
                    }
                });
            }
        }
        if !view.guess_contradicted
            && let Some(release_mbid) = view.release_mbid.as_deref()
        {
            let key = release_mbid.trim().to_ascii_lowercase();
            view.edition_label = edition_labels.get(&key).cloned();
        }
    }
    Ok(())
}

/// The caller's plays of each of a page's `ids` of `kind`, every id
/// present: an item never played counts zero with no last play.
pub(super) async fn page_play_stats(
    deps: &LibraryDeps,
    user_id: &str,
    kind: &str,
    ids: Vec<String>,
) -> Result<HashMap<String, PlayStatView>, LibraryFailure> {
    let history = deps.catalog.play_stats(user_id, kind, &ids).await?;
    Ok(ids
        .into_iter()
        .map(|id| {
            let (play_count, last_played) = history.get(&id).copied().unwrap_or_default();
            let stat = PlayStatView {
                play_count,
                last_played,
            };
            (id, stat)
        })
        .collect())
}

/// Favorite flags for one page of ids. Empty pages skip the store call.
pub(super) async fn favorites_for(
    deps: &LibraryDeps,
    user_id: &str,
    kind: &str,
    ids: &[String],
) -> Result<HashSet<String>, LibraryFailure> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    deps.catalog
        .filter_favorites(user_id, kind, ids)
        .await
        .map_err(LibraryFailure::from)
}

/// Track records as the caller sees them, in order: each with whether the
/// caller favorited it, whether its album's cover is known missing and
/// where that album stands in their library.
pub(crate) async fn track_views(
    deps: &LibraryDeps,
    view: &LibraryView,
    records: Vec<TrackRecord>,
) -> Result<Vec<TrackView>, LibraryFailure> {
    track_views_for(deps, view, records, false).await
}

/// [`track_views`] sharing one pooled snapshot for favorites and album places.
pub(super) async fn track_views_for(
    deps: &LibraryDeps,
    view: &LibraryView,
    records: Vec<TrackRecord>,
    mine_list: bool,
) -> Result<Vec<TrackView>, LibraryFailure> {
    let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
    let album_ids: Vec<String> = records
        .iter()
        .map(|record| record.album_id.clone())
        .collect();
    let PlacedPage {
        favorites,
        places,
        hidden_tracks,
        ..
    } = deps
        .catalog
        .filter_favorites_and_places(view, "track", &ids, &album_ids, mine_list)
        .await?;
    let missing = track_albums_missing_art(deps, &records).await?;
    let is_admin = view.is_admin();
    Ok(records
        .into_iter()
        .map(|record| {
            let favorite = favorites.contains(&record.id);
            let art_missing = missing.contains(&record.album_id);
            let place = hidden_tracks
                .get(&record.id)
                .copied()
                .unwrap_or_else(|| place_of(&places, &record.album_id, true));
            TrackView::from((record, favorite, art_missing, place, is_admin))
        })
        .collect())
}

/// The catalog album an id names now. A merged or retired album's old id
/// answers for the album it was merged into. Unknown ids are 404.
pub(super) async fn album_record(
    deps: &LibraryDeps,
    id: &str,
) -> Result<AlbumRecord, LibraryFailure> {
    let current = deps
        .catalog
        .current_album(id)
        .await?
        .ok_or(LibraryFailure::NotFound)?;
    deps.catalog
        .get_album(&current)
        .await?
        .ok_or(LibraryFailure::NotFound)
}

/// Resolve a local artist id, alias, retired id or MusicBrainz artist id to
/// its live local artist id without loading its counts. Unknown ids are 404.
pub(super) async fn resolve_artist_id(
    deps: &LibraryDeps,
    id: &str,
) -> Result<String, LibraryFailure> {
    find_artist_id(deps, id)
        .await?
        .ok_or(LibraryFailure::NotFound)
}

/// [`resolve_artist_id`], with `None` for an unknown id.
async fn find_artist_id(deps: &LibraryDeps, id: &str) -> Result<Option<String>, LibraryFailure> {
    if let Some(current) = deps.catalog.current_artist(id).await? {
        return Ok(Some(current));
    }
    Ok(deps.catalog.artist_for_mbid(id).await?)
}

/// The catalog artist an id names now, as [`album_record`] does for albums,
/// or the artist linked to it when the id is a MusicBrainz artist id, so a
/// provider artist page can ask by the id it holds. Unknown ids are `None`:
/// asking whether the library holds an artist is no fault. Its counts are
/// the view's.
pub(super) async fn artist_record(
    deps: &LibraryDeps,
    view: &LibraryView,
    id: &str,
) -> Result<Option<ArtistRecord>, LibraryFailure> {
    let Some(current) = find_artist_id(deps, id).await? else {
        return Ok(None);
    };
    Ok(deps.catalog.get_artist(view, &current).await?)
}

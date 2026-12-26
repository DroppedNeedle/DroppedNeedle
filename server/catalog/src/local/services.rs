//! Domain logic for the library reads. Every function answers one route:
//! validate, read through the ports, shape the view. Failures are domain
//! typed; handlers map them to HTTP in `error`.

use std::collections::{HashMap, HashSet};

use super::LibraryDeps;
use super::cursor::{Cursor, fresh_seed};
use super::edition_tracks::{self, AlbumTracks, group_tracks};
use super::models::{
    AlbumDetailView, AlbumFormatCount, AlbumFormatCounts, AlbumListSort, AlbumPage, AlbumQuery,
    AlbumView, ArtistGapAlbum, ArtistGapQuery, ArtistGapResponse, ArtistListScope, ArtistListSort,
    ArtistPage, ArtistQuery, ArtistView, CursorQuery, DecadeShelf, DecadesResponse, FormatMode,
    GenreView, GenresResponse, HeldTracks, LetterBucket, LetterIndex, LetterKey,
    LibraryAlbumStatus, LibraryMembershipRequest, LibraryMembershipResponse, LibraryPlace,
    LibraryStatusTrack, ListOrder, ListPageQuery, LyricLine, LyricsView, ManagementHoldView,
    PageQuery, PlayStatView, RatingMode, RecentQuery, ResolveTracksRequest, ResolveTracksResponse,
    ResolvedTrack, StatsView, SuggestionReason, SuggestionTrack, SuggestionsQuery,
    SuggestionsResponse, TrackListPage, TrackListSort, TrackPage, TrackQuery, TrackView,
    TracksMode, UnlinkedCopies, UnlinkedCopiesQuery,
};
use super::rules::list::smart_page_start;
use super::rules::sql::SmartSort;
use super::rules::{AlbumRuleGroup, ArtistRuleGroup, TrackRuleGroup, validate_cursor_clock};
use super::sql;
use super::stores::{
    After, AlbumFilter, AlbumRecord, AlbumRulesFilter, AlbumSort, ArtistBounds, ArtistRecord,
    ArtistRulesFilter, ArtistScope, ArtistSort, KeyedPage, RatingBound, StoreError, TrackFilter,
    TrackRecord, TrackRulesFilter, TrackSort, UpgradePolicy,
};
use super::view::LibraryView;
use super::view::marks::{marked_albums, nearest, owned_places, place_of};
use crate::artwork::KnownMissing;
use droppedneedle_kernel::db::fold_text;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use rusqlite::types::Value;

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

/// The albums, by id, whose cover the web UI would ask for and get a 404:
/// no art of their own, and either no release group, or one whose cover
/// the cover cache knows is missing and that no live copy with art of its
/// own is identified as. Each album is `(id, own art, release group)`.
pub(crate) async fn albums_without_art_from<'a>(
    covers: &crate::artwork::ArtworkService,
    catalog: &super::store::LocalCatalog,
    albums: impl IntoIterator<Item = (&'a str, bool, Option<&'a str>)>,
) -> Result<HashSet<String>, super::stores::StoreError> {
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
            .filter(|(_, group)| !with_art.contains(group))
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

/// The artists, by id, whose picture the web UI would ask for and get a
/// 404: a linked artist whose picture the cover cache knows is missing, or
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
fn page(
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
fn descending(order: Option<ListOrder>, favorited: bool) -> bool {
    match order {
        None => favorited,
        Some(ListOrder::Asc) => false,
        Some(ListOrder::Desc) => true,
    }
}

/// The user whose favourites a list is narrowed to, if asked.
fn favorites_of(favorites: Option<bool>, user_id: &str) -> Option<String> {
    favorites.unwrap_or(false).then(|| user_id.to_owned())
}

/// The cursor tag of a list: its order, whether it lists favourites, and
/// which part of the library when not the caller's own.
fn list_order(order: String, favorites: bool, view: &LibraryView) -> String {
    let favorites = if favorites { "/favorites" } else { "" };
    format!("{order}{favorites}{}", view.kind().tag())
}

fn album_sort(sort: Option<AlbumListSort>, favorites: bool) -> AlbumSort {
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

fn artist_sort(sort: Option<ArtistListSort>, favorites: bool) -> ArtistSort {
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

fn track_sort(sort: Option<TrackListSort>, favorites: bool) -> TrackSort {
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
fn start_after(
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
fn start_with_clock(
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
fn letter_index(counts: Vec<u64>, descending: bool) -> LetterIndex {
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
fn next_cursor(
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
async fn album_page(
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

fn artist_scope(scope: Option<ArtistListScope>) -> ArtistScope {
    match scope {
        None | Some(ArtistListScope::All) => ArtistScope::All,
        Some(ArtistListScope::AlbumArtists) => ArtistScope::AlbumArtists,
        Some(ArtistListScope::Contributors) => ArtistScope::Contributors,
    }
}

/// Blank filter text reads as absent.
fn clean_q(q: Option<&str>) -> Option<String> {
    q.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Blank format reads as absent; the rest lowercases so `FLAC` and `flac`
/// match the same rows.
/// The formats an album list keeps or hides, lowercased: `formats`
/// (comma-separated), else the one `format`. Blanks drop out.
fn clean_formats(formats: Option<&str>, format: Option<&str>) -> Vec<String> {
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
fn check_min_tracks(min: Option<u32>) -> Result<Option<u32>, LibraryFailure> {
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
fn rating_bound(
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
fn check_decade(decade: Option<i64>) -> Result<Option<i64>, LibraryFailure> {
    match decade {
        None => Ok(None),
        Some(year) if (1800..=2100).contains(&year) && year % 10 == 0 => Ok(Some(year)),
        Some(year) => Err(LibraryFailure::InvalidInput(format!(
            "unknown decade '{year}': want a start year like 1990"
        ))),
    }
}

/// Release year bounds are 1800..=2100 and `year_from <= year_to` when both are set.
fn check_year_range(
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
pub(super) async fn album_views_for(
    deps: &LibraryDeps,
    view: &LibraryView,
    records: Vec<AlbumRecord>,
    mine_list: bool,
) -> Result<Vec<AlbumView>, LibraryFailure> {
    let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
    let (favorites, places) = deps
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
            AlbumView {
                expected_track_count: expected,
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
async fn attach_copy_hints(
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
async fn page_play_stats(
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

/// The track `id` names now, over an alias. Unknown and unplayable tracks
/// are 404.
pub async fn track(
    deps: &LibraryDeps,
    view: &LibraryView,
    id: &str,
) -> Result<TrackView, LibraryFailure> {
    let record = deps.catalog.get_track(id).await?;
    track_views(deps, view, record.into_iter().collect())
        .await?
        .pop()
        .ok_or(LibraryFailure::NotFound)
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
async fn track_views_for(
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
    let (favorites, places) = deps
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
            let place = place_of(&places, &record.album_id, true);
            TrackView::from((record, favorite, art_missing, place, is_admin))
        })
        .collect())
}

/// The catalog album an id names now. A merged or retired album's old id
/// answers for the album it was merged into. Unknown ids are 404.
async fn album_record(deps: &LibraryDeps, id: &str) -> Result<AlbumRecord, LibraryFailure> {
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
async fn resolve_artist_id(deps: &LibraryDeps, id: &str) -> Result<String, LibraryFailure> {
    if let Some(current) = deps.catalog.current_artist(id).await? {
        return Ok(current);
    }
    deps.catalog
        .artist_for_mbid(id)
        .await?
        .ok_or(LibraryFailure::NotFound)
}

/// The catalog artist an id names now, as [`album_record`] does for albums,
/// or the artist linked to it when the id is a MusicBrainz artist id, so a
/// provider artist page can ask by the id it holds. Unknown ids are 404.
/// Its counts are the view's.
async fn artist_record(
    deps: &LibraryDeps,
    view: &LibraryView,
    id: &str,
) -> Result<ArtistRecord, LibraryFailure> {
    let current = resolve_artist_id(deps, id).await?;
    deps.catalog
        .get_artist(view, &current)
        .await?
        .ok_or(LibraryFailure::NotFound)
}

/// The album list's filter, checked.
pub(crate) fn album_filter(
    query: &AlbumQuery,
    user_id: &str,
) -> Result<AlbumFilter, LibraryFailure> {
    let (year_from, year_to) = check_year_range(query.year_from, query.year_to)?;
    let rules = match query.rule_group.as_deref() {
        None => None,
        Some(raw) => Some(AlbumRulesFilter {
            user_id: user_id.to_owned(),
            group: AlbumRuleGroup::parse_query(raw).map_err(LibraryFailure::InvalidInput)?,
        }),
    };
    Ok(AlbumFilter {
        missing_album_ids: None,
        q: clean_q(query.q.as_deref()),
        artist_id: query.artist_id.clone(),
        decade: check_decade(query.decade)?,
        genre: clean_q(query.genre.as_deref()),
        year_from,
        year_to,
        lossless: query.lossless,
        formats: clean_formats(query.formats.as_deref(), query.format.as_deref()),
        without_formats: query.format_mode == Some(FormatMode::Without),
        min_tracks: check_min_tracks(query.min_tracks)?,
        tracks_below: query.tracks_mode == Some(TracksMode::Below),
        rating: rating_bound(query.rating, query.rating_mode, user_id)?,
        favorites_of: favorites_of(query.favorites, user_id),
        rules,
    })
}

/// One page of the view's albums.
pub async fn list_albums(
    deps: &LibraryDeps,
    view: &LibraryView,
    paging: &ListPageQuery,
    query: &AlbumQuery,
    server_plays_admin: Option<&droppedneedle_auth::Admin>,
) -> Result<AlbumPage, LibraryFailure> {
    let (limit, _) = page(paging.limit, None, 50, 200)?;
    let mut filter = album_filter(query, view.user_id())?;
    let missing = if query.missing_tracks == Some(true) {
        let missing = deps.catalog.missing_albums().await?;
        filter.missing_album_ids = Some(missing.ids_json.clone());
        Some(missing)
    } else {
        None
    };
    let favorites = filter.favorites_of.is_some();
    let sort = album_sort(query.sort, favorites);
    if sort == AlbumSort::ServerPlays && server_plays_admin.is_none() {
        return Err(LibraryFailure::Forbidden(
            "Server play totals are restricted to administrators.".to_owned(),
        ));
    }
    let descending = descending(query.order, sort == AlbumSort::Favorited);
    let mode = if missing.is_some() {
        "/missing-tracks"
    } else {
        ""
    };
    let rule_tag = filter
        .rules
        .as_ref()
        .map(|rules| format!("/rg:{}", rules.group.canonical_hash()))
        .unwrap_or_default();
    let order = list_order(
        format!("albums/{sort:?}/{descending}{mode}{rule_tag}"),
        favorites,
        view,
    );
    let after = start(
        paging,
        &order,
        sql::album_keys(sort, descending).len(),
        sort == AlbumSort::Random,
    )?;
    let page = deps
        .catalog
        .list_albums(view, &filter, sort, descending, limit, &after)
        .await?;
    let mut page = album_page(deps, view, order, &after, page).await?;
    if let Some(admin) = server_plays_admin {
        let ids = page.items.iter().map(|album| album.id.clone()).collect();
        page.server_plays = Some(super::play_totals::album_totals(deps, admin, ids).await?);
    }
    if let Some(missing) = missing {
        for album in &mut page.items {
            album.unowned_count = missing.counts.get(&album.id).copied();
        }
    }
    Ok(page)
}

/// The album list's letter index for its filters and sort: by title or by
/// album artist, else no letters.
pub async fn album_letters(
    deps: &LibraryDeps,
    view: &LibraryView,
    query: &AlbumQuery,
) -> Result<LetterIndex, LibraryFailure> {
    let mut filter = album_filter(query, view.user_id())?;
    let sort = album_sort(query.sort, filter.favorites_of.is_some());
    if !matches!(sort, AlbumSort::Name | AlbumSort::Artist) {
        return Ok(letter_index(Vec::new(), false));
    }
    if query.missing_tracks == Some(true) {
        filter.missing_album_ids = Some(deps.catalog.missing_albums().await?.ids_json.clone());
    }
    let counts = deps.catalog.album_letters(view, &filter, sort).await?;
    Ok(letter_index(counts, descending(query.order, false)))
}

/// One catalog album, answered for the album the id names now. Unknown ids
/// are 404.
pub async fn get_album(
    deps: &LibraryDeps,
    view: &LibraryView,
    id: &str,
) -> Result<AlbumDetailView, LibraryFailure> {
    let record = album_record(deps, id).await?;
    let hold = deps.catalog.management_hold(&record.id).await?;
    let state = deps
        .catalog
        .album_page_state(&record.id)
        .await?
        .ok_or(LibraryFailure::NotFound)?;
    let mut album = marked_albums(deps, view, vec![record])
        .await?
        .pop()
        .ok_or(LibraryFailure::NotFound)?;
    attach_copy_hints(deps, std::slice::from_mut(&mut album), view.is_admin()).await?;
    Ok(AlbumDetailView {
        album,
        management_hold: hold.map(|hold| ManagementHoldView {
            kind: hold.kind,
            held_at: hold.held_at,
            exclusion_revision: hold.exclusion_revision,
            handing_back: hold.handing_back,
        }),
        row_revision: state.row_revision,
        listing_revision: state.listing_revision,
        pending_review_id: state.pending_review_id,
        grouping_locked: state.grouping_locked,
        can_forget: state.can_forget,
    })
}

/// One page of an album's streamable tracks. Unknown albums are 404.
pub async fn album_tracks(
    deps: &LibraryDeps,
    view: &LibraryView,
    album_id: &str,
    query: &PageQuery,
) -> Result<TrackPage, LibraryFailure> {
    let (limit, offset) = page(query.limit, query.offset, 200, 1000)?;
    let album = album_record(deps, album_id).await?;
    let (records, total) = deps.catalog.album_tracks(&album.id, limit, offset).await?;
    Ok(TrackPage {
        items: track_views(deps, view, records).await?,
        total,
        offset,
        limit,
        verified_track_ids: deps.catalog.verified_tracks(&album.id).await?,
    })
}

/// One page of an album's streamable tracks by release-group mbid or
/// local album id, for browse cards that only carry the mbid. Unknown
/// mbids and ids are 404. A local id or alias answers for the album it
/// names now; a group answers with the copy playback opens: one with
/// files, then one a person chose, then the oldest.
pub async fn album_match(
    deps: &LibraryDeps,
    view: &LibraryView,
    mbid: &str,
    query: &PageQuery,
) -> Result<TrackPage, LibraryFailure> {
    let id = if let Some(current) = deps.catalog.current_album(mbid).await? {
        current
    } else {
        deps.catalog
            .get_album_by_release_group(mbid)
            .await?
            .map(|record| record.id)
            .ok_or(LibraryFailure::NotFound)?
    };
    album_tracks(deps, view, &id, query).await
}

/// Other local albums sharing the album's release group. Unknown albums
/// are 404; unidentified or sibling-free albums read as an empty page.
pub async fn album_copies(
    deps: &LibraryDeps,
    view: &LibraryView,
    album_id: &str,
) -> Result<AlbumPage, LibraryFailure> {
    let album = album_record(deps, album_id).await?;
    let records = deps.catalog.album_copies(&album.id).await?;
    let total = records.len() as u64;
    let mut items = marked_albums(deps, view, records).await?;
    attach_copy_hints(deps, &mut items, view.is_admin()).await?;
    Ok(AlbumPage {
        server_plays: None,
        items,
        total,
        next: None,
    })
}

/// The library's unlinked copies of an album by its title and album
/// artist, matched on the folded names the scan stores.
pub async fn unlinked_copies(
    deps: &LibraryDeps,
    query: &UnlinkedCopiesQuery,
) -> Result<UnlinkedCopies, LibraryFailure> {
    let title = fold_text(&query.title);
    let artist = fold_text(&query.artist);
    if title.is_empty() || artist.is_empty() {
        return Err(LibraryFailure::InvalidInput(
            "title and artist must not be blank".to_owned(),
        ));
    }
    let copies = deps.catalog.unlinked_copies(&title, &artist).await?;
    Ok(UnlinkedCopies { copies })
}

/// The artist list's track, rating, and smart-rule bounds, checked.
fn artist_bounds(query: &ArtistQuery, user_id: &str) -> Result<ArtistBounds, LibraryFailure> {
    let rules = match query.rule_group.as_deref() {
        None => None,
        Some(raw) => Some(ArtistRulesFilter {
            user_id: user_id.to_owned(),
            group: ArtistRuleGroup::parse_query(raw).map_err(LibraryFailure::InvalidInput)?,
        }),
    };
    Ok(ArtistBounds {
        min_tracks: check_min_tracks(query.min_tracks)?,
        below: query.tracks_mode == Some(TracksMode::Below),
        rating: rating_bound(query.rating, query.rating_mode, user_id)?,
        rules,
    })
}

/// The artist list's letter index for its scope and filters: by name, else
/// no letters.
pub async fn artist_letters(
    deps: &LibraryDeps,
    view: &LibraryView,
    query: &ArtistQuery,
) -> Result<LetterIndex, LibraryFailure> {
    let user_id = view.user_id();
    let bounds = artist_bounds(query, user_id)?;
    let favorites_of = favorites_of(query.favorites, user_id);
    if artist_sort(query.sort, favorites_of.is_some()) != ArtistSort::Name {
        return Ok(letter_index(Vec::new(), false));
    }
    let counts = deps
        .catalog
        .artist_letters(
            view,
            artist_scope(query.scope),
            clean_q(query.q.as_deref()).as_deref(),
            favorites_of.as_deref(),
            &bounds,
        )
        .await?;
    Ok(letter_index(counts, descending(query.order, false)))
}

/// One page of the view's artists, with the caller's play figures when
/// asked for or sorted by them.
pub async fn list_artists(
    deps: &LibraryDeps,
    view: &LibraryView,
    paging: &ListPageQuery,
    query: &ArtistQuery,
    include_play_stats: bool,
    server_plays_admin: Option<&droppedneedle_auth::Admin>,
) -> Result<ArtistPage, LibraryFailure> {
    let (limit, _) = page(paging.limit, None, 50, 200)?;
    let user_id = view.user_id();
    let q = clean_q(query.q.as_deref());
    let scope = artist_scope(query.scope);
    let favorites_of = favorites_of(query.favorites, user_id);
    let favorites = favorites_of.is_some();
    let sort = artist_sort(query.sort, favorites);
    if sort == ArtistSort::ServerPlays && server_plays_admin.is_none() {
        return Err(LibraryFailure::Forbidden(
            "Server play totals are restricted to administrators.".to_owned(),
        ));
    }
    let descending = descending(query.order, sort == ArtistSort::Favorited);
    // The count sorts' cursors hold the kept counts, the negated count when
    // most come first; the tag turns a cursor from before them into a 400.
    let kept = match sort {
        ArtistSort::AlbumCount | ArtistSort::AppearanceCount => "/kept",
        ArtistSort::Name
        | ArtistSort::DateAdded
        | ArtistSort::Favorited
        | ArtistSort::MyPlays
        | ArtistSort::ServerPlays => "",
    };
    let bounds = artist_bounds(query, user_id)?;
    let rule_tag = bounds
        .rules
        .as_ref()
        .map(|rules| format!("/rg:{}", rules.group.canonical_hash()))
        .unwrap_or_default();
    let order = list_order(
        format!("artists/{scope:?}/{sort:?}/{descending}{kept}{rule_tag}"),
        favorites,
        view,
    );
    let keys = if favorites || bounds.rules.is_some() {
        sql::favorite_artist_keys(sort, descending)
    } else {
        sql::artist_keys(scope, sort, descending)
    };
    let after = start(paging, &order, keys.len(), false)?;
    let (page, album_artist_total, contributor_total) = deps
        .catalog
        .artist_list(
            view,
            scope,
            q.as_deref(),
            favorites_of.as_deref(),
            sort,
            descending,
            limit,
            &after,
            &bounds,
        )
        .await?;
    let ids: Vec<String> = page.items.iter().map(|record| record.id.clone()).collect();
    let favorites = favorites_for(deps, user_id, "artist", &ids).await?;
    let missing = artists_missing_art(deps, &page.items).await?;
    let server_plays = if let Some(admin) = server_plays_admin {
        Some(super::play_totals::artist_totals(deps, admin, ids.clone()).await?)
    } else {
        None
    };
    let play_stats = if include_play_stats || sort == ArtistSort::MyPlays {
        Some(page_play_stats(deps, user_id, "artist", ids).await?)
    } else {
        None
    };
    Ok(ArtistPage {
        items: page
            .items
            .into_iter()
            .map(|record| {
                let favorite = favorites.contains(&record.id);
                let art_missing = missing.contains(&record.id);
                ArtistView::from((record, favorite, art_missing))
            })
            .collect(),
        total: page.total,
        album_artist_total,
        contributor_total,
        next: next_cursor(order, &after, None, page.next),
        play_stats,
        server_plays,
    })
}

/// One catalog artist, answered for the artist the id names now. Unknown
/// ids are 404.
pub async fn get_artist(
    deps: &LibraryDeps,
    view: &LibraryView,
    id: &str,
) -> Result<ArtistView, LibraryFailure> {
    let record = artist_record(deps, view, id).await?;
    let favorites = favorites_for(
        deps,
        view.user_id(),
        "artist",
        std::slice::from_ref(&record.id),
    )
    .await?;
    let favorite = favorites.contains(&record.id);
    let art_missing = artists_missing_art(deps, std::slice::from_ref(&record))
        .await?
        .contains(&record.id);
    Ok(ArtistView::from((record, favorite, art_missing)))
}

/// One page of albums led by the artist. Unknown artists are 404.
pub async fn artist_albums(
    deps: &LibraryDeps,
    view: &LibraryView,
    artist_id: &str,
    query: &CursorQuery,
) -> Result<AlbumPage, LibraryFailure> {
    let (limit, _) = page(query.limit, None, 200, 1000)?;
    let order = "artist-albums".to_owned();
    let after = start_after(
        query.after.as_deref(),
        &order,
        sql::title_keys().len(),
        false,
    )?;
    let artist_id = resolve_artist_id(deps, artist_id).await?;
    let page = deps
        .catalog
        .led_albums(view, &artist_id, limit, &after)
        .await?;
    album_page(deps, view, order, &after, page).await
}

/// One page of albums where the artist appears without leading.
/// Unknown artists are 404.
pub async fn artist_appearances(
    deps: &LibraryDeps,
    view: &LibraryView,
    artist_id: &str,
    query: &CursorQuery,
) -> Result<AlbumPage, LibraryFailure> {
    let (limit, _) = page(query.limit, None, 200, 1000)?;
    let order = "appearances".to_owned();
    let after = start_after(
        query.after.as_deref(),
        &order,
        sql::title_keys().len(),
        false,
    )?;
    let artist_id = resolve_artist_id(deps, artist_id).await?;
    let page = deps
        .catalog
        .artist_appearances(view, &artist_id, limit, &after)
        .await?;
    album_page(deps, view, order, &after, page).await
}

/// Cached missing release groups for one library artist, read strictly from
/// local SQLite without contacting MusicBrainz or recording a want.
/// Unknown artists are 404; unlinked or uncached artists return `listed: false`
/// with empty `missing`. Every returned release group passes
/// [`crate::discover::listening::gate::may_offer`].
pub async fn artist_gap(
    deps: &LibraryDeps,
    artist_id: &str,
    query: &ArtistGapQuery,
) -> Result<ArtistGapResponse, LibraryFailure> {
    use crate::discover::listening::{AlbumFacts, AlbumRow, gate};

    let limit = u64::try_from(query.limit.unwrap_or(6).clamp(1, 12)).unwrap_or(6);
    // Only its identity is read here, never its counts.
    let current = resolve_artist_id(deps, artist_id).await?;
    let artist = deps
        .catalog
        .artist_identity(&current)
        .await?
        .ok_or(LibraryFailure::NotFound)?;
    let Some(mbid) = artist
        .artist_mbid
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(ArtistGapResponse {
            artist_id: artist.id,
            artist_mbid: None,
            listed: false,
            missing: Vec::new(),
        });
    };
    // Fetch headroom so filtering out singles, live sets, compilations and
    // other artists' releases through `gate::may_offer` still fills `limit`.
    let fetch_limit = limit.saturating_mul(16).max(128);
    let listing = deps.catalog.artist_gap_albums(mbid, fetch_limit).await?;
    let parse_list = |text: &str| serde_json::from_str::<Vec<String>>(text).ok();
    let cap = usize::try_from(limit).unwrap_or(6);
    let kept: Vec<_> = listing
        .rows
        .into_iter()
        .filter(|row| {
            let album = AlbumRow {
                release_group_mbid: row.release_group_mbid.clone(),
                title: row.title.clone(),
                artist_name: row.artist_name.clone(),
                artist_mbid: Some(mbid.to_owned()),
                facts: AlbumFacts {
                    primary_type: row.primary_type.clone(),
                    secondary_types: parse_list(&row.secondary_types),
                    first_release_date: row.first_release_date.clone(),
                    listeners: row.listeners,
                    credited_artist_mbids: row
                        .credited_artist_mbids
                        .as_deref()
                        .and_then(parse_list),
                },
            };
            gate::may_offer(&album, mbid)
        })
        .take(cap)
        .collect();
    let without_art = albums_without_art(
        deps,
        kept.iter().map(|row| {
            (
                row.release_group_mbid.as_str(),
                false,
                Some(row.release_group_mbid.as_str()),
            )
        }),
    )
    .await?;
    let missing = kept
        .into_iter()
        .map(|row| {
            let year = row
                .first_release_date
                .as_deref()
                .and_then(|date| date.get(..4))
                .and_then(|prefix| prefix.parse::<i64>().ok());
            let art_missing = without_art.contains(&row.release_group_mbid);
            let cover_url = (!art_missing).then(|| {
                format!(
                    "/api/v3/covers/release-group/{}?size=250",
                    row.release_group_mbid.to_ascii_lowercase()
                )
            });
            ArtistGapAlbum {
                release_group_mbid: row.release_group_mbid,
                title: row.title,
                artist_name: row.artist_name,
                primary_type: row.primary_type,
                first_release_date: row.first_release_date,
                year,
                cover_url,
                art_missing,
                requested: row.requested,
                place: LibraryPlace::NotHeld,
            }
        })
        .collect();
    Ok(ArtistGapResponse {
        artist_id: artist.id,
        artist_mbid: Some(mbid.to_owned()),
        listed: listing.listed,
        missing,
    })
}

/// The track list's filter, checked.
fn track_filter(
    query: &TrackQuery,
    user_id: &str,
    now_ms: i64,
    sound_enabled: bool,
) -> Result<TrackFilter, LibraryFailure> {
    let rules = match query.rule_group.as_deref() {
        None => None,
        Some(raw) => Some(TrackRulesFilter {
            user_id: user_id.to_owned(),
            group: TrackRuleGroup::parse_query(raw).map_err(LibraryFailure::InvalidInput)?,
            now_ms,
            sound_enabled,
        }),
    };
    Ok(TrackFilter {
        q: clean_q(query.q.as_deref()),
        album_id: query.album_id.clone(),
        artist_id: query.artist_id.clone(),
        genre: clean_q(query.genre.as_deref()),
        formats: clean_formats(query.formats.as_deref(), None),
        without_formats: query.format_mode == Some(FormatMode::Without),
        lossless: query.lossless,
        rating: rating_bound(query.rating, query.rating_mode, user_id)?,
        favorites_of: favorites_of(query.favorites, user_id),
        rules,
    })
}

/// The track list's letter index for its filters and sort: by title,
/// artist or album, else no letters.
pub async fn track_letters(
    deps: &LibraryDeps,
    view: &LibraryView,
    query: &TrackQuery,
) -> Result<LetterIndex, LibraryFailure> {
    let filter = track_filter(
        query,
        view.user_id(),
        deps.clock.now_ms(),
        deps.sound_analysis_enabled(),
    )?;
    let sort = track_sort(query.sort, filter.favorites_of.is_some());
    if !matches!(
        sort,
        TrackSort::Title | TrackSort::Artist | TrackSort::Album
    ) {
        return Ok(letter_index(Vec::new(), false));
    }
    let counts = deps.catalog.track_letters(view, &filter, sort).await?;
    Ok(letter_index(counts, descending(query.order, false)))
}

/// One page of the view's streamable tracks.
pub async fn list_tracks(
    deps: &LibraryDeps,
    view: &LibraryView,
    paging: &ListPageQuery,
    query: &TrackQuery,
    include_play_stats: bool,
    server_plays_admin: Option<&droppedneedle_auth::Admin>,
) -> Result<TrackListPage, LibraryFailure> {
    let (limit, _) = page(paging.limit, None, 50, 500)?;
    let user_id = view.user_id();
    let now_ms = deps.clock.now_ms();
    let mut filter = track_filter(query, user_id, now_ms, deps.sound_analysis_enabled())?;
    let favorites = filter.favorites_of.is_some();
    let sort = track_sort(query.sort, favorites);
    if sort == TrackSort::ServerPlays && server_plays_admin.is_none() {
        return Err(LibraryFailure::Forbidden(
            "Server play totals are restricted to administrators.".to_owned(),
        ));
    }
    let descending = descending(query.order, sort == TrackSort::Favorited);
    let rule_tag = filter
        .rules
        .as_ref()
        .map(|rules| format!("/rg:{}", rules.group.canonical_hash()))
        .unwrap_or_default();
    let order = list_order(
        format!("tracks/{sort:?}/{descending}{rule_tag}"),
        favorites,
        view,
    );
    let uses_clock = filter.rules.as_ref().is_some_and(|r| r.group.uses_clock());
    let (after, snapshot_at, pinned_at) = start_with_clock(
        paging,
        &order,
        sql::track_keys(sort, descending).len(),
        sort == TrackSort::Random,
        uses_clock,
        now_ms,
    )?;
    if let Some(rules) = &mut filter.rules {
        rules.now_ms = snapshot_at;
    }
    let page = deps
        .catalog
        .list_tracks(view, &filter, sort, descending, limit, &after)
        .await?;
    let ids: Vec<String> = page.items.iter().map(|record| record.id.clone()).collect();
    let server_plays = if let Some(admin) = server_plays_admin {
        Some(super::play_totals::track_totals(deps, admin, ids.clone()).await?)
    } else {
        None
    };
    let play_stats = if include_play_stats {
        Some(page_play_stats(deps, user_id, "track", ids).await?)
    } else {
        None
    };
    Ok(TrackListPage {
        server_plays,
        play_stats,
        items: track_views_for(deps, view, page.items, true).await?,
        total: page.total,
        next: next_cursor(order, &after, pinned_at, page.next),
    })
}

/// One page of streamable tracks matching an already-parsed [`TrackRuleGroup`],
/// used directly by saved smart playlists without re-serializing JSON.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn list_smart_tracks(
    deps: &LibraryDeps,
    view: &LibraryView,
    rule_group: &TrackRuleGroup,
    now_ms: i64,
    sort: SmartSort,
    descending: bool,
    limit: u64,
    after: Option<String>,
    seed: Option<u32>,
) -> Result<TrackListPage, LibraryFailure> {
    let filter = TrackFilter {
        rules: Some(TrackRulesFilter {
            user_id: view.user_id().to_owned(),
            group: rule_group.clone(),
            now_ms,
            sound_enabled: deps.sound_analysis_enabled(),
        }),
        ..Default::default()
    };
    let paging = ListPageQuery {
        limit: Some(limit as i64),
        after,
        seed,
        ..Default::default()
    };
    let (order, after) = smart_page_start(&paging, sort, descending, &rule_group.canonical_hash())?;
    let page = deps
        .catalog
        .list_rule_tracks(view, &filter, sort, descending, limit, &after)
        .await?;
    Ok(TrackListPage {
        server_plays: None,
        play_stats: None,
        items: track_views_for(deps, view, page.items, true).await?,
        total: page.total,
        next: next_cursor(order, &after, None, page.next),
    })
}

/// The caller's library totals, favorite counts, lossless track count and
/// play count, then the server's review queue, unidentified albums and last
/// finished scan, which are work on the one set of files.
pub async fn stats(deps: &LibraryDeps, view: &LibraryView) -> Result<StatsView, LibraryFailure> {
    let (record, (albums, artists, tracks)) = deps.catalog.stats_and_favorites(view).await?;
    let extras = deps.catalog.stats_extras().await?;
    let your_plays = deps.catalog.user_play_count(view.user_id()).await?;
    let lossless_tracks = record
        .format_breakdown
        .iter()
        .filter(|(fmt, _)| LOSSLESS_FORMATS.contains(&fmt.to_ascii_lowercase().as_str()))
        .map(|(_, count)| *count)
        .sum();
    Ok(StatsView {
        total_albums: record.total_albums,
        total_artists: record.total_artists,
        total_tracks: record.total_tracks,
        total_size_bytes: record.total_size_bytes,
        format_breakdown: record.format_breakdown,
        lossless_tracks,
        your_plays,
        favorite_albums: albums,
        favorite_artists: artists,
        favorite_tracks: tracks,
        review_count: extras.review_count,
        guess_count: extras.guess_count,
        not_found_count: extras.not_found_count,
        looks_wrong_count: extras.looks_wrong_count,
        check_count: extras.check_count,
        local_only_count: extras.local_only_count,
        last_scan_at: extras.last_scan_at,
    })
}

/// Newest albums first, capped.
pub async fn recently_added(
    deps: &LibraryDeps,
    view: &LibraryView,
    query: &RecentQuery,
) -> Result<AlbumPage, LibraryFailure> {
    let (limit, _) = page(query.limit, None, 20, 50)?;
    let items = deps.catalog.recently_added(view, limit).await?;
    let page = KeyedPage {
        total: items.len() as u64,
        items,
        next: None,
    };
    album_page(deps, view, String::new(), &After::default(), page).await
}

/// How many albums each primary format has, over the view's album list.
pub async fn album_format_counts(
    deps: &LibraryDeps,
    view: &LibraryView,
) -> Result<AlbumFormatCounts, LibraryFailure> {
    let counts = deps.catalog.album_format_counts(view).await?;
    Ok(AlbumFormatCounts {
        items: counts
            .into_iter()
            .map(|(format, album_count)| AlbumFormatCount {
                format,
                album_count,
            })
            .collect(),
    })
}

/// The view's genres by descending track count, name tiebreak.
pub async fn genres(
    deps: &LibraryDeps,
    view: &LibraryView,
) -> Result<GenresResponse, LibraryFailure> {
    let records = deps.catalog.genres(view).await?;
    Ok(GenresResponse {
        items: records
            .into_iter()
            .map(|record| GenreView {
                name: record.name,
                track_count: record.track_count,
                album_count: record.album_count,
            })
            .collect(),
    })
}

/// Decade shelves, oldest first. Only decades the shelf filter accepts
/// are listed, so a `0` year tag never shows a card that opens empty.
pub async fn decades(
    deps: &LibraryDeps,
    view: &LibraryView,
) -> Result<DecadesResponse, LibraryFailure> {
    let records = deps.catalog.decades(view).await?;
    Ok(DecadesResponse {
        items: records
            .iter()
            .filter(|record| check_decade(Some(record.decade)).is_ok())
            .map(|record| DecadeShelf {
                decade: record.decade,
                label: format!("{}s", record.decade),
                album_count: record.album_count,
                cover_album_id: record.cover_album_id.clone(),
            })
            .collect(),
    })
}

/// Deal up to `limit` distinct picks across shuffled import-order windows,
/// random Surprise, and optional Same era, reading the chosen rows once.
pub(crate) async fn deal_suggestions(
    catalog: &super::store::LocalCatalog,
    view: &LibraryView,
    limit: u64,
    decade: Option<i64>,
) -> Result<Vec<(TrackRecord, SuggestionReason)>, StoreError> {
    use crate::discover::queue::select::Shuffler;
    use SuggestionReason::{Recent, Rediscover, SameEra, Surprise};

    let mut raw = catalog.suggestion_pools(view, limit, decade).await?;
    let mut shuffler = Shuffler::random();
    shuffler.shuffle(&mut raw[0]);
    shuffler.shuffle(&mut raw[1]);
    let mut iters = raw.map(Vec::into_iter);
    let reasons = [Recent, Rediscover, Surprise, SameEra];
    let (mut seen, mut chosen, target) = (HashSet::new(), Vec::new(), limit as usize);
    for _ in 0..target {
        for (reason, iter) in reasons.into_iter().zip(&mut iters) {
            if chosen.len() < target
                && let Some(id) = iter.find(|id| seen.insert(id.clone()))
            {
                chosen.push((id, reason));
            }
        }
    }
    let ids: Vec<String> = chosen.iter().map(|(id, _)| id.clone()).collect();
    let mut by_id = catalog.tracks_for_ids(&ids).await?;
    Ok(chosen
        .into_iter()
        .filter_map(|(id, r)| by_id.remove(&id).map(|t| (t, r)))
        .collect())
}

/// Maximum acoustic `by_ear` picks prepended to Crate suggestions.
const BY_EAR_SUGGESTIONS: usize = 3;

/// Acoustically close tracks from the caller's own sound index for Crate
/// `by_ear` suggestions. Degrades cleanly to empty when sound analysis is off,
/// the seed is unanalysed, or the sound index is unavailable.
async fn by_ear_suggestions(
    deps: &LibraryDeps,
    view: &LibraryView,
    seed_track_id: &str,
    cap: usize,
) -> Vec<(TrackRecord, SuggestionReason)> {
    let seed = seed_track_id.trim();
    if seed.is_empty() || cap == 0 || !deps.sound_analysis_enabled() {
        return Vec::new();
    }
    let user_id = view.user_id();
    let now_ms = deps.clock.now_ms();
    let skips =
        match crate::discover::skips::SkipProfile::load(deps.catalog.db(), user_id, now_ms).await {
            Ok(skips) => skips,
            Err(error) => {
                tracing::warn!(%error, "by_ear suggestions skipped: skip profile read failed");
                return Vec::new();
            }
        };
    let scope = if view.kind() == super::models::LibraryViewKind::Server {
        droppedneedle_library::sound::SoundViewScope::Server
    } else {
        droppedneedle_library::sound::SoundViewScope::Mine
    };
    let seed_owned = seed.to_owned();
    let want = cap.min(BY_EAR_SUGGESTIONS);
    let picked_ids = match deps
        .sound
        .query_index_for_user(user_id, scope, move |index, allow| {
            let Some(seed_track) = index.track(&seed_owned) else {
                return Vec::new();
            };
            let seed_album_idx = seed_track.album_idx;
            index
                .similar_in(&seed_owned, allow, want, &|track| {
                    track.album_idx == seed_album_idx || skips.is_rested(&track.track_id)
                })
                .unwrap_or_default()
                .into_iter()
                .map(|hit| hit.track_id)
                .collect::<Vec<String>>()
        })
        .await
    {
        Ok(Some(ids)) => ids,
        Ok(None) => return Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "by_ear suggestions skipped: sound search failed");
            return Vec::new();
        }
    };
    if picked_ids.is_empty() {
        return Vec::new();
    }
    let mut by_id = match deps.catalog.tracks_for_ids(&picked_ids).await {
        Ok(by_id) => by_id,
        Err(error) => {
            tracing::warn!(%error, "by_ear suggestions skipped: track hydration failed");
            return Vec::new();
        }
    };
    picked_ids
        .into_iter()
        .filter_map(|id| by_id.remove(&id).map(|t| (t, SuggestionReason::ByEar)))
        .collect()
}

/// Reason-tagged track suggestions, pools interleaved.
pub async fn suggestions(
    deps: &LibraryDeps,
    view: &LibraryView,
    query: &SuggestionsQuery,
) -> Result<SuggestionsResponse, LibraryFailure> {
    let (limit, _) = page(query.limit, None, 12, 40)?;
    let decade = check_decade(query.decade)?;
    let target = limit as usize;
    let mut picked = match query.seed_track_id.as_deref() {
        Some(seed_id) => by_ear_suggestions(deps, view, seed_id, target).await,
        None => Vec::new(),
    };
    let mut seen: HashSet<String> = picked.iter().map(|(t, _)| t.id.clone()).collect();
    if let Some(seed_id) = query.seed_track_id.as_deref().map(str::trim)
        && !seed_id.is_empty()
    {
        seen.insert(seed_id.to_owned());
    }
    if picked.len() < target {
        let rest = deal_suggestions(&deps.catalog, view, limit, decade).await?;
        for (track, reason) in rest {
            if picked.len() >= target {
                break;
            }
            if seen.insert(track.id.clone()) {
                picked.push((track, reason));
            }
        }
    }
    let (records, reasons): (Vec<_>, Vec<_>) = picked.into_iter().unzip();
    let missing = track_albums_missing_art(deps, &records).await?;
    let items = records.into_iter().zip(reasons).map(|(r, reason)| {
        let miss = missing.contains(&r.album_id);
        SuggestionTrack::from((r, reason, miss))
    });
    Ok(SuggestionsResponse {
        items: items.collect(),
    })
}

/// Stored lyrics for one track. Unknown tracks, unstreamable tracks, and
/// tracks without stored lyrics are all 404.
pub async fn lyrics(deps: &LibraryDeps, track_id: &str) -> Result<LyricsView, LibraryFailure> {
    let track = deps
        .catalog
        .get_track(track_id)
        .await?
        .ok_or(LibraryFailure::NotFound)?;
    let doc = deps
        .lyrics
        .get(&track.id)
        .await?
        .ok_or(LibraryFailure::NotFound)?;
    let main = &doc.main;
    Ok(LyricsView {
        text: main
            .lines()
            .iter()
            .map(|line| line.text())
            .collect::<Vec<_>>()
            .join("\n"),
        is_synced: main.synced(),
        lines: main
            .lines()
            .iter()
            .map(|line| LyricLine {
                text: line.text().to_owned(),
                start_seconds: line.start_ms().map(|ms| ms as f64 / 1000.0),
            })
            .collect(),
    })
}

/// Most album ids one membership check accepts.
const MEMBERSHIP_MAX_IDS: usize = 500;

/// Most positions one track resolution answers.
const RESOLVE_MAX_ITEMS: usize = 200;

/// Which asked album ids the library holds and which have an open request.
/// Ids are trimmed, lowercased and de-duplicated before the cap applies.
pub async fn membership(
    deps: &LibraryDeps,
    view: &LibraryView,
    request: &LibraryMembershipRequest,
) -> Result<LibraryMembershipResponse, LibraryFailure> {
    let mut seen = HashSet::new();
    let ids: Vec<String> = request
        .album_ids
        .iter()
        .map(|id| id.trim().to_lowercase())
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .collect();
    if ids.len() > MEMBERSHIP_MAX_IDS {
        return Err(LibraryFailure::InvalidInput(format!(
            "Library membership accepts at most {MEMBERSHIP_MAX_IDS} album ids."
        )));
    }
    if ids.is_empty() {
        return Ok(LibraryMembershipResponse {
            owned_ids: Vec::new(),
            places: Vec::new(),
            requested_ids: Vec::new(),
            held_tracks: Vec::new(),
        });
    }
    let asked: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let keep = |found: HashSet<String>| {
        let mut kept: Vec<String> = found
            .into_iter()
            .filter(|id| asked.contains(id.as_str()))
            .collect();
        kept.sort();
        kept
    };
    let owned = deps.catalog.owned_albums(&ids).await?;
    let requested = deps.catalog.requested_albums(&ids).await?;
    let owners = deps.catalog.group_owners(&ids).await?;
    let owned_ids = keep(owned);
    let places = owned_places(deps, view, &owned_ids, &owners).await?;
    Ok(LibraryMembershipResponse {
        owned_ids,
        places,
        requested_ids: keep(requested),
        held_tracks: held_tracks(deps, owners).await?,
    })
}

/// What the library holds of each release group (lowercase) among `owners`,
/// over every album that owns it, as [`group_tracks`] adds them.
async fn held_tracks(
    deps: &LibraryDeps,
    owners: Vec<(String, String)>,
) -> Result<Vec<HeldTracks>, LibraryFailure> {
    let mut albums: Vec<String> = owners.iter().map(|(album, _)| album.clone()).collect();
    albums.sort_unstable();
    albums.dedup();
    let tracks = edition_tracks::album_tracks(&deps.catalog, &deps.releases, &albums).await?;
    let mut by_group: HashMap<String, Vec<AlbumTracks>> = HashMap::new();
    for (album, group) in owners {
        if let Some(album) = tracks.get(&album) {
            by_group.entry(group).or_default().push(*album);
        }
    }
    let mut held: Vec<HeldTracks> = by_group
        .into_iter()
        .filter_map(|(id, owners)| {
            let tracks = group_tracks(&owners)?;
            Some(HeldTracks {
                id,
                held: tracks.held,
                expected: tracks.expected,
            })
        })
        .collect();
    held.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(held)
}

/// Lossless containers/codecs by canonical label.
pub(crate) const LOSSLESS_FORMATS: [&str; 5] = ["flac", "alac", "wav", "ape", "wv"];

/// MP4-family containers: lossless only with bit-depth evidence (ALAC),
/// otherwise lossy AAC on the bitrate bands.
const MP4_FORMATS: [&str; 3] = ["m4a", "mp4", "mov"];

/// Quality tier of one file, the same reading the acquisition side uses:
/// lossless containers, then lossy bitrate bands whatever the codec.
pub fn tier_for(format: &str, bit_rate_kbps: Option<i64>, bit_depth: Option<i64>) -> &'static str {
    let format = format.trim().trim_start_matches('.').to_lowercase();
    if LOSSLESS_FORMATS.contains(&format.as_str())
        || (MP4_FORMATS.contains(&format.as_str()) && bit_depth.is_some())
    {
        return "lossless";
    }
    match bit_rate_kbps.unwrap_or(0) {
        rate if rate >= 320 => "mp3_320",
        rate if rate >= 256 => "mp3_256",
        rate if rate >= 192 => "mp3_192",
        _ => "low",
    }
}

/// True when upgrades are on and `tier` ranks below a known cutoff tier.
fn below_cutoff(tier: &str, policy: &UpgradePolicy) -> bool {
    let Some(cutoff) = policy.quality_cutoff.as_deref() else {
        return false;
    };
    let rank = |label: &str| droppedneedle_kernel::runtime_config::sections::tier_rank(label);
    policy.upgrade_allowed
        && rank(cutoff).is_some_and(|cutoff_rank| rank(tier).unwrap_or(0) < cutoff_rank)
}

/// What the library holds for one album: by local id or alias, else the
/// `Pick::Shown` leader copy holding the MusicBrainz release group (or
/// release). Each track carries its quality tier and whether it sits below
/// the upgrade cutoff. An album the library lacks answers `in_library: false`.
pub async fn album_status(
    deps: &LibraryDeps,
    view: &LibraryView,
    identifier: &str,
) -> Result<LibraryAlbumStatus, LibraryFailure> {
    let identifier = identifier.trim();
    if identifier.is_empty() {
        return Err(LibraryFailure::InvalidInput(
            "album id must not be blank".to_owned(),
        ));
    }
    let album_ids = deps.catalog.status_albums(identifier).await?;
    // `status_albums` places the `Pick::Shown` leader copy first; load only
    // the first copy that still holds indexed tracks so sibling copies never
    // inflate `track_count` or bleed `below_cutoff` into the shown copy.
    let mut album_id = album_ids.first().cloned();
    let mut records = Vec::new();
    for id in &album_ids {
        let copy_tracks = deps
            .catalog
            .album_tracks_batch(std::slice::from_ref(id))
            .await?;
        if !copy_tracks.is_empty() {
            album_id = Some(id.clone());
            records = copy_tracks;
            break;
        }
    }
    let policy = UpgradePolicy::read(&deps.upgrade_policy);
    let tracks: Vec<LibraryStatusTrack> = track_views(deps, view, records)
        .await?
        .into_iter()
        .map(|track| {
            let tier = tier_for(&track.format, track.bit_rate, track.bit_depth);
            LibraryStatusTrack {
                current_tier: tier.to_owned(),
                below_cutoff: below_cutoff(tier, &policy),
                track,
            }
        })
        .collect();
    Ok(LibraryAlbumStatus {
        in_library: !tracks.is_empty(),
        place: nearest(tracks.iter().map(|status| status.track.place)),
        album_id,
        track_count: tracks.len() as u64,
        tracks,
    })
}

/// Resolve track positions (album id, disc, track) to playable local
/// files, for lists like an artist's top songs. Positions without an album
/// or track number, albums the library lacks, and MusicBrainz ids several
/// local albums hold all answer unresolved. Two lookups serve the whole
/// batch whatever its size.
pub async fn resolve_tracks(
    deps: &LibraryDeps,
    request: &ResolveTracksRequest,
) -> Result<ResolveTracksResponse, LibraryFailure> {
    let asked = &request.items[..request.items.len().min(RESOLVE_MAX_ITEMS)];
    let mut items: Vec<ResolvedTrack> = asked
        .iter()
        .map(|item| ResolvedTrack {
            release_group_mbid: item.release_group_mbid.clone(),
            disc_number: item.disc_number,
            track_number: item.track_number,
            source: None,
            track_source_id: None,
            stream_url: None,
            format: None,
            duration: None,
        })
        .collect();
    let identifiers: Vec<String> = asked
        .iter()
        .filter(|item| item.track_number.is_some())
        .filter_map(|item| item.release_group_mbid.clone())
        .filter(|id| !id.trim().is_empty())
        .collect();
    if identifiers.is_empty() {
        return Ok(ResolveTracksResponse { items });
    }
    let canonical = deps.catalog.resolve_albums(&identifiers).await?;
    let mut album_ids: Vec<String> = canonical.values().cloned().collect();
    album_ids.sort();
    album_ids.dedup();
    if album_ids.is_empty() {
        return Ok(ResolveTracksResponse { items });
    }
    let tracks = deps.catalog.album_tracks_batch(&album_ids).await?;
    // First file wins per position: albums sort by disc, track, then id.
    let mut by_position: std::collections::HashMap<(&str, i64, i64), &TrackRecord> =
        std::collections::HashMap::new();
    for track in &tracks {
        by_position
            .entry((
                track.album_id.as_str(),
                track.disc_number,
                track.track_number,
            ))
            .or_insert(track);
    }
    for (item, answer) in asked.iter().zip(items.iter_mut()) {
        let (Some(identifier), Some(track_number)) =
            (item.release_group_mbid.as_ref(), item.track_number)
        else {
            continue;
        };
        let Some(album_id) = canonical.get(identifier) else {
            continue;
        };
        let disc = item.disc_number.unwrap_or(1);
        if let Some(track) = by_position.get(&(album_id.as_str(), disc, track_number)) {
            answer.source = Some("local".to_owned());
            answer.track_source_id = Some(track.id.clone());
            answer.stream_url = Some(format!("/api/v3/stream/local/{}", track.id));
            answer.format = Some(track.format.clone());
            answer.duration = track.duration_seconds;
        }
    }
    Ok(ResolveTracksResponse { items })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_follow_the_acquisition_bands() {
        assert_eq!(tier_for("FLAC", None, None), "lossless");
        assert_eq!(tier_for("m4a", Some(256), Some(16)), "lossless");
        assert_eq!(tier_for("m4a", Some(256), None), "mp3_256");
        assert_eq!(tier_for("mp3", Some(320), None), "mp3_320");
        assert_eq!(tier_for("opus", Some(192), None), "mp3_192");
        assert_eq!(tier_for("mp3", None, None), "low");
        let on = UpgradePolicy {
            quality_cutoff: Some("lossless".to_owned()),
            upgrade_allowed: true,
        };
        assert!(below_cutoff("mp3_320", &on));
        assert!(!below_cutoff("lossless", &on));
        let off = UpgradePolicy {
            upgrade_allowed: false,
            ..on.clone()
        };
        assert!(!below_cutoff("low", &off));
        let unknown = UpgradePolicy {
            quality_cutoff: Some("bogus".to_owned()),
            ..on
        };
        assert!(!below_cutoff("low", &unknown));
    }

    /// List inputs: the limit's cap and the offset's floor, and the format
    /// list cleaned, lowercased and deduplicated, winning over the one
    /// format.
    #[test]
    fn list_inputs_clean_and_cap() {
        assert_eq!(page(None, None, 50, 200), Ok((50, 0)));
        assert_eq!(
            page(Some(0), None, 50, 200),
            Err(LibraryFailure::InvalidInput(
                "limit must be 1-200".to_owned()
            ))
        );
        assert_eq!(
            page(Some(201), None, 50, 200),
            Err(LibraryFailure::InvalidInput(
                "limit must be 1-200".to_owned()
            ))
        );
        assert_eq!(
            page(None, Some(-1), 50, 200),
            Err(LibraryFailure::InvalidInput(
                "offset must be 0 or more".to_owned()
            ))
        );

        assert_eq!(clean_formats(None, None), Vec::<String>::new());
        assert_eq!(clean_formats(None, Some("  ")), Vec::<String>::new());
        assert_eq!(clean_formats(None, Some("  FLAC ")), ["flac"]);
        assert_eq!(
            clean_formats(Some("mp3, FLAC,,mp3"), Some("ogg")),
            ["flac", "mp3"],
            "the list wins over the one format, deduplicated"
        );
        assert_eq!(check_min_tracks(Some(1)).ok(), Some(None));
        assert!(check_min_tracks(Some(0)).is_err());
    }
}

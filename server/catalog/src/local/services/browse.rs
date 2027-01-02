//! Album and artist library browsing, detail, letter-index, copy, and gap
//! services.

use droppedneedle_kernel::db::fold_text;

use crate::local::LibraryDeps;
use crate::local::models::{
    AlbumDetailView, AlbumPage, AlbumQuery, ArtistGapAlbum, ArtistGapQuery, ArtistGapResponse,
    ArtistPage, ArtistQuery, ArtistView, CursorQuery, FormatMode, LetterIndex, LibraryPlace,
    ListPageQuery, ManagementHoldView, PageQuery, TrackPage, TracksMode, UnlinkedCopies,
    UnlinkedCopiesQuery,
};
use crate::local::rules::{AlbumRuleGroup, ArtistRuleGroup};
use crate::local::sql;
use crate::local::stores::{
    AlbumFilter, AlbumRulesFilter, AlbumSort, ArtistBounds, ArtistRulesFilter, ArtistSort,
};
use crate::local::view::LibraryView;
use crate::local::view::marks::marked_albums;

use super::views::{
    LibraryFailure, album_page, album_record, album_sort, albums_without_art, artist_record,
    artist_scope, artist_sort, artists_missing_art, attach_copy_hints, check_decade,
    check_min_tracks, check_year_range, clean_formats, clean_q, descending, favorites_for,
    favorites_of, letter_index, list_order, next_cursor, page, page_play_stats, rating_bound,
    resolve_artist_id, start, start_after, track_views,
};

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
        page.server_plays = Some(crate::local::play_totals::album_totals(deps, admin, ids).await?);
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
/// mbids and ids are `None`: asking whether the library holds an album is
/// no fault. A local id or alias answers for the album it names now; a
/// group answers with the copy playback opens: one with files, then one a
/// person chose, then the oldest.
pub async fn album_match(
    deps: &LibraryDeps,
    view: &LibraryView,
    mbid: &str,
    query: &PageQuery,
) -> Result<Option<TrackPage>, LibraryFailure> {
    let id = if let Some(current) = deps.catalog.current_album(mbid).await? {
        current
    } else if let Some(record) = deps.catalog.get_album_by_release_group(mbid).await? {
        record.id
    } else {
        return Ok(None);
    };
    album_tracks(deps, view, &id, query).await.map(Some)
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
        Some(crate::local::play_totals::artist_totals(deps, admin, ids.clone()).await?)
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
/// ids are `None`.
pub async fn get_artist(
    deps: &LibraryDeps,
    view: &LibraryView,
    id: &str,
) -> Result<Option<ArtistView>, LibraryFailure> {
    let Some(record) = artist_record(deps, view, id).await? else {
        return Ok(None);
    };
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
    Ok(Some(ArtistView::from((record, favorite, art_missing))))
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

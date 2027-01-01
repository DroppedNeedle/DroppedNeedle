//! An admin's changes to people's libraries: an account's library setting,
//! adding albums to someone's library, and where one album stands for
//! every account (the "Add to someone's library" picker).
//!
//! The routes sit under `/api/v3/admin/users`, which no API key may call
//! (`droppedneedle_auth::session::scope`). Every write goes through
//! `droppedneedle_library::holdings` on the writer lane; a switch from the
//! whole library to an own one sets the account's columns through the
//! auth crate's setter and starts the library in the same transaction,
//! from ids listed by one read before it. Each person whose library an
//! admin changed hears `library_changed`.

pub(crate) mod sql;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::sqlite::{Users, WriteError};
use droppedneedle_auth::{Admin, LibraryMode, LibrarySetting, Principal, User};
use droppedneedle_kernel::db::{CancelFlag, ChunkedError, Lane};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::events::{LibraryChangeReason, LibraryChanged, UserNotice, new_event_id};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_library::holdings;
use rusqlite::params;

use super::LibraryDeps;
use super::models::{
    AccountLibrary, AccountLibraryUpdate, AdminLibraryAdd, AdminLibraryAddFromView,
    AdminLibraryAddResponse, AdminLibraryBulkAddResponse, AlbumPeopleResponse, AlbumPerson,
    AlbumQuery, AlbumSelectionFilter, LibraryPlace, LibraryViewKind, MAX_LIBRARY_ALBUMS,
    MAX_LIBRARY_EXCLUDE_ALBUMS, MAX_LIBRARY_PEOPLE, MyLibraryAddFromView, MyLibraryBulkAddResponse,
    PersonAlbumPlace,
};
use super::rules::albums::list::list_matching_album_ids_on_conn;
use super::services::{LibraryFailure, album_filter};
use super::stores::StoreError;
use super::view::{LibraryView, Seen};

/// Set one account's library setting: which albums its library shows and
/// whether its adds wait for an admin. A switch from the whole library to
/// an own one starts it with the albums the person's requests brought and
/// those of songs in their own playlists (as asks while their adds wait).
/// The person hears `library_changed`.
#[utoipa::path(
    put,
    tag = "users",
    path = "/api/v3/admin/users/{id}/library",
    params(("id" = String, Path, description = "User id")),
    request_body = AccountLibraryUpdate,
    responses(
        (status = 200, description = "The setting as stored", body = AccountLibrary),
        (status = 404, description = "No such user (NOT_FOUND)"),
    )
)]
pub async fn set_account_library(
    State(deps): State<LibraryDeps>,
    admin: Admin,
    Path(user_id): Path<String>,
    ValidJson(body): ValidJson<AccountLibraryUpdate>,
) -> Result<Json<AccountLibrary>, ApiError> {
    set_library(&deps, &admin, &user_id, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Add albums the server holds to people's libraries: 1-100 album ids for
/// 1-50 accounts, in one write (50 x 100 measured about 21 ms). Over any
/// state and never waiting for approval: it brings back a person's own
/// removal, which they can undo with Remove. A whole library gains a row
/// too, kept for a later switch to an own one. Unknown accounts are left
/// out; an album the server holds no music of answers `not_held`. Each
/// person hears `library_changed`.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/admin/users/library/albums",
    request_body = AdminLibraryAdd,
    responses(
        (status = 200, description = "Where each album stands now", body = AdminLibraryAddResponse),
        (status = 400, description = "No ids, more than 100 albums or more than 50 accounts (INVALID_INPUT)"),
    )
)]
pub async fn add_to_libraries(
    State(deps): State<LibraryDeps>,
    admin: Admin,
    ValidJson(body): ValidJson<AdminLibraryAdd>,
) -> Result<Json<AdminLibraryAddResponse>, ApiError> {
    admin_add(&deps, &admin, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Add every album matching the "In nobody's library" view (filtered by the
/// active search, filters and Smart Rules, minus optional unticked exceptions)
/// to 1-50 accounts. Writes in chunks of 100 so large libraries stay responsive;
/// each changed account hears `library_changed` once.
#[utoipa::path(
    post,
    tag = "users",
    path = "/api/v3/admin/users/library/albums/from-view",
    request_body = AdminLibraryAddFromView,
    responses(
        (status = 200, description = "Counts of albums and accounts updated", body = AdminLibraryBulkAddResponse),
        (status = 400, description = "Invalid filter, account count, or exclusion count (INVALID_INPUT)"),
    )
)]
pub async fn add_to_libraries_from_view(
    State(deps): State<LibraryDeps>,
    admin: Admin,
    ValidJson(body): ValidJson<AdminLibraryAddFromView>,
) -> Result<Json<AdminLibraryBulkAddResponse>, ApiError> {
    admin_add_from_view(&deps, &admin, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Add every album on the server not yet in the caller's library matching the
/// active search, filters and Smart Rules (minus optional unticked exceptions).
/// Writes in chunks of 100 without filing background downloads for partial
/// copies; for a restricted account, matching albums land as asks waiting for
/// an administrator.
#[utoipa::path(
    post,
    tag = "library",
    path = "/api/v3/me/library/albums/from-view",
    request_body = MyLibraryAddFromView,
    responses(
        (status = 200, description = "How many albums joined or await approval", body = MyLibraryBulkAddResponse),
        (status = 400, description = "Invalid filter or exclusion count (INVALID_INPUT)"),
    )
)]
pub async fn add_my_library_from_view(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<MyLibraryAddFromView>,
) -> Result<Json<MyLibraryBulkAddResponse>, ApiError> {
    my_add_from_view(&deps, &caller, &body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Add only files already held on the server. Missing songs never start requests.
#[utoipa::path(
    post, tag = "library", path = "/api/v3/me/library/albums/held",
    request_body = super::models::LibraryAlbumIds,
    responses((status = 200, body = MyLibraryBulkAddResponse),
        (status = 400, description = "Name between 1 and 100 local albums"))
)]
pub async fn add_my_held_albums(
    State(deps): State<LibraryDeps>,
    User(caller): User,
    ValidJson(body): ValidJson<super::models::LibraryAlbumIds>,
) -> Result<Json<MyLibraryBulkAddResponse>, ApiError> {
    add_named_held(&deps, &caller, &body.album_ids)
        .await
        .map(Json)
        .map_err(Into::into)
}

async fn add_named_held(
    deps: &LibraryDeps,
    caller: &Principal,
    ids: &[String],
) -> Result<MyLibraryBulkAddResponse, LibraryFailure> {
    check_count(ids, "albums", MAX_LIBRARY_ALBUMS)?;
    let resolved = deps.catalog.resolve_albums(&unique(ids)).await?;
    let mut albums: Vec<String> = resolved.into_values().collect();
    albums.sort_unstable();
    albums.dedup();
    my_add_held(deps, caller, albums).await
}

/// Every account with where one album stands in its library, for the
/// "Add to someone's library" picker. With `on_server`, a whole library
/// removed the album and an own one never added it.
#[utoipa::path(
    get,
    tag = "users",
    path = "/api/v3/admin/users/library/albums/{album_id}",
    params(("album_id" = String, Path, description = "Local album id")),
    responses(
        (status = 200, description = "Every account and its place", body = AlbumPeopleResponse),
        (status = 404, description = "No such album (NOT_FOUND)"),
    )
)]
pub async fn album_people(
    State(deps): State<LibraryDeps>,
    admin: Admin,
    Path(album_id): Path<String>,
) -> Result<Json<AlbumPeopleResponse>, ApiError> {
    people_of(&deps, &admin, &album_id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// A failed admin library write: busy stays busy, anything else is a
/// server fault.
fn write_failure(operation: &str, error: WriteError) -> LibraryFailure {
    match error {
        WriteError::Db(error) => StoreError::db(operation, error).into(),
        WriteError::Conflict => LibraryFailure::Internal(format!("{operation}: conflict")),
    }
}

/// Tell `user_id` an admin changed their library.
fn notify(
    deps: &LibraryDeps,
    user_id: &str,
    reason: LibraryChangeReason,
    added: u32,
    album: Option<(String, String)>,
) {
    let (album_id, album_title) = album.unzip();
    deps.events.notify(
        user_id,
        UserNotice::LibraryChanged(LibraryChanged {
            event_id: new_event_id(),
            reason,
            added,
            declined: 0,
            album_id,
            album_title,
        }),
    );
}

/// Set account `user_id`'s library setting, starting an own library when
/// it leaves the whole one.
async fn set_library(
    deps: &LibraryDeps,
    _admin: &Admin,
    user_id: &str,
    body: &AccountLibraryUpdate,
) -> Result<AccountLibrary, LibraryFailure> {
    let setting = LibrarySetting::from_stored(body.library_mode, body.adds_need_approval);
    let id = user_id.to_owned();
    // The albums and songs an own library starts with, listed before the
    // write: it walks the person's requests and playlists, which a write
    // must not.
    type Seeds = Vec<(String, bool)>;
    const SEED_CHUNK: usize = 500;
    let (target_person, albums, song_chunks): (Option<Principal>, Seeds, Vec<Seeds>) =
        if setting.mode == LibraryMode::Own {
            deps.catalog
                .read_long("admin_library.seed", move |conn| {
                    let Some(person) = holdings::account(conn, &id)?
                        .filter(|person| person.library_mode() == LibraryMode::Whole)
                    else {
                        return Ok((None, Vec::new(), Vec::new()));
                    };
                    let target = Principal::acting_for(
                        person.user_id().to_owned(),
                        person.role(),
                        setting,
                        Some(person.username_display().to_owned()),
                    );
                    let albums: Seeds = conn
                        .prepare_cached(sql::SEED_ALBUMS.text())?
                        .query_map(params![id], sql::Seed::read)?
                        .map(|row| row.map(|row| (row.id, row.approval)))
                        .collect::<rusqlite::Result<_>>()?;
                    let raw_songs: Vec<sql::SeedSong> = conn
                        .prepare_cached(sql::SEED_SONGS.text())?
                        .query_map(params![id], sql::SeedSong::read)?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok((
                        Some(target),
                        albums,
                        chunk_seed_songs(raw_songs, SEED_CHUNK),
                    ))
                })
                .await?
        } else {
            (None, Vec::new(), Vec::new())
        };
    let at = deps.clock.now_ms();
    // Chunk seeding in <= 500 estimated written rows per writer-lane turn
    // BEFORE flipping library_mode so a crash mid-seed never leaves an
    // Own-mode user half-seeded or exceeds the writer-lane turn budget.
    if let Some(person) = target_person {
        for chunk in albums.chunks(SEED_CHUNK) {
            let person = person.clone();
            let chunk = chunk.to_vec();
            let id = user_id.to_owned();
            deps.catalog
                .db()
                .write(Lane::Foreground, "admin_library.seed_albums", move |tx| {
                    let still_whole = holdings::account(tx, &id)?
                        .is_some_and(|now| now.library_mode() == LibraryMode::Whole);
                    if still_whole {
                        holdings::seed_on_switch(tx, &person, &chunk, &[], at)?;
                    }
                    Ok::<_, WriteError>(())
                })
                .await
                .map_err(|error| write_failure("admin_library.seed_albums", error))?;
        }
        for chunk in song_chunks {
            let person = person.clone();
            let id = user_id.to_owned();
            deps.catalog
                .db()
                .write(Lane::Foreground, "admin_library.seed_songs", move |tx| {
                    let still_whole = holdings::account(tx, &id)?
                        .is_some_and(|now| now.library_mode() == LibraryMode::Whole);
                    if still_whole {
                        holdings::seed_on_switch(tx, &person, &[], &chunk, at)?;
                    }
                    Ok::<_, WriteError>(())
                })
                .await
                .map_err(|error| write_failure("admin_library.seed_songs", error))?;
        }
    }
    let id = user_id.to_owned();
    let changed = deps
        .catalog
        .db()
        .write(Lane::Foreground, "admin_library.setting", move |tx| {
            let Some(_was) = Users::set_library_in(tx, &id, setting)? else {
                return Ok(false);
            };
            Ok::<_, WriteError>(true)
        })
        .await
        .map_err(|error| write_failure("admin_library.setting", error))?;
    if !changed {
        return Err(LibraryFailure::NotFound);
    }
    notify(deps, user_id, LibraryChangeReason::SettingChanged, 0, None);
    Ok(AccountLibrary {
        user_id: user_id.to_owned(),
        library_mode: setting.mode,
        adds_need_approval: setting.adds_need_approval,
    })
}

/// Pack `songs` (ordered by `(album_id, approval DESC)`) into writer-lane
/// chunks whose worst-case written rows stay within `max_rows`. Each distinct
/// `(album_id, approval)` group is charged `album_tracks + 3` (`mark_others`
/// over all `local_tracks` rows on the album plus `library_user_albums`,
/// `library_user_partial_albums`, and `library_user_stats` revision bump), so
/// mixed approved and unapproved songs on the same album are accounted for
/// independently and never double-write past `max_rows`. A single box set
/// whose `album_tracks + 3` exceeds `max_rows` runs alone in its own turn so
/// its partial row and track marks remain atomic.
pub(crate) fn chunk_seed_songs(
    songs: Vec<sql::SeedSong>,
    max_rows: usize,
) -> Vec<Vec<(String, bool)>> {
    let mut chunks: Vec<Vec<(String, bool)>> = Vec::new();
    let mut current: Vec<(String, bool)> = Vec::new();
    let mut used = 0usize;
    let mut i = 0usize;
    while i < songs.len() {
        let album = songs[i].album_id.as_str();
        let approval = songs[i].approval;
        let album_tracks = songs[i].album_tracks.max(1) as usize;
        let mut end = i + 1;
        while end < songs.len() && songs[end].album_id == album && songs[end].approval == approval {
            end += 1;
        }
        let cost = album_tracks.saturating_add(3).max(end - i);
        if !current.is_empty() && used.saturating_add(cost) > max_rows {
            chunks.push(std::mem::take(&mut current));
            used = 0;
        }
        for song in &songs[i..end] {
            current.push((song.id.clone(), song.approval));
        }
        used = used.saturating_add(cost);
        i = end;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Refuse an empty list or one longer than `max`.
fn check_count(ids: &[String], what: &str, max: usize) -> Result<(), LibraryFailure> {
    if ids.is_empty() || ids.len() > max {
        return Err(LibraryFailure::InvalidInput(format!(
            "Name 1 to {max} {what}."
        )));
    }
    Ok(())
}

/// Add the named albums to the named accounts' libraries.
async fn admin_add(
    deps: &LibraryDeps,
    _admin: &Admin,
    body: &AdminLibraryAdd,
) -> Result<AdminLibraryAddResponse, LibraryFailure> {
    check_count(&body.album_ids, "albums", MAX_LIBRARY_ALBUMS)?;
    check_count(&body.user_ids, "accounts", MAX_LIBRARY_PEOPLE)?;
    let asked = unique(&body.album_ids);
    let resolved = deps.catalog.resolve_albums(&asked).await?;
    let live = unique(
        &asked
            .iter()
            .filter_map(|asked| resolved.get(asked).cloned())
            .collect::<Vec<_>>(),
    );
    let users = unique(&body.user_ids);
    let at = deps.clock.now_ms();
    let (user_list, album_list) = (json_ids(&users)?, json_ids(&live)?);
    let written = (users.clone(), live);
    let (changed, existing, held) = deps
        .catalog
        .db()
        .write(Lane::Foreground, "admin_library.add", move |tx| {
            let changed = holdings::admin_add(tx, &written.0, &written.1, at)?;
            let existing: HashSet<String> = tx
                .prepare_cached(sql::EXISTING_ACCOUNTS.text())?
                .query_map(params![user_list], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let held: HashSet<String> = tx
                .prepare_cached(sql::HELD_ALBUM_IDS.text())?
                .query_map(params![album_list], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok::<_, WriteError>((changed, existing, held))
        })
        .await
        .map_err(|error| write_failure("admin_library.add", error))?;
    // After the write every existing account holds every held album.
    let mut added = Vec::new();
    for user_id in users {
        if !existing.contains(&user_id) {
            continue;
        }
        for album_id in &asked {
            let yours = resolved
                .get(album_id)
                .is_some_and(|live| held.contains(live));
            added.push(PersonAlbumPlace {
                user_id: user_id.clone(),
                album_id: album_id.clone(),
                place: if yours {
                    LibraryPlace::Yours
                } else {
                    LibraryPlace::NotHeld
                },
            });
        }
    }
    for (user_id, count) in changed {
        notify(deps, &user_id, LibraryChangeReason::AdminAdded, count, None);
    }
    Ok(AdminLibraryAddResponse { added })
}

/// Resolve all matching album ids for `view` and `filter_body` on the long
/// read pool, removing any live ids in `exclude_ids`.
async fn resolve_view_album_ids(
    deps: &LibraryDeps,
    view: &LibraryView,
    filter_body: Option<&AlbumSelectionFilter>,
    exclude_ids: &[String],
) -> Result<Vec<String>, LibraryFailure> {
    if exclude_ids.len() > MAX_LIBRARY_EXCLUDE_ALBUMS {
        return Err(LibraryFailure::InvalidInput(format!(
            "Exclude at most {MAX_LIBRARY_EXCLUDE_ALBUMS} albums."
        )));
    }
    let query = filter_body
        .cloned()
        .map(AlbumQuery::from)
        .unwrap_or_default();
    let mut filter = album_filter(&query, view.user_id())?;
    if query.missing_tracks == Some(true) {
        let missing = deps.catalog.missing_albums().await?;
        filter.missing_album_ids = Some(missing.ids_json);
    }
    let excluded: HashSet<String> = if exclude_ids.is_empty() {
        HashSet::new()
    } else {
        let asked = unique(exclude_ids);
        let resolved = deps.catalog.resolve_albums(&asked).await?;
        asked
            .into_iter()
            .map(|id| resolved.get(&id).cloned().unwrap_or(id))
            .collect()
    };
    let view = view.clone();
    let memo = deps.catalog.catalog_memo();
    let matching = deps
        .catalog
        .read_long("library.albums.matching_ids", move |conn| {
            let seen = Seen::read_in(conn, &view, &memo)?;
            list_matching_album_ids_on_conn(conn, &seen, &memo, view.user_id(), &filter)
        })
        .await?;
    if excluded.is_empty() {
        return Ok(matching);
    }
    Ok(matching
        .into_iter()
        .filter(|id| !excluded.contains(id))
        .collect())
}

/// Bulk-add matching albums from "In nobody's library" to the named accounts.
async fn admin_add_from_view(
    deps: &LibraryDeps,
    admin: &Admin,
    body: &AdminLibraryAddFromView,
) -> Result<AdminLibraryBulkAddResponse, LibraryFailure> {
    check_count(&body.user_ids, "accounts", MAX_LIBRARY_PEOPLE)?;
    let view = LibraryView::of(admin.principal(), LibraryViewKind::Nobody).map_err(|_| {
        LibraryFailure::Forbidden(
            "Only administrators can read albums in nobody's library.".to_owned(),
        )
    })?;
    let albums =
        resolve_view_album_ids(deps, &view, body.filter.as_ref(), &body.exclude_ids).await?;
    if albums.is_empty() {
        return Ok(AdminLibraryBulkAddResponse {
            albums: 0,
            users: 0,
            added: 0,
        });
    }
    let users = unique(&body.user_ids);
    let album_count = u32::try_from(albums.len()).unwrap_or(u32::MAX);
    let at = deps.clock.now_ms();
    let changed: Arc<Mutex<HashMap<String, u32>>> = Arc::default();
    let write_changed = Arc::clone(&changed);
    let write_result = deps
        .catalog
        .db()
        .write_chunked(
            "admin_library.add_from_view",
            albums,
            MAX_LIBRARY_ALBUMS,
            &CancelFlag::never(),
            move |chunk, tx| {
                let chunk_changed = holdings::admin_add(tx, &users, chunk, at)?;
                let mut totals = write_changed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                for (user_id, count) in chunk_changed {
                    let entry = totals.entry(user_id).or_insert(0);
                    *entry = entry.saturating_add(count);
                }
                Ok::<_, WriteError>(())
            },
        )
        .await;
    // Notify every account that gained committed chunks, even if a later chunk failed.
    let changed_map = std::mem::take(
        &mut *changed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    );
    let users_changed = u32::try_from(changed_map.len()).unwrap_or(u32::MAX);
    let total_added = changed_map
        .values()
        .copied()
        .fold(0u32, u32::saturating_add);
    for (user_id, count) in changed_map {
        notify(deps, &user_id, LibraryChangeReason::AdminAdded, count, None);
    }
    match write_result {
        Ok(_) => Ok(AdminLibraryBulkAddResponse {
            albums: album_count,
            users: users_changed,
            added: total_added,
        }),
        Err(ChunkedError::Failed { error, .. }) => {
            Err(write_failure("admin_library.add_from_view", error))
        }
        Err(ChunkedError::Cancelled { .. }) => Err(LibraryFailure::Internal(
            "admin_library.add_from_view: cancelled".to_owned(),
        )),
    }
}

/// Bulk-add matching albums on the server not yet in `caller`'s library.
async fn my_add_from_view(
    deps: &LibraryDeps,
    caller: &Principal,
    body: &MyLibraryAddFromView,
) -> Result<MyLibraryBulkAddResponse, LibraryFailure> {
    let view = LibraryView::of(caller, LibraryViewKind::NotMine)
        .map_err(|_| LibraryFailure::Forbidden("Unable to open server library view.".to_owned()))?;
    let albums =
        resolve_view_album_ids(deps, &view, body.filter.as_ref(), &body.exclude_ids).await?;
    my_add_held(deps, caller, albums).await
}

async fn my_add_held(
    deps: &LibraryDeps,
    caller: &Principal,
    albums: Vec<String>,
) -> Result<MyLibraryBulkAddResponse, LibraryFailure> {
    if albums.is_empty() {
        return Ok(MyLibraryBulkAddResponse {
            added: 0,
            waiting: 0,
        });
    }
    let person = caller.clone();
    let at = deps.clock.now_ms();
    let written = Arc::new(AtomicUsize::new(0));
    let write_count = Arc::clone(&written);
    let write_result = deps
        .catalog
        .db()
        .write_chunked(
            "my_library.add_from_view",
            albums,
            MAX_LIBRARY_ALBUMS,
            &CancelFlag::never(),
            move |chunk, tx| {
                let count = holdings::add(tx, &person, chunk, false, at)?;
                write_count.fetch_add(count, Ordering::Relaxed);
                Ok::<_, WriteError>(())
            },
        )
        .await;
    match write_result {
        Ok(_) => {
            let count = u32::try_from(written.load(Ordering::Relaxed)).unwrap_or(u32::MAX);
            Ok(if caller.restricted() {
                MyLibraryBulkAddResponse {
                    added: 0,
                    waiting: count,
                }
            } else {
                MyLibraryBulkAddResponse {
                    added: count,
                    waiting: 0,
                }
            })
        }
        Err(ChunkedError::Failed { error, .. }) => {
            Err(write_failure("my_library.add_from_view", error))
        }
        Err(ChunkedError::Cancelled { .. }) => Err(LibraryFailure::Internal(
            "my_library.add_from_view: cancelled".to_owned(),
        )),
    }
}

/// `ids` without repeats, first one kept.
fn unique(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.iter()
        .filter(|id| seen.insert(id.as_str()))
        .cloned()
        .collect()
}

/// Every account and album `album_id`'s place in its library.
async fn people_of(
    deps: &LibraryDeps,
    _admin: &Admin,
    album_id: &str,
) -> Result<AlbumPeopleResponse, LibraryFailure> {
    let resolved = deps
        .catalog
        .resolve_albums(std::slice::from_ref(&album_id.to_owned()))
        .await?;
    let Some(live) = resolved.get(album_id).cloned() else {
        return Err(LibraryFailure::NotFound);
    };
    let people = deps
        .catalog
        .read("admin_library.people", move |conn| {
            conn.prepare_cached(sql::ALBUM_PEOPLE.text())?
                .query_map(params![live], sql::AlbumPersonRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .await?;
    Ok(AlbumPeopleResponse {
        people: people
            .into_iter()
            .map(|row| AlbumPerson {
                user_id: row.user_id,
                display_name: row.display_name,
                library_mode: row.library_mode,
                place: row.place,
            })
            .collect(),
    })
}

/// `ids` as a JSON list, for a statement reading them with `json_each`.
fn json_ids(ids: &[String]) -> Result<String, LibraryFailure> {
    holdings::json_ids(ids).map_err(|error| LibraryFailure::Internal(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(id: &str, approval: bool, album_id: &str, album_tracks: i64) -> sql::SeedSong {
        sql::SeedSong {
            id: id.to_owned(),
            approval,
            album_id: album_id.to_owned(),
            album_tracks,
        }
    }

    #[test]
    fn chunk_seed_songs_charges_each_album_approval_group_within_budget() {
        // Album A has 300 total tracks with BOTH approved and unapproved songs:
        // each (album_id, approval) group costs 303 rows so they must split into
        // separate <= 500-row turns rather than double-writing ~600 rows together.
        let songs = vec![
            seed("a-t1", true, "a", 300),
            seed("a-t2", true, "a", 300),
            seed("a-t3", false, "a", 300),
            seed("b-t1", true, "b", 150),
            seed("c-t1", true, "c", 600),
            seed("d-t1", true, "d", 10),
        ];
        let chunks = chunk_seed_songs(songs, 500);
        assert_eq!(
            chunks.len(),
            4,
            "mixed album + oversize box set split cleanly"
        );
        assert_eq!(
            chunks[0],
            vec![("a-t1".to_owned(), true), ("a-t2".to_owned(), true)]
        );
        assert_eq!(
            chunks[1],
            vec![("a-t3".to_owned(), false), ("b-t1".to_owned(), true)]
        );
        // Oversize 600-track box set runs alone in its own dedicated turn.
        assert_eq!(chunks[2], vec![("c-t1".to_owned(), true)]);
        assert_eq!(chunks[3], vec![("d-t1".to_owned(), true)]);
    }
}

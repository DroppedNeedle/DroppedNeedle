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

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::sqlite::{Users, WriteError};
use droppedneedle_auth::{Admin, LibraryMode, LibrarySetting};
use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::events::{LibraryChangeReason, LibraryChanged, UserNotice, new_event_id};
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_library::holdings;
use rusqlite::params;

use super::LibraryDeps;
use super::models::{
    AccountLibrary, AccountLibraryUpdate, AdminLibraryAdd, AdminLibraryAddResponse,
    AlbumPeopleResponse, AlbumPerson, LibraryPlace, MAX_LIBRARY_ALBUMS, MAX_LIBRARY_PEOPLE,
    PersonAlbumPlace,
};
use super::services::LibraryFailure;
use super::stores::StoreError;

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
    // The albums an own library starts with, listed before the write: it
    // walks the person's requests and playlists, which a write must not.
    let seed: Vec<(String, bool)> = if setting.mode == LibraryMode::Own {
        deps.catalog
            .read_long("admin_library.seed", move |conn| {
                let whole = holdings::account(conn, &id)?
                    .is_some_and(|person| person.library_mode() == LibraryMode::Whole);
                if !whole {
                    return Ok(Vec::new());
                }
                conn.prepare_cached(sql::SEED_ALBUMS.text())?
                    .query_map(params![id], sql::SeedAlbum::read)?
                    .map(|row| row.map(|row| (row.album_id, row.approval)))
                    .collect()
            })
            .await?
    } else {
        Vec::new()
    };
    let id = user_id.to_owned();
    let at = deps.clock.now_ms();
    let changed = deps
        .catalog
        .db()
        .write(Lane::Foreground, "admin_library.setting", move |tx| {
            let Some(was) = Users::set_library_in(tx, &id, setting)? else {
                return Ok(false);
            };
            if was == LibraryMode::Whole
                && setting.mode == LibraryMode::Own
                && let Some(person) = holdings::account(tx, &id)?
            {
                holdings::seed_on_switch(tx, &person, &seed, at)?;
            }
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

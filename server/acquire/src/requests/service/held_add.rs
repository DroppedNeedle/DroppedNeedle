//! Asks for music the server already holds: the held door every ask goes
//! through first, a person's own Add and Remove, and an admin's decision on
//! their "Add from the server" card.
//!
//! The door ([`held_for`]) judges the one copy an ask
//! would join, the album a release group opens (`copy_for_group`) or the
//! oldest album holding a song, with `coverage::judge_copy`. It runs
//! before any quota, room, storage or "already in library" check, so a
//! held key reserves and spends nothing. What it answers depends on what
//! was pressed:
//!
//! | pressed | complete | missing tracks | unknown |
//! |---|---|---|---|
//! | an ask (Request, batch, press, search) | added | asked for | asked for |
//! | Add | added | added, the rest asked for | added |
//!
//! A song the server holds is complete, and joins alone: the asker gets that
//! song, not its album. Only a proven-complete copy counts
//! as held for an ask; an Add never files an ask on a copy it cannot judge,
//! so custom editions and albums under review never download again. A read
//! that fails fails the ask, never "not held". Asks under a standing grant
//! (the Weekly Mix, a Spotify sync) and the follow loop stay outside the
//! door: they skip what the server holds and add nothing.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use droppedneedle_auth::{Admin, Principal};
use droppedneedle_catalog::local::models::{
    AlbumPlace, LibraryAddResponse, LibraryPlace, LibraryRemoveResponse, LibraryTracksResponse,
    MAX_LIBRARY_ALBUMS, MAX_LIBRARY_TRACKS, RemovedAlbum, TrackPlace,
};
use droppedneedle_catalog::local::view::{LibraryView, album_places_on_conn, song_places_on_conn};
use droppedneedle_kernel::db::{CancelFlag, ChunkedError, DbError};
use droppedneedle_kernel::events::{LibraryChangeReason, LibraryChanged, UserNotice, new_event_id};
use droppedneedle_library::edition::coverage::{CopyCoverage, judge_copy};
use droppedneedle_library::holdings;
use droppedneedle_library::identity::reads::{copy_for_group, recording_album, recording_tracks};
use rusqlite::{Connection, params};

use super::RequestsService;
use crate::db::AcquireDb;
use crate::notifications_port::{
    NotificationAudience, NotificationEvent, NotificationEventKind, NotificationPayload,
    NotificationSink,
};
use crate::requests::batches::models::{
    CardDecisionResult, LibraryAddsCard, LibraryAddsDecision, LibraryAddsItem,
};
use crate::requests::batches::rfc3339;
use crate::requests::error::RequestsError;
use crate::requests::ledger::RequestStatus;
use crate::requests::ledger::meaningful_name;
use crate::requests::models::{
    BatchIntake, BatchIntakeResponse, BatchIntakeStatus, BatchItem, IntakeResponse, RequestKind,
    TrackIntakeResponse,
};
use crate::requests::sql;
use crate::requests::sqlite::{lane_error, read};

/// How many keys one read of the door judges.
const DOOR_CHUNK: usize = 50;

/// What the server holds of one asked key: the copy an ask would join and
/// what it proves about its edition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Held {
    /// The live album.
    pub(crate) album_id: String,
    /// What it proves.
    pub(crate) coverage: CopyCoverage,
}

impl Held {
    /// Whether an ask for this key is answered from the server: only a
    /// proven-complete copy.
    pub(crate) fn complete(&self) -> bool {
        self.coverage == CopyCoverage::Complete
    }
}

/// The status an ask the server answered reports: `imported` when the
/// album is the asker's now, `awaiting_approval` while their add waits.
fn added_status(place: Option<LibraryPlace>) -> RequestStatus {
    if place == Some(LibraryPlace::Waiting) {
        RequestStatus::AwaitingApproval
    } else {
        RequestStatus::Imported
    }
}

/// The answer to a batch ask whose every album the server held whole
/// (`held`, each with where it now stands), `skipped` rows skipped.
pub(crate) fn all_held(held: &HashMap<String, LibraryPlace>, skipped: u32) -> BatchIntakeResponse {
    let waiting = held.values().all(|place| *place == LibraryPlace::Waiting);
    BatchIntakeResponse {
        success: true,
        message: if waiting {
            "Added, waiting for approval".to_owned()
        } else {
            "Added to your library".to_owned()
        },
        requested: 0,
        skipped,
        overflow: 0,
        status: if waiting {
            BatchIntakeStatus::AwaitingApproval
        } else {
            BatchIntakeStatus::Added
        },
        added: u32::try_from(held.len()).unwrap_or(u32::MAX),
    }
}

/// Refuse an empty list or one longer than [`MAX_LIBRARY_ALBUMS`].
fn check_albums(ids: &[String]) -> Result<(), RequestsError> {
    if ids.is_empty() || ids.len() > MAX_LIBRARY_ALBUMS {
        return Err(RequestsError::InvalidInput {
            message: format!("Name 1 to {MAX_LIBRARY_ALBUMS} albums."),
        });
    }
    Ok(())
}

/// Refuse an empty list or one longer than [`MAX_LIBRARY_TRACKS`].
fn check_tracks(ids: &[String]) -> Result<(), RequestsError> {
    if ids.is_empty() || ids.len() > MAX_LIBRARY_TRACKS {
        return Err(RequestsError::InvalidInput {
            message: format!("Name 1 to {MAX_LIBRARY_TRACKS} songs."),
        });
    }
    Ok(())
}

/// Where each of `asked` stands, in the order given.
fn track_places(asked: &[String], places: &HashMap<String, LibraryPlace>) -> LibraryTracksResponse {
    LibraryTracksResponse {
        tracks: asked
            .iter()
            .map(|id| TrackPlace {
                id: id.clone(),
                place: places.get(id).copied().unwrap_or(LibraryPlace::NotHeld),
            })
            .collect(),
    }
}

/// Person `user_id` no longer waits for the release groups of `albums`:
/// they took them out, cancelled the ask, or an admin declined it, so a
/// later landing does not bring them back.
fn end_album_waits(conn: &Connection, user_id: &str, albums: &[String]) -> rusqlite::Result<()> {
    if !albums.is_empty() {
        conn.prepare_cached(sql::END_ALBUM_WAITS.text())?
            .execute(params![user_id, holdings::json_ids(albums)?])?;
    }
    Ok(())
}

/// The held door: for each of `keys` of `kind` (lowercased release
/// groups or recordings) the server holds a copy of, that copy judged.
/// Judged in one pooled read per [`DOOR_CHUNK`] keys; a read that fails
/// fails the ask.
pub(crate) async fn held_for(
    db: &AcquireDb,
    kind: RequestKind,
    keys: &[String],
) -> Result<HashMap<String, Held>, RequestsError> {
    let mut held = HashMap::new();
    for chunk in keys.chunks(DOOR_CHUNK) {
        let chunk = chunk.to_vec();
        let judged: Vec<(String, Held)> = read(db, "requests.held_for", move |conn| {
            let mut judged = Vec::new();
            for key in chunk {
                let album = match kind {
                    RequestKind::Album => copy_for_group(conn, &key)?.map(|copy| copy.album_id),
                    RequestKind::Track => recording_album(conn, &key)?,
                };
                let Some(album_id) = album else { continue };
                let coverage = match kind {
                    RequestKind::Album => judge_copy(conn, &album_id)?,
                    RequestKind::Track => CopyCoverage::Complete,
                };
                judged.push((key, Held { album_id, coverage }));
            }
            Ok(judged)
        })
        .await?;
        held.extend(judged);
    }
    Ok(held)
}

/// What of a person's add newly waits for an admin.
enum Asks {
    Albums(usize),
    Songs(usize),
}

/// Tell the admins that `asks` of `person` wait for them; nothing when none
/// newly do.
fn tell_admins(
    tx: &rusqlite::Transaction<'_>,
    notifications: &Arc<dyn NotificationSink>,
    person: &Principal,
    asks: Asks,
    at: i64,
) -> Result<(), DbError> {
    let (count, scope, request_kind) = match asks {
        Asks::Albums(count) => (count, "add_held", None),
        Asks::Songs(count) => (count, "add_songs", Some("track".to_owned())),
    };
    if count == 0 || !notifications.accepts(NotificationEventKind::ApprovalWaiting) {
        return Ok(());
    }
    notifications.record(
        tx,
        NotificationEvent {
            kind: NotificationEventKind::ApprovalWaiting,
            audience: NotificationAudience::Admins,
            dedupe_key: format!("approval_waiting:{scope}:{}:{at}", person.user_id()),
            payload: NotificationPayload {
                subject: Some("library_add".to_owned()),
                requester_name: Some(person.username_display().to_owned()),
                count: Some(u32::try_from(count).unwrap_or(u32::MAX)),
                request_kind,
                ..Default::default()
            },
        },
    )
}

/// `principal`'s ask for `albums`, held complete, adds them under the
/// approval rule (`approval` when a grant or an admin covers the ask);
/// nothing downloads. Answers where each now stands for them.
pub(crate) async fn add_held(
    db: &AcquireDb,
    principal: &Principal,
    albums: Vec<String>,
    approval: bool,
) -> Result<HashMap<String, LibraryPlace>, RequestsError> {
    let person = principal.clone();
    let at = db.clock().now_ms();
    let notifications = db.notifications().clone();
    db.write("requests.held_add", move |tx| {
        let changed = holdings::add(tx, &person, &albums, approval, at)?;
        if holdings::state_for(&person, approval) == holdings::HoldingState::Asked {
            tell_admins(tx, &notifications, &person, Asks::Albums(changed), at)?;
        }
        // Where each stands now, read in the write: an album the server
        // holds no music of is `not_held`.
        let held: Vec<String> = tx
            .prepare_cached(sql::HELD_ALBUMS.text())?
            .query_map([holdings::json_ids(&albums)?], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok::<_, DbError>(album_places_on_conn(
            tx,
            &LibraryView::mine(&person),
            &held,
        )?)
    })
    .await
    .map_err(|error| lane_error("requests.held_add", error))
}

/// The ask of `principal` for albums `keys` (lowercased release groups),
/// through the door: each the server holds whole joins their library
/// under the approval rule and downloads nothing. Answers those keys, each
/// with where its album now stands; every other key goes on to download.
pub(crate) async fn add_held_albums(
    db: &AcquireDb,
    principal: &Principal,
    keys: &[String],
) -> Result<HashMap<String, LibraryPlace>, RequestsError> {
    let held: Vec<(String, String)> = held_for(db, RequestKind::Album, keys)
        .await?
        .into_iter()
        .filter(|(_, held)| held.complete())
        .map(|(key, held)| (key, held.album_id))
        .collect();
    if held.is_empty() {
        return Ok(HashMap::new());
    }
    let albums = held.iter().map(|(_, album)| album.clone()).collect();
    let places = add_held(db, principal, albums, false).await?;
    Ok(held
        .into_iter()
        .map(|(key, album)| {
            let place = places
                .get(&album)
                .copied()
                .unwrap_or(LibraryPlace::OnServer);
            (key, place)
        })
        .collect())
}

/// The ask of `principal` for songs `recordings` (lowercased recording MBIDs),
/// through the door: each recording the server already holds joins their
/// library under the approval rule and downloads nothing. Answers those
/// recordings, each with where the song now stands.
pub(crate) async fn add_held_tracks(
    db: &AcquireDb,
    principal: &Principal,
    recordings: &[String],
) -> Result<HashMap<String, LibraryPlace>, RequestsError> {
    let held: Vec<(String, String)> = held_for(db, RequestKind::Track, recordings)
        .await?
        .into_iter()
        .filter(|(_, held)| held.complete())
        .map(|(key, held)| (key, held.album_id))
        .collect();
    if held.is_empty() {
        return Ok(HashMap::new());
    }
    let person = principal.clone();
    let at = db.clock().now_ms();
    let notifications = db.notifications().clone();
    db.write("requests.held_add_songs", move |tx| {
        let mut songs: Vec<(String, Vec<String>)> = Vec::with_capacity(held.len());
        for (key, album) in held {
            let tracks = recording_tracks(tx, &key, &album)?;
            songs.push((key, tracks));
        }
        let ids: Vec<String> = songs.iter().flat_map(|(_, ids)| ids.clone()).collect();
        let asked = holdings::add_songs(tx, &person, &ids, false, at)?;
        tell_admins(tx, &notifications, &person, Asks::Songs(asked), at)?;
        let places = song_places_on_conn(tx, &LibraryView::mine(&person), &ids)?;
        Ok::<_, DbError>(
            songs
                .into_iter()
                .map(|(key, tracks)| {
                    let place = tracks.first().and_then(|track| places.get(track));
                    (key, place.copied().unwrap_or(LibraryPlace::OnServer))
                })
                .collect(),
        )
    })
    .await
    .map_err(|error| lane_error("requests.held_add_songs", error))
}

/// A batch's albums `keys` (lowercased release groups) the server holds any
/// copy of join `principal`'s library under the approval rule, whatever the
/// copy proves. A copy proven short joins with the songs it has, and only
/// where they have nothing of the album: no ask brings its rest. Answers each
/// held release group with its resolved local album id and where it now stands
/// for `principal`.
pub(crate) async fn add_any_held(
    db: &AcquireDb,
    principal: &Principal,
    keys: &[String],
) -> Result<HashMap<String, (String, LibraryPlace)>, RequestsError> {
    let held = held_for(db, RequestKind::Album, keys).await?;
    let (short, albums): (Vec<&Held>, Vec<&Held>) = held
        .values()
        .partition(|copy| matches!(copy.coverage, CopyCoverage::Missing(_)));
    let ids = |held: Vec<&Held>| -> Vec<String> {
        held.into_iter().map(|copy| copy.album_id.clone()).collect()
    };
    let mut places = HashMap::new();
    if !albums.is_empty() {
        places = add_held(db, principal, ids(albums), false).await?;
    }
    if !short.is_empty() {
        places.extend(add_held_parts(db, principal, ids(short)).await?);
    }
    Ok(held
        .into_iter()
        .map(|(key, copy)| {
            let place = places
                .get(&copy.album_id)
                .copied()
                .unwrap_or(LibraryPlace::OnServer);
            (key, (copy.album_id, place))
        })
        .collect())
}

/// The songs the server has of each of `albums` join `principal`'s library
/// under the approval rule, where they have nothing of the album yet. Answers
/// where each album now stands for them.
async fn add_held_parts(
    db: &AcquireDb,
    principal: &Principal,
    albums: Vec<String>,
) -> Result<HashMap<String, LibraryPlace>, RequestsError> {
    let person = principal.clone();
    let at = db.clock().now_ms();
    let notifications = db.notifications().clone();
    db.write("requests.held_add_parts", move |tx| {
        let view = LibraryView::mine(&person);
        let mut asked = 0;
        let places = album_places_on_conn(tx, &view, &albums)?;
        for album in &albums {
            if places.get(album) == Some(&LibraryPlace::OnServer) {
                let songs = holdings::album_songs(tx, album)?;
                asked += holdings::add_songs(tx, &person, &songs, false, at)?;
            }
        }
        tell_admins(tx, &notifications, &person, Asks::Songs(asked), at)?;
        Ok::<_, DbError>(album_places_on_conn(tx, &view, &albums)?)
    })
    .await
    .map_err(|error| lane_error("requests.held_add_parts", error))
}

impl RequestsService {
    /// The answer to `principal`'s ask for album `mbid` when the server
    /// holds it whole: it joins their library. `None` when the ask goes on
    /// to download.
    pub(crate) async fn answer_held_album(
        &self,
        principal: &Principal,
        mbid: &str,
    ) -> Result<Option<IntakeResponse>, RequestsError> {
        let key = mbid.to_lowercase();
        let Some(place) = add_held_albums(&self.library, principal, std::slice::from_ref(&key))
            .await?
            .into_values()
            .next()
        else {
            return Ok(None);
        };
        let place = Some(place);
        let status = added_status(place);
        if status == RequestStatus::AwaitingApproval {
            self.events.approvals_changed();
        }
        Ok(Some(IntakeResponse {
            success: true,
            message: if status == RequestStatus::Imported {
                "Added to your library".to_owned()
            } else {
                "Waiting for approval".to_owned()
            },
            musicbrainz_id: mbid.to_owned(),
            status,
            task_id: None,
            place,
            scheduled_for: None,
        }))
    }

    /// The answer to `principal`'s ask for song `mbid` when the server
    /// holds it on proof: the song joins their library. A synced
    /// playlist's ask (`granted`) adds nothing: its link to the file brings
    /// the song. `None` when the ask goes on to download.
    pub(crate) async fn answer_held_song(
        &self,
        principal: &Principal,
        mbid: &str,
        granted: bool,
    ) -> Result<Option<TrackIntakeResponse>, RequestsError> {
        let key = mbid.to_lowercase();
        if granted {
            return match held_for(&self.library, RequestKind::Track, &[key])
                .await?
                .is_empty()
            {
                true => Ok(None),
                false => Err(RequestsError::AlreadyInLibrary),
            };
        }
        let Some(place) = add_held_tracks(&self.library, principal, &[key])
            .await?
            .into_values()
            .next()
        else {
            return Ok(None);
        };
        let place = Some(place);
        let status = added_status(place);
        if status == RequestStatus::AwaitingApproval {
            self.events.approvals_changed();
        }
        Ok(Some(TrackIntakeResponse {
            status,
            task_id: None,
            place,
        }))
    }

    /// `principal` adds `album_ids` the server holds to their library. A
    /// copy proven complete, or one nothing can be proven about, is added;
    /// one proven short is added and the rest asked for under the person's
    /// quota and approval, every rest in one batch ask. A person whose adds
    /// wait gets only the ask for a short copy: its approval brings the
    /// whole album. A short copy no ask can be filed for is added (asked,
    /// for them), and an ask the batch refuses fails their Add.
    pub async fn add_to_library(
        &self,
        principal: &Principal,
        album_ids: &[String],
    ) -> Result<LibraryAddResponse, RequestsError> {
        check_albums(album_ids)?;
        let asked =
            holdings::json_ids(album_ids).map_err(|error| RequestsError::internal(&error))?;
        let judged: Vec<(sql::AlbumToAdd, CopyCoverage)> =
            read(&self.library, "requests.library_add_judge", move |conn| {
                let found: Vec<sql::AlbumToAdd> = conn
                    .prepare_cached(sql::ALBUMS_TO_ADD.text())?
                    .query_map([asked], sql::AlbumToAdd::read)?
                    .collect::<rusqlite::Result<_>>()?;
                found
                    .into_iter()
                    .map(|album| {
                        let coverage = judge_copy(conn, &album.album_id)?;
                        Ok((album, coverage))
                    })
                    .collect()
            })
            .await?;
        let found: HashMap<&str, &sql::AlbumToAdd> = judged
            .iter()
            .map(|(album, _)| (album.asked.as_str(), album))
            .collect();
        let restricted = principal.restricted();
        let mut adds = Vec::new();
        let mut rests = Vec::new();
        for (album, coverage) in &judged {
            let names =
                meaningful_name(Some(&album.artist_name)).zip(meaningful_name(Some(&album.title)));
            let rest = match (coverage, &album.release_group_mbid, names) {
                (CopyCoverage::Missing(_), Some(group), Some((artist, title))) => Some(BatchItem {
                    musicbrainz_id: group.clone(),
                    artist_name: Some(artist),
                    album_title: Some(title),
                    year: None,
                    artist_mbid: None,
                }),
                _ => None,
            };
            if rest.is_none() || !restricted {
                adds.push(album.album_id.clone());
            }
            if let Some(rest) = rest {
                rests.push((album.album_id.clone(), rest));
            }
        }
        let mut waiting = Vec::new();
        if !rests.is_empty() {
            let (albums, items): (Vec<String>, Vec<BatchItem>) = rests.into_iter().unzip();
            let batch = BatchIntake {
                items,
                monitor_artist: false,
                auto_download_artist: false,
            };
            match self.file_batch(principal, &batch, false).await {
                Ok(filed) if restricted && filed.success => waiting = albums,
                Ok(_) if restricted => adds.extend(albums),
                Ok(_) => {}
                Err(error) if restricted => return Err(error),
                Err(error) => tracing::warn!(
                    ?error,
                    "added albums the server holds part of; asking for the rest failed"
                ),
            }
        }
        let mut places = if adds.is_empty() {
            HashMap::new()
        } else {
            add_held(&self.library, principal, adds, false).await?
        };
        places.extend(
            waiting
                .into_iter()
                .map(|album| (album, LibraryPlace::Waiting)),
        );
        if places.values().any(|place| *place == LibraryPlace::Waiting) {
            self.events.approvals_changed();
        }
        Ok(LibraryAddResponse {
            albums: album_ids
                .iter()
                .map(|asked| {
                    let album = found.get(asked.as_str());
                    AlbumPlace {
                        place: match album {
                            Some(album) => places
                                .get(&album.album_id)
                                .copied()
                                .unwrap_or(LibraryPlace::OnServer),
                            None => LibraryPlace::NotHeld,
                        },
                        local_album_id: album.map(|album| album.album_id.clone()),
                        id: asked.clone(),
                    }
                })
                .collect(),
        })
    }

    /// `principal` takes `album_ids` out of their library; files never
    /// move. They stop waiting for those albums' downloads too, so a later
    /// landing does not put them back. Answers what they had of each, for
    /// [`Self::restore_to_library`]. Ids the server holds nothing of are
    /// left out; when none is held the answer is not found.
    pub async fn remove_from_library(
        &self,
        principal: &Principal,
        album_ids: &[String],
    ) -> Result<LibraryRemoveResponse, RequestsError> {
        check_albums(album_ids)?;
        let person = principal.clone();
        let asked =
            holdings::json_ids(album_ids).map_err(|error| RequestsError::internal(&error))?;
        let at = self.library.clock().now_ms();
        let (removed, cancelled_waiting) = self
            .library
            .write("requests.library_remove", move |tx| {
                let ids: Vec<String> = tx
                    .prepare_cached(sql::LIVE_ALBUMS.text())?
                    .query_map([asked], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                let had_waiting = !ids.is_empty()
                    && album_places_on_conn(tx, &LibraryView::mine(&person), &ids)?
                        .values()
                        .any(|place| *place == LibraryPlace::Waiting);
                let had = holdings::held_parts(tx, &person, &ids)?;
                holdings::remove(tx, &person, &ids, at)?;
                end_album_waits(tx, person.user_id(), &ids)?;
                Ok::<_, DbError>(((!ids.is_empty()).then_some(had), had_waiting))
            })
            .await
            .map_err(|error| lane_error("requests.library_remove", error))?;
        if cancelled_waiting {
            self.events.approvals_changed();
        }
        removed
            .map(|had| LibraryRemoveResponse {
                removed: had
                    .into_iter()
                    .map(|part| RemovedAlbum {
                        album_id: part.album,
                        whole: part.whole,
                        track_ids: part.songs,
                    })
                    .collect(),
            })
            .ok_or(RequestsError::NotFound)
    }

    /// `principal` takes back a Remove: each of `albums` is theirs again as
    /// [`Self::remove_from_library`] answered it, whole but for the songs
    /// they had taken out, or the songs they had of it. Nothing downloads,
    /// and an add that waits for an admin waits again.
    pub async fn restore_to_library(
        &self,
        principal: &Principal,
        albums: &[RemovedAlbum],
    ) -> Result<LibraryAddResponse, RequestsError> {
        let ids: Vec<String> = albums.iter().map(|album| album.album_id.clone()).collect();
        check_albums(&ids)?;
        let total_tracks: usize = albums.iter().map(|album| album.track_ids.len()).sum();
        if total_tracks > MAX_LIBRARY_TRACKS {
            return Err(RequestsError::InvalidInput {
                message: format!("At most {MAX_LIBRARY_TRACKS} tracks may be restored at once"),
            });
        }
        let (person, albums) = (principal.clone(), albums.to_vec());
        let at = self.library.clock().now_ms();
        let asked = ids.clone();
        let notifications = self.library.notifications().clone();
        let (places, any_asked) = self
            .library
            .write("requests.library_restore", move |tx| {
                let waits = holdings::state_for(&person, false) == holdings::HoldingState::Asked;
                let (mut whole_asked, mut songs_asked) = (0, 0);
                for album in &albums {
                    let songs: Vec<String> = holdings::placed_songs(tx, &album.track_ids)?
                        .into_iter()
                        .filter(|placed| placed.album == album.album_id)
                        .flat_map(|placed| placed.tracks)
                        .collect();
                    if album.whole {
                        let whole = std::slice::from_ref(&album.album_id);
                        let changed = holdings::add(tx, &person, whole, false, at)?;
                        whole_asked += if waits { changed } else { 0 };
                        holdings::remove_songs(tx, &person, &songs, at)?;
                    } else {
                        songs_asked += holdings::add_songs(tx, &person, &songs, false, at)?;
                    }
                }
                for asks in [Asks::Albums(whole_asked), Asks::Songs(songs_asked)] {
                    tell_admins(tx, &notifications, &person, asks, at)?;
                }
                let held: Vec<String> = tx
                    .prepare_cached(sql::HELD_ALBUMS.text())?
                    .query_map([holdings::json_ids(&asked)?], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok::<_, DbError>((
                    album_places_on_conn(tx, &LibraryView::mine(&person), &held)?,
                    whole_asked > 0 || songs_asked > 0,
                ))
            })
            .await
            .map_err(|error| lane_error("requests.library_restore", error))?;
        if any_asked {
            self.events.approvals_changed();
        }
        Ok(LibraryAddResponse {
            albums: ids
                .into_iter()
                .map(|id| {
                    let place = places.get(&id).copied();
                    AlbumPlace {
                        place: place.unwrap_or(LibraryPlace::NotHeld),
                        local_album_id: place.is_some().then(|| id.clone()),
                        id,
                    }
                })
                .collect(),
        })
    }

    /// `principal` adds songs `track_ids` the server holds to their library,
    /// under the approval rule. Nothing downloads, and the rest of their
    /// albums stays out.
    pub async fn add_tracks_to_library(
        &self,
        principal: &Principal,
        track_ids: &[String],
    ) -> Result<LibraryTracksResponse, RequestsError> {
        check_tracks(track_ids)?;
        let (person, ids) = (principal.clone(), track_ids.to_vec());
        let at = self.library.clock().now_ms();
        let notifications = self.library.notifications().clone();
        let (places, asked) = self
            .library
            .write("requests.library_add_tracks", move |tx| {
                let held: Vec<String> = tx
                    .prepare_cached(sql::HELD_SONGS.text())?
                    .query_map([holdings::json_ids(&ids)?], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                let asked = holdings::add_songs(tx, &person, &held, false, at)?;
                tell_admins(tx, &notifications, &person, Asks::Songs(asked), at)?;
                Ok::<_, DbError>((
                    song_places_on_conn(tx, &LibraryView::mine(&person), &held)?,
                    asked,
                ))
            })
            .await
            .map_err(|error| lane_error("requests.library_add_tracks", error))?;
        if asked > 0 {
            self.events.approvals_changed();
        }
        Ok(track_places(track_ids, &places))
    }

    /// `principal` takes songs `track_ids` out of their library; files never
    /// move and the rest of their albums stays. They stop waiting for the
    /// downloads of those songs, not for their albums'. Answers not found
    /// when the server knows none of them.
    pub async fn remove_tracks_from_library(
        &self,
        principal: &Principal,
        track_ids: &[String],
    ) -> Result<LibraryTracksResponse, RequestsError> {
        check_tracks(track_ids)?;
        let (person, ids) = (principal.clone(), track_ids.to_vec());
        let at = self.library.clock().now_ms();
        let (places, cancelled_waiting) = self
            .library
            .write("requests.library_remove_tracks", move |tx| {
                let view = LibraryView::mine(&person);
                let had_waiting = song_places_on_conn(tx, &view, &ids)?
                    .values()
                    .any(|place| *place == LibraryPlace::Waiting);
                holdings::remove_songs(tx, &person, &ids, at)?;
                tx.prepare_cached(sql::END_SONG_WAITS.text())?
                    .execute(params![person.user_id(), holdings::json_ids(&ids)?])?;
                Ok::<_, DbError>((song_places_on_conn(tx, &view, &ids)?, had_waiting))
            })
            .await
            .map_err(|error| lane_error("requests.library_remove_tracks", error))?;
        if cancelled_waiting {
            self.events.approvals_changed();
        }
        if places.is_empty() {
            return Err(RequestsError::NotFound);
        }
        Ok(track_places(track_ids, &places))
    }

    /// An admin decides account `user_id`'s "Add from the server" card:
    /// only the albums named are decided, written in chunks of 100. The
    /// person hears once.
    pub async fn decide_library_adds(
        &self,
        _admin: &Admin,
        user_id: &str,
        decision: &LibraryAddsDecision,
    ) -> Result<CardDecisionResult, RequestsError> {
        const MAX_DECIDE_ALBUMS: usize = 50_000;
        enum DecideItem {
            Approve(String),
            Reject(String),
        }
        let mut seen = HashSet::new();
        let mut items = Vec::with_capacity(decision.approve_ids.len() + decision.reject_ids.len());
        let mut approve_total = 0usize;
        for id in &decision.approve_ids {
            if seen.insert(id.as_str()) {
                items.push(DecideItem::Approve(id.clone()));
                approve_total += 1;
            }
        }
        let mut reject_total = 0usize;
        for id in &decision.reject_ids {
            if seen.insert(id.as_str()) {
                items.push(DecideItem::Reject(id.clone()));
                reject_total += 1;
            }
        }
        let named = items.len();
        if named == 0 || named > MAX_DECIDE_ALBUMS {
            return Err(RequestsError::InvalidInput {
                message: format!("Name 1 to {MAX_DECIDE_ALBUMS} albums."),
            });
        }
        #[derive(Default)]
        struct Progress {
            approved: usize,
            rejected: usize,
            title: Option<(String, String)>,
        }
        let user = user_id.to_owned();
        let at = self.library.clock().now_ms();
        let notifications = self.library.notifications().clone();
        let chunk_counter = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let progress = Arc::new(Mutex::new(Progress::default()));
        let write_progress = Arc::clone(&progress);
        let write_result = self
            .library
            .db()
            .write_chunked(
                "requests.library_adds_decide",
                items,
                MAX_LIBRARY_ALBUMS,
                &CancelFlag::never(),
                move |chunk, tx| {
                    let chunk_idx =
                        chunk_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let mut chunk_approve = Vec::new();
                    let mut chunk_reject = Vec::new();
                    for item in chunk {
                        match item {
                            DecideItem::Approve(id) => chunk_approve.push(id.clone()),
                            DecideItem::Reject(id) => chunk_reject.push(id.clone()),
                        }
                    }
                    let (chunk_approved, declined) =
                        holdings::decide(tx, &user, &chunk_approve, &chunk_reject, at)?;
                    end_album_waits(tx, &user, &declined)?;
                    let chunk_rejected = declined.len();
                    let only = match (
                        approve_total,
                        reject_total,
                        chunk_approved,
                        chunk_rejected,
                        chunk_approve.as_slice(),
                        chunk_reject.as_slice(),
                    ) {
                        (1, _, 1, 0, [one], _) | (_, 1, 0, 1, _, [one]) => tx
                            .prepare_cached(sql::ALBUM_TITLE.text())?
                            .query_map(params![one], |row| {
                                Ok((one.clone(), row.get::<_, String>(0)?))
                            })?
                            .next()
                            .transpose()?,
                        _ => None,
                    };
                    if chunk_approved > 0
                        && notifications
                            .accepts(crate::notifications_port::NotificationEventKind::RequestReady)
                    {
                        notifications.record(
                            tx,
                            crate::notifications_port::NotificationEvent {
                                kind:
                                    crate::notifications_port::NotificationEventKind::RequestReady,
                                audience: crate::notifications_port::NotificationAudience::Users(
                                    vec![user.clone()],
                                ),
                                dedupe_key: format!(
                                    "request_ready:library_add:{user}:{at}:{chunk_idx}"
                                ),
                                payload: crate::notifications_port::NotificationPayload {
                                    subject: Some("library_add".to_owned()),
                                    title: (chunk_approved == 1)
                                        .then(|| only.as_ref().map(|(_, t)| t.clone()))
                                        .flatten(),
                                    count: Some(u32::try_from(chunk_approved).unwrap_or(u32::MAX)),
                                    ..Default::default()
                                },
                            },
                        )?;
                    }
                    if !declined.is_empty()
                        && notifications.accepts(
                            crate::notifications_port::NotificationEventKind::RequestDecided,
                        )
                    {
                        notifications.record(
                            tx,
                            crate::notifications_port::NotificationEvent {
                                kind:
                                    crate::notifications_port::NotificationEventKind::RequestDecided,
                                audience: crate::notifications_port::NotificationAudience::Users(
                                    vec![user.clone()],
                                ),
                                dedupe_key: format!(
                                    "request_decided:library_add:{user}:{at}:{chunk_idx}"
                                ),
                                payload: crate::notifications_port::NotificationPayload {
                                    subject: Some("library_add".to_owned()),
                                    title: (chunk_rejected == 1)
                                        .then(|| only.as_ref().map(|(_, t)| t.clone()))
                                        .flatten(),
                                    approved: Some(0),
                                    rejected: Some(
                                        u32::try_from(chunk_rejected).unwrap_or(u32::MAX),
                                    ),
                                    ..Default::default()
                                },
                            },
                        )?;
                    }
                    let mut state = write_progress
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.approved += chunk_approved;
                    state.rejected += chunk_rejected;
                    if let Some(found) = only {
                        state.title = Some(found);
                    }
                    Ok::<_, DbError>(())
                },
            )
            .await;
        let state = std::mem::take(
            &mut *progress
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let approved = u32::try_from(state.approved).unwrap_or(u32::MAX);
        let rejected = u32::try_from(state.rejected).unwrap_or(u32::MAX);
        let title = if (approved, rejected) == (1, 0) || (approved, rejected) == (0, 1) {
            state.title
        } else {
            None
        };
        if approved > 0 || rejected > 0 {
            let (album_id, album_title) = title.unzip();
            self.events.notify(
                user_id,
                UserNotice::LibraryChanged(LibraryChanged {
                    event_id: new_event_id(),
                    reason: LibraryChangeReason::AsksDecided,
                    added: approved,
                    declined: rejected,
                    album_id,
                    album_title,
                }),
            );
            self.events.approvals_changed();
        }
        match write_result {
            Ok(_) => {
                let decided = approved.saturating_add(rejected);
                Ok(CardDecisionResult {
                    approved,
                    rejected,
                    skipped: u32::try_from(named)
                        .unwrap_or(u32::MAX)
                        .saturating_sub(decided),
                })
            }
            Err(ChunkedError::Failed { error, .. }) => {
                Err(lane_error("requests.library_adds_decide", error))
            }
            Err(ChunkedError::Cancelled { .. }) => Err(RequestsError::internal(
                &"requests.library_adds_decide cancelled",
            )),
        }
    }

    /// One "Add from the server" card per person whose adds wait now and
    /// who asked for albums the server holds, oldest ask first.
    pub(super) async fn library_adds_cards(&self) -> Result<Vec<LibraryAddsCard>, RequestsError> {
        let rows: Vec<sql::LibraryAdd> = read(&self.library, "requests.library_adds", |conn| {
            conn.prepare_cached(sql::LIBRARY_ADDS.text())?
                .query_map([], sql::LibraryAdd::read)?
                .collect()
        })
        .await?;
        let mut cards: Vec<LibraryAddsCard> = Vec::new();
        for row in rows {
            let item = LibraryAddsItem {
                cover_url: format!("/api/v3/covers/album/{}?size=250", row.album_id),
                album_id: row.album_id,
                title: row.title,
                artist_name: row.artist_name,
                asked_at: rfc3339(row.asked_at),
                songs: row.songs.and_then(|songs| u32::try_from(songs).ok()),
            };
            match cards.last_mut() {
                Some(card) if card.user_id == row.user_id => card.items.push(item),
                _ => cards.push(LibraryAddsCard {
                    id: format!("adds:{}", row.user_id),
                    user_id: row.user_id,
                    requester_name: row.requester_name,
                    created_at: item.asked_at.clone(),
                    waiting: 0,
                    items: vec![item],
                }),
            }
        }
        for card in &mut cards {
            card.waiting = u32::try_from(card.items.len()).unwrap_or(u32::MAX);
        }
        cards.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(cards)
    }

    /// How many people have an "Add from the server" card.
    pub(super) async fn library_adds_people(&self) -> Result<u32, RequestsError> {
        read(&self.library, "requests.library_adds_people", |conn| {
            conn.prepare_cached(sql::LIBRARY_ADDS_PEOPLE.text())?
                .query_row([], |row| row.get::<_, u32>(0))
        })
        .await
    }
}

//! SQLite store for `app_page_layouts` and `app_shared_page_layouts`.

use std::collections::HashSet;
use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::layouts::PageKey;
use rusqlite::{OptionalExtension as _, params};

use super::models::{BoardItem, CustomWidgetConfig, PageLayoutDocument};
use super::service::LayoutError;
use super::sql::{self, EffectiveRow, LiveSourceRow, SharedWithCountRow, StoredLayoutRow};
use super::validate::decode_lenient;

/// One stored personal or shared layout snapshot read from SQLite.
#[derive(Debug, Clone)]
pub struct StoredRow {
    pub revision: i64,
    pub document_json: String,
    pub updated_at: i64,
}

/// Combined snapshot of a user's personal row and the shared house row for one page.
#[derive(Debug, Clone)]
pub struct EffectiveStored {
    pub personal: Option<StoredRow>,
    pub shared: Option<StoredRow>,
    pub listenbrainz_linked: bool,
}

/// Shared house layout snapshot together with how many users hold personal overrides.
#[derive(Debug, Clone)]
pub struct SharedStored {
    pub row: Option<StoredRow>,
    pub updated_by_user_id: Option<String>,
    pub personal_override_count: u64,
    pub listenbrainz_linked: bool,
}

/// Outcome of saving a personal layout.
#[derive(Debug, Clone, Copy)]
pub struct SavedPersonal {
    pub revision: i64,
    pub shared_revision: i64,
    pub updated_at: i64,
    pub listenbrainz_linked: bool,
}

/// Outcome of saving a shared house layout.
#[derive(Debug, Clone, Copy)]
pub struct SavedShared {
    pub revision: i64,
    pub updated_at: i64,
    pub personal_override_count: u64,
    pub listenbrainz_linked: bool,
}

/// Outcome of deleting a shared house layout.
#[derive(Debug, Clone, Copy)]
pub struct DeletedShared {
    pub personal_override_count: u64,
    pub listenbrainz_linked: bool,
}

/// Outcome of clearing all users' personal layouts for a page.
#[derive(Debug, Clone, Copy)]
pub struct ResetAllResult {
    pub cleared_users: u64,
    pub shared_revision: i64,
}

/// Unique custom-widget references collected from a layout document for batched
/// `SourceGone` resolution.
#[derive(Debug, Default)]
pub struct SourceRefs {
    pub playlist_ids: Vec<String>,
    pub smart_playlist_ids: Vec<String>,
    pub artist_ids: Vec<String>,
}

impl SourceRefs {
    /// Collect every unique playlist, smart playlist, and artist reference
    /// appearing in `doc.items`.
    #[must_use]
    pub fn collect(doc: &PageLayoutDocument) -> Self {
        let mut playlists = HashSet::new();
        let mut smart_playlists = HashSet::new();
        let mut artists = HashSet::new();
        for item in &doc.items {
            let BoardItem::Custom { config, .. } = item else {
                continue;
            };
            match config {
                CustomWidgetConfig::PlaylistShelf { playlist_ids, .. } => {
                    playlists.extend(playlist_ids.iter().cloned());
                }
                CustomWidgetConfig::SmartPlaylistShelf {
                    smart_playlist_ids, ..
                } => {
                    smart_playlists.extend(smart_playlist_ids.iter().cloned());
                }
                CustomWidgetConfig::ArtistSpotlight { artist_id, .. } => {
                    artists.insert(artist_id.clone());
                }
                _ => {}
            }
        }
        Self {
            playlist_ids: playlists.into_iter().collect(),
            smart_playlist_ids: smart_playlists.into_iter().collect(),
            artist_ids: artists.into_iter().collect(),
        }
    }

    /// True when the document has no custom widget references to check.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.playlist_ids.is_empty()
            && self.smart_playlist_ids.is_empty()
            && self.artist_ids.is_empty()
    }
}

/// Live reference sets resolved in a single batched SQLite read.
#[derive(Debug, Default)]
pub struct LiveSources {
    pub playlists: HashSet<String>,
    pub smart_playlists: HashSet<String>,
    pub artists: HashSet<String>,
}

/// Persistence layer over `app_page_layouts` and `app_shared_page_layouts`.
#[derive(Clone)]
pub struct LayoutStore {
    db: Db,
    clock: Arc<dyn Clock>,
}

impl LayoutStore {
    /// Build over the shared database and kernel clock.
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    /// Read caller's personal row, the shared house row, and ListenBrainz link
    /// status in one SQLite read.
    pub async fn read_effective(
        &self,
        user_id: &str,
        page: PageKey,
    ) -> Result<EffectiveStored, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .read("layouts.read_effective", move |conn| {
                let row = conn
                    .prepare_cached(sql::GET_EFFECTIVE.text())?
                    .query_row(params![user_id, page], EffectiveRow::read)?;
                Ok(effective_from_row(row))
            })
            .await
    }

    /// Read the shared house layout, personal override count, and admin
    /// ListenBrainz link status in one SQLite read.
    pub async fn read_shared(
        &self,
        admin_user_id: &str,
        page: PageKey,
    ) -> Result<SharedStored, DbError> {
        let admin_user_id = admin_user_id.to_owned();
        self.db
            .read("layouts.read_shared", move |conn| {
                let row = conn
                    .prepare_cached(sql::GET_SHARED_WITH_COUNT.text())?
                    .query_row(params![page, admin_user_id], SharedWithCountRow::read)?;
                let stored = match (row.revision, row.document_json, row.updated_at) {
                    (Some(revision), Some(document_json), Some(updated_at)) => Some(StoredRow {
                        revision,
                        document_json,
                        updated_at: updated_at.0,
                    }),
                    _ => None,
                };
                Ok(SharedStored {
                    row: stored,
                    updated_by_user_id: row.updated_by_user_id,
                    personal_override_count: u64::try_from(row.personal_override_count)
                        .unwrap_or(0),
                    listenbrainz_linked: row.listenbrainz_linked,
                })
            })
            .await
    }

    /// Batch-check which referenced playlists, smart playlists, and artists are
    /// still live for `viewer_user_id` in a single `UNION ALL` snapshot query.
    /// Returns immediately with zero DB hits when `refs` is empty.
    pub async fn check_live_sources(
        &self,
        viewer_user_id: &str,
        shared_playlist_rules: bool,
        refs: SourceRefs,
    ) -> Result<LiveSources, DbError> {
        if refs.is_empty() {
            return Ok(LiveSources::default());
        }
        let viewer_user_id = viewer_user_id.to_owned();
        let playlists_json =
            serde_json::to_string(&refs.playlist_ids).unwrap_or_else(|_| "[]".to_owned());
        let smart_json =
            serde_json::to_string(&refs.smart_playlist_ids).unwrap_or_else(|_| "[]".to_owned());
        let artists_json =
            serde_json::to_string(&refs.artist_ids).unwrap_or_else(|_| "[]".to_owned());
        self.db
            .read("layouts.check_live_sources", move |conn| {
                // Single `UNION ALL` statement so every source check sees one consistent snapshot.
                let mut stmt = conn.prepare_cached(sql::CHECK_LIVE_SOURCES.text())?;
                let rows = stmt.query_map(
                    params![
                        &viewer_user_id,
                        shared_playlist_rules,
                        &playlists_json,
                        &smart_json,
                        &artists_json,
                    ],
                    LiveSourceRow::read,
                )?;
                let mut live = LiveSources::default();
                for row in rows {
                    let row = row?;
                    match row.kind.as_str() {
                        "playlist" => {
                            live.playlists.insert(row.id);
                        }
                        "smart_playlist" => {
                            live.smart_playlists.insert(row.id);
                        }
                        "artist" => {
                            live.artists.insert(row.id);
                        }
                        _ => {}
                    }
                }
                Ok::<_, DbError>(live)
            })
            .await
    }

    /// Atomically verify optimistic revision, check role and visibility on
    /// newly added items only, and persist the caller's personal layout.
    pub async fn save_personal(
        &self,
        user_id: &str,
        page: PageKey,
        expected_revision: i64,
        document: PageLayoutDocument,
        document_json: String,
        is_admin: bool,
        inherit_shared_baseline: bool,
    ) -> Result<SavedPersonal, LayoutError> {
        let user_id = user_id.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "layouts.save_personal", move |tx| {
                let existing = tx
                    .prepare_cached(sql::GET_USER_LAYOUT.text())?
                    .query_row(params![&user_id, page], StoredLayoutRow::read)
                    .optional()?;
                let current_revision = existing.as_ref().map_or(0, |row| row.revision);
                if expected_revision != current_revision {
                    return Err(LayoutError::StaleRevision { current_revision });
                }

                let baseline = match &existing {
                    Some(row) => Some(decode_lenient(page, &row.document_json).document),
                    None if inherit_shared_baseline => tx
                        .prepare_cached(sql::GET_SHARED_DOCUMENT.text())?
                        .query_row(params![page], |row| row.get::<_, String>(0))
                        .optional()?
                        .map(|raw| decode_lenient(page, &raw).document),
                    None => None,
                };
                let prior = PriorRefs::from_doc(baseline.as_ref());

                for item in &document.items {
                    let BoardItem::Custom { id, config, .. } = item else {
                        continue;
                    };
                    match config {
                        CustomWidgetConfig::AdminDownloads { .. } => {
                            if !is_admin && !prior.admin_download_ids.contains(id) {
                                return Err(LayoutError::AdminWidgetForbidden {
                                    item_id: id.clone(),
                                });
                            }
                        }
                        CustomWidgetConfig::PlaylistShelf { playlist_ids, .. } => {
                            for pid in playlist_ids {
                                if prior.playlist_ids.contains(pid) {
                                    continue;
                                }
                                let readable = tx
                                    .prepare_cached(sql::CHECK_PLAYLIST_READABLE.text())?
                                    .query_row(params![&user_id, pid], |_| Ok(()))
                                    .optional()?
                                    .is_some();
                                if !readable {
                                    return Err(LayoutError::InvalidWidgetReference {
                                        message: "One or more selected playlists are not available."
                                            .to_owned(),
                                        item_id: id.clone(),
                                    });
                                }
                            }
                        }
                        CustomWidgetConfig::SmartPlaylistShelf {
                            smart_playlist_ids, ..
                        } => {
                            for spid in smart_playlist_ids {
                                if prior.smart_playlist_ids.contains(spid) {
                                    continue;
                                }
                                let owned = tx
                                    .prepare_cached(sql::CHECK_SMART_PLAYLIST_OWNER.text())?
                                    .query_row(params![&user_id, spid], |_| Ok(()))
                                    .optional()?
                                    .is_some();
                                if !owned {
                                    return Err(LayoutError::InvalidWidgetReference {
                                        message:
                                            "One or more selected smart playlists are not available."
                                                .to_owned(),
                                        item_id: id.clone(),
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }

                let revision = if expected_revision == 0 {
                    tx.execute(
                        sql::INSERT_USER_LAYOUT.text(),
                        params![&user_id, page, &document_json, Millis(now)],
                    )?;
                    1
                } else {
                    let updated = tx.execute(
                        sql::UPDATE_USER_LAYOUT.text(),
                        params![
                            &user_id,
                            page,
                            &document_json,
                            Millis(now),
                            expected_revision
                        ],
                    )?;
                    if updated == 0 {
                        return Err(LayoutError::StaleRevision { current_revision });
                    }
                    expected_revision + 1
                };

                let shared_revision = tx
                    .prepare_cached(sql::GET_SHARED_REVISION.text())?
                    .query_row(params![page], |row| row.get::<_, i64>(0))
                    .optional()?
                    .unwrap_or(0);
                let listenbrainz_linked: bool = tx
                    .prepare_cached(sql::LISTENBRAINZ_LINKED.text())?
                    .query_row(params![&user_id], |row| row.get(0))?;

                Ok(SavedPersonal {
                    revision,
                    shared_revision,
                    updated_at: now,
                    listenbrainz_linked,
                })
            })
            .await
    }

    /// Delete caller's personal row and return the post-delete effective snapshot.
    pub async fn delete_personal(
        &self,
        user_id: &str,
        page: PageKey,
    ) -> Result<EffectiveStored, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .write(Lane::Foreground, "layouts.delete_personal", move |tx| {
                tx.execute(sql::DELETE_USER_LAYOUT.text(), params![&user_id, page])?;
                let row = tx
                    .prepare_cached(sql::GET_EFFECTIVE.text())?
                    .query_row(params![&user_id, page], EffectiveRow::read)?;
                Ok::<_, DbError>(effective_from_row(row))
            })
            .await
    }

    /// Atomically verify optimistic revision, check shareability on newly added
    /// playlists (plus reject personal smart-playlist shelves), and save the
    /// shared house layout.
    pub async fn save_shared(
        &self,
        admin_user_id: &str,
        page: PageKey,
        expected_revision: i64,
        document: PageLayoutDocument,
        document_json: String,
    ) -> Result<SavedShared, LayoutError> {
        let admin_user_id = admin_user_id.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "layouts.save_shared", move |tx| {
                let existing = tx
                    .prepare_cached(sql::GET_SHARED_LAYOUT.text())?
                    .query_row(params![page], StoredLayoutRow::read)
                    .optional()?;
                let current_revision = existing.as_ref().map_or(0, |row| row.revision);
                if expected_revision != current_revision {
                    return Err(LayoutError::StaleRevision { current_revision });
                }

                let baseline = existing
                    .as_ref()
                    .map(|row| decode_lenient(page, &row.document_json).document);
                let prior = PriorRefs::from_doc(baseline.as_ref());

                for item in &document.items {
                    let BoardItem::Custom { id, config, .. } = item else {
                        continue;
                    };
                    match config {
                        CustomWidgetConfig::SmartPlaylistShelf { .. } => {
                            return Err(LayoutError::PrivateWidgetNotShared {
                                message: "Smart playlists are personal and cannot be saved to the shared house layout.".to_owned(),
                                item_id: id.clone(),
                            });
                        }
                        CustomWidgetConfig::PlaylistShelf { playlist_ids, .. } => {
                            for pid in playlist_ids {
                                if prior.playlist_ids.contains(pid) {
                                    continue;
                                }
                                let eligible = tx
                                    .prepare_cached(sql::CHECK_PLAYLIST_SHARED_ELIGIBLE.text())?
                                    .query_row(params![pid], |row| row.get::<_, bool>(0))
                                    .optional()?;
                                match eligible {
                                    Some(true) => {}
                                    Some(false) => {
                                        return Err(LayoutError::PrivateWidgetNotShared {
                                            message: "Only public playlists can be saved to the shared house layout.".to_owned(),
                                            item_id: id.clone(),
                                        });
                                    }
                                    None => {
                                        return Err(LayoutError::InvalidWidgetReference {
                                            message: "One or more selected playlists were not found.".to_owned(),
                                            item_id: id.clone(),
                                        });
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }

                let revision = if expected_revision == 0 {
                    tx.execute(
                        sql::INSERT_SHARED_LAYOUT.text(),
                        params![page, &document_json, Millis(now), &admin_user_id],
                    )?;
                    1
                } else {
                    let updated = tx.execute(
                        sql::UPDATE_SHARED_LAYOUT.text(),
                        params![
                            page,
                            &document_json,
                            Millis(now),
                            &admin_user_id,
                            expected_revision
                        ],
                    )?;
                    if updated == 0 {
                        return Err(LayoutError::StaleRevision { current_revision });
                    }
                    expected_revision + 1
                };

                let personal_override_count: i64 = tx
                    .prepare_cached(sql::COUNT_USER_LAYOUTS.text())?
                    .query_row(params![page], |row| row.get(0))?;
                let listenbrainz_linked: bool = tx
                    .prepare_cached(sql::LISTENBRAINZ_LINKED.text())?
                    .query_row(params![&admin_user_id], |row| row.get(0))?;

                Ok(SavedShared {
                    revision,
                    updated_at: now,
                    personal_override_count: u64::try_from(personal_override_count).unwrap_or(0),
                    listenbrainz_linked,
                })
            })
            .await
    }

    /// Delete the shared house layout row and return the current personal override count.
    pub async fn delete_shared(
        &self,
        admin_user_id: &str,
        page: PageKey,
    ) -> Result<DeletedShared, DbError> {
        let admin_user_id = admin_user_id.to_owned();
        self.db
            .write(Lane::Foreground, "layouts.delete_shared", move |tx| {
                tx.execute(sql::DELETE_SHARED_LAYOUT.text(), params![page])?;
                let count: i64 = tx
                    .prepare_cached(sql::COUNT_USER_LAYOUTS.text())?
                    .query_row(params![page], |row| row.get(0))?;
                let listenbrainz_linked: bool = tx
                    .prepare_cached(sql::LISTENBRAINZ_LINKED.text())?
                    .query_row(params![&admin_user_id], |row| row.get(0))?;
                Ok::<_, DbError>(DeletedShared {
                    personal_override_count: u64::try_from(count).unwrap_or(0),
                    listenbrainz_linked,
                })
            })
            .await
    }

    /// Delete every user's personal layout row for `page` and report the count
    /// plus current shared revision.
    pub async fn reset_all_personal(&self, page: PageKey) -> Result<ResetAllResult, DbError> {
        self.db
            .write(Lane::Foreground, "layouts.reset_all", move |tx| {
                let cleared = tx.execute(sql::DELETE_ALL_USER_LAYOUTS.text(), params![page])?;
                let shared_revision = tx
                    .prepare_cached(sql::GET_SHARED_REVISION.text())?
                    .query_row(params![page], |row| row.get::<_, i64>(0))
                    .optional()?
                    .unwrap_or(0);
                Ok::<_, DbError>(ResetAllResult {
                    cleared_users: u64::try_from(cleared).unwrap_or(u64::MAX),
                    shared_revision,
                })
            })
            .await
    }
}

fn effective_from_row(row: EffectiveRow) -> EffectiveStored {
    let personal = match (
        row.personal_revision,
        row.personal_document_json,
        row.personal_updated_at,
    ) {
        (Some(revision), Some(document_json), Some(updated_at)) => Some(StoredRow {
            revision,
            document_json,
            updated_at: updated_at.0,
        }),
        _ => None,
    };
    let shared = match (
        row.shared_revision,
        row.shared_document_json,
        row.shared_updated_at,
    ) {
        (Some(revision), Some(document_json), Some(updated_at)) => Some(StoredRow {
            revision,
            document_json,
            updated_at: updated_at.0,
        }),
        _ => None,
    };
    EffectiveStored {
        personal,
        shared,
        listenbrainz_linked: row.listenbrainz_linked,
    }
}

/// References already present in the caller's previous layout document so
/// rearranging or saving unaffected slots never fails when an older playlist
/// was later deleted or an admin was demoted.
#[derive(Default)]
struct PriorRefs {
    playlist_ids: HashSet<String>,
    smart_playlist_ids: HashSet<String>,
    admin_download_ids: HashSet<String>,
}

impl PriorRefs {
    fn from_doc(doc: Option<&PageLayoutDocument>) -> Self {
        let Some(doc) = doc else {
            return Self::default();
        };
        let mut refs = Self::default();
        for item in &doc.items {
            let BoardItem::Custom { id, config, .. } = item else {
                continue;
            };
            match config {
                CustomWidgetConfig::PlaylistShelf { playlist_ids, .. } => {
                    refs.playlist_ids.extend(playlist_ids.iter().cloned());
                }
                CustomWidgetConfig::SmartPlaylistShelf {
                    smart_playlist_ids, ..
                } => {
                    refs.smart_playlist_ids
                        .extend(smart_playlist_ids.iter().cloned());
                }
                CustomWidgetConfig::AdminDownloads { .. } => {
                    refs.admin_download_ids.insert(id.clone());
                }
                _ => {}
            }
        }
        refs
    }
}

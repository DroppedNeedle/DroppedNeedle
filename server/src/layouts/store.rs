//! SQLite store for `app_page_layouts` and `app_shared_page_layouts`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use droppedneedle_auth::Principal;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::layouts::PageKey;
use droppedneedle_kernel::runtime_config::sections::CodeCardsPolicy;
use droppedneedle_library::sound::RawSoundLayoutStats;
use rusqlite::{OptionalExtension as _, params};

use super::models::{
    BoardItem, CustomWidgetConfig, LayoutStatMetricsResponse, PageLayoutDocument, WidgetWidth,
};
use super::service::LayoutError;
use super::sql::{
    self, CardMetaRow, EffectiveRow, LiveCardRow, LiveSourceRow, SharedWithCountRow,
    StoredLayoutRow,
};
use super::validate::decode_lenient;
use crate::cards::models::{
    CardCapabilities, CustomCardScope, MAX_CODE_CARDS_PER_BOARD, ResolvedCardMeta, card_runs_code,
};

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

/// Unique custom-widget and card references collected from a layout document
/// for batched availability resolution.
#[derive(Debug, Default)]
pub struct SourceRefs {
    pub playlist_ids: Vec<String>,
    pub smart_playlist_ids: Vec<String>,
    pub artist_ids: Vec<String>,
    pub card_ids: Vec<String>,
}

impl SourceRefs {
    /// Collect every unique playlist, smart playlist, artist, and custom card
    /// reference appearing in `doc.items`.
    #[must_use]
    pub fn collect(doc: &PageLayoutDocument) -> Self {
        let mut playlists = HashSet::new();
        let mut smart_playlists = HashSet::new();
        let mut artists = HashSet::new();
        let mut cards = HashSet::new();
        for item in &doc.items {
            match item {
                BoardItem::Custom { config, .. } => match config {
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
                },
                BoardItem::Card { card_id, .. } => {
                    cards.insert(card_id.clone());
                }
                BoardItem::Builtin { .. } => {}
            }
        }
        Self {
            playlist_ids: playlists.into_iter().collect(),
            smart_playlist_ids: smart_playlists.into_iter().collect(),
            artist_ids: artists.into_iter().collect(),
            card_ids: cards.into_iter().collect(),
        }
    }

    /// True when the document has no custom widget or card references to check.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.playlist_ids.is_empty()
            && self.smart_playlist_ids.is_empty()
            && self.artist_ids.is_empty()
            && self.card_ids.is_empty()
    }
}

/// Live reference sets and resolved card metadata fetched in one SQLite snapshot.
#[derive(Debug, Default)]
pub struct LiveSources {
    pub playlists: HashSet<String>,
    pub smart_playlists: HashSet<String>,
    pub artists: HashSet<String>,
    pub cards: HashMap<String, ResolvedCardMeta>,
}

type GlobalStatMetricsCache = Arc<Mutex<Option<(u64, bool, RawSoundLayoutStats)>>>;

/// Persistence layer over `app_page_layouts` and `app_shared_page_layouts`.
#[derive(Clone)]
pub struct LayoutStore {
    db: Db,
    commits: tokio::sync::watch::Receiver<u64>,
    global_stats_cache: GlobalStatMetricsCache,
    clock: Arc<dyn Clock>,
}

impl LayoutStore {
    /// Build over the shared database and kernel clock.
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        let commits = db.commits();
        Self {
            db,
            commits,
            global_stats_cache: Arc::default(),
            clock,
        }
    }

    /// View-scoped sound and mastering figures for Home `stat_ticket` metrics,
    /// executed directly on the long-read pool with commit-generation caching
    /// of server-wide aggregates so 100k-track libraries never re-scan on every
    /// Home load.
    pub async fn stat_metrics(
        &self,
        caller: &Principal,
        sound_enabled: bool,
    ) -> Result<LayoutStatMetricsResponse, LayoutError> {
        let gen_before = *self.commits.borrow();
        let cached_global = self
            .global_stats_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .filter(|(g, enabled, _)| *g == gen_before && *enabled == sound_enabled)
            .map(|(_, _, stats)| stats);
        let caller = caller.clone();
        let (stats, fresh_global) = self
            .db
            .read_long_async("layouts.stat_metrics", move |conn| {
                droppedneedle_library::sound::stat_metrics_for_principal_with_global_on(
                    conn,
                    &caller,
                    sound_enabled,
                    cached_global,
                )
                .map_err(DbError::from)
            })
            .await?;
        if let Some(global) = fresh_global {
            let mut guard = self
                .global_stats_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.is_none_or(|(g, _, _)| gen_before >= g) {
                *guard = Some((gen_before, sound_enabled, global));
            }
        }
        Ok(LayoutStatMetricsResponse {
            verified_lossless: stats.verified_lossless,
            mean_dr: stats.mean_dr,
            sound_analysed: stats.sound_analysed,
            audio_health_issues: stats.audio_health_issues,
        })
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

    /// Batch-check which referenced playlists, smart playlists, artists, and
    /// custom cards are still live for `viewer_user_id` in one SQLite snapshot.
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
        let has_widget_sources = !refs.playlist_ids.is_empty()
            || !refs.smart_playlist_ids.is_empty()
            || !refs.artist_ids.is_empty();
        let has_cards = !refs.card_ids.is_empty();
        let playlists_json =
            serde_json::to_string(&refs.playlist_ids).unwrap_or_else(|_| "[]".to_owned());
        let smart_json =
            serde_json::to_string(&refs.smart_playlist_ids).unwrap_or_else(|_| "[]".to_owned());
        let artists_json =
            serde_json::to_string(&refs.artist_ids).unwrap_or_else(|_| "[]".to_owned());
        let cards_json = serde_json::to_string(&refs.card_ids).unwrap_or_else(|_| "[]".to_owned());
        self.db
            .read("layouts.check_live_sources", move |conn| {
                // Widget source checks and custom card metadata share one read
                // snapshot so a layout's availability flags are mutually consistent.
                let mut live = LiveSources::default();
                if has_widget_sources {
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
                }
                if has_cards {
                    let mut stmt = conn.prepare_cached(sql::RESOLVE_LIVE_CARDS.text())?;
                    let rows = stmt.query_map(
                        params![&viewer_user_id, shared_playlist_rules, &cards_json],
                        LiveCardRow::read,
                    )?;
                    for row in rows {
                        let row = row?;
                        let capabilities =
                            decode_card_capabilities_lenient(&row.id, &row.capabilities_json);
                        live.cards.insert(
                            row.id.clone(),
                            ResolvedCardMeta {
                                id: row.id,
                                scope: row.scope,
                                kind: row.kind,
                                stock: row.stock,
                                title: row.title,
                                content_hash: row.content_hash,
                                capabilities,
                            },
                        );
                    }
                }
                Ok::<_, DbError>(live)
            })
            .await
    }

    /// Atomically verify optimistic revision, check role, policy, stock, and
    /// visibility on placed widgets and cards, and persist the caller's
    /// personal layout.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_personal(
        &self,
        user_id: &str,
        page: PageKey,
        expected_revision: i64,
        document: PageLayoutDocument,
        document_json: String,
        is_admin: bool,
        inherit_shared_baseline: bool,
        code_cards_policy: CodeCardsPolicy,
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

                let shared_doc = if inherit_shared_baseline {
                    tx.prepare_cached(sql::GET_SHARED_DOCUMENT.text())?
                        .query_row(params![page], |row| row.get::<_, String>(0))
                        .optional()?
                        .map(|raw| decode_lenient(page, &raw).document)
                } else {
                    None
                };
                let active_house_card_ids: HashSet<String> = shared_doc
                    .as_ref()
                    .map(|doc| {
                        doc.items
                            .iter()
                            .filter_map(|item| match item {
                                BoardItem::Card { card_id, .. } => Some(card_id.clone()),
                                _ => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let baseline = match &existing {
                    Some(row) => Some(decode_lenient(page, &row.document_json).document),
                    None => shared_doc,
                };
                let prior = PriorRefs::from_doc(baseline.as_ref());

                let mut code_card_spots: u32 = 0;

                for item in &document.items {
                    match item {
                        BoardItem::Builtin { .. } => {}
                        BoardItem::Custom { id, config, .. } => match config {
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
                                            message:
                                                "One or more selected playlists are not available."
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
                        },
                        BoardItem::Card {
                            id,
                            card_id,
                            width,
                            rows,
                            ..
                        } => {
                            let is_prior = prior.has_card_spot(id, card_id);
                            let unchanged_geometry =
                                prior.is_unchanged_card_spot(id, card_id, *width, *rows);
                            let card = tx
                                .prepare_cached(sql::GET_CARD_META_BY_ID.text())?
                                .query_row(params![card_id], CardMetaRow::read)
                                .optional()?;
                            let Some(card) = card else {
                                if !is_prior {
                                    return Err(LayoutError::InvalidWidgetReference {
                                        message: "Selected custom card was not found.".to_owned(),
                                        item_id: id.clone(),
                                    });
                                }
                                continue;
                            };
                            if !is_prior {
                                let readable = card.scope == CustomCardScope::House
                                    || card.owner_user_id.as_deref() == Some(user_id.as_str());
                                if !readable {
                                    return Err(LayoutError::InvalidWidgetReference {
                                        message: "Selected custom card is not available."
                                            .to_owned(),
                                        item_id: id.clone(),
                                    });
                                }
                            }
                            let capabilities =
                                decode_card_capabilities_lenient(&card.id, &card.capabilities_json);
                            if !unchanged_geometry {
                                validate_card_spot_geometry(id, &card, &capabilities, *width, *rows)?;
                            }
                            if card_runs_code(card.kind, &capabilities) {
                                code_card_spots += 1;
                                if code_card_spots > MAX_CODE_CARDS_PER_BOARD {
                                    return Err(LayoutError::InvalidLayout {
                                        message: format!(
                                            "A board may hold at most {MAX_CODE_CARDS_PER_BOARD} code cards."
                                        ),
                                        item_id: Some(id.clone()),
                                    });
                                }
                                if !is_prior {
                                    let allowed = match card.scope {
                                        CustomCardScope::Personal => {
                                            code_cards_policy.allows_author(is_admin)
                                        }
                                        CustomCardScope::House => {
                                            code_cards_policy != CodeCardsPolicy::Off
                                                && (code_cards_policy.allows_author(is_admin)
                                                    || active_house_card_ids.contains(card_id))
                                        }
                                    };
                                    if !allowed {
                                        return Err(LayoutError::CodeCardsForbidden {
                                            item_id: id.clone(),
                                        });
                                    }
                                }
                            }
                        }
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
    /// playlists and custom cards (refusing personal cards and smart playlists),
    /// and save the shared house layout.
    pub async fn save_shared(
        &self,
        admin_user_id: &str,
        page: PageKey,
        expected_revision: i64,
        document: PageLayoutDocument,
        document_json: String,
        code_cards_policy: CodeCardsPolicy,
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

                let mut code_card_spots: u32 = 0;

                for item in &document.items {
                    match item {
                        BoardItem::Builtin { .. } => {}
                        BoardItem::Custom { id, config, .. } => match config {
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
                        },
                        BoardItem::Card {
                            id,
                            card_id,
                            width,
                            rows,
                            ..
                        } => {
                            let is_prior = prior.has_card_spot(id, card_id);
                            let unchanged_geometry =
                                prior.is_unchanged_card_spot(id, card_id, *width, *rows);
                            let card = tx
                                .prepare_cached(sql::GET_CARD_META_BY_ID.text())?
                                .query_row(params![card_id], CardMetaRow::read)
                                .optional()?;
                            let Some(card) = card else {
                                if !is_prior {
                                    return Err(LayoutError::InvalidWidgetReference {
                                        message: "Selected custom card was not found.".to_owned(),
                                        item_id: id.clone(),
                                    });
                                }
                                continue;
                            };
                            if card.scope != CustomCardScope::House {
                                return Err(LayoutError::PrivateWidgetNotShared {
                                    message: "Only house cards can be saved to the shared house layout."
                                        .to_owned(),
                                    item_id: id.clone(),
                                });
                            }
                            let capabilities =
                                decode_card_capabilities_lenient(&card.id, &card.capabilities_json);
                            if !unchanged_geometry {
                                validate_card_spot_geometry(id, &card, &capabilities, *width, *rows)?;
                            }
                            if card_runs_code(card.kind, &capabilities) {
                                code_card_spots += 1;
                                if code_card_spots > MAX_CODE_CARDS_PER_BOARD {
                                    return Err(LayoutError::InvalidLayout {
                                        message: format!(
                                            "A board may hold at most {MAX_CODE_CARDS_PER_BOARD} code cards."
                                        ),
                                        item_id: Some(id.clone()),
                                    });
                                }
                                if !is_prior && code_cards_policy == CodeCardsPolicy::Off {
                                    return Err(LayoutError::CodeCardsForbidden {
                                        item_id: id.clone(),
                                    });
                                }
                            }
                        }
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

fn decode_card_capabilities_lenient(card_id: &str, raw: &str) -> CardCapabilities {
    match serde_json::from_str::<CardCapabilities>(raw) {
        Ok(capabilities) => capabilities,
        Err(err) => {
            tracing::warn!(
                card_id = %card_id,
                error = %err,
                "stored card capabilities_json failed to decode; using default"
            );
            CardCapabilities::default()
        }
    }
}

fn validate_card_spot_geometry(
    item_id: &str,
    card: &CardMetaRow,
    capabilities: &CardCapabilities,
    width: WidgetWidth,
    rows: Option<u8>,
) -> Result<(), LayoutError> {
    if width == WidgetWidth::Full && !card.stock.allows_full_width() {
        return Err(LayoutError::InvalidLayout {
            message: "Full-width cards cannot use paper or torn stock.".to_owned(),
            item_id: Some(item_id.to_owned()),
        });
    }
    if !capabilities.sizes.is_empty() && !capabilities.sizes.contains(&width) {
        return Err(LayoutError::InvalidLayout {
            message: format!("Width '{}' is not supported by this card.", width.as_str()),
            item_id: Some(item_id.to_owned()),
        });
    }
    let effective_rows = rows.unwrap_or(1);
    if !capabilities.rows.is_empty() && !capabilities.rows.contains(&effective_rows) {
        return Err(LayoutError::InvalidLayout {
            message: format!("Row height {effective_rows} is not supported by this card."),
            item_id: Some(item_id.to_owned()),
        });
    }
    Ok(())
}

/// Baseline geometry of a custom card spot already on the board, so later card
/// edits narrowing `stock`, `sizes`, or `rows` never block unrelated layout saves.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PriorCardSpot {
    card_id: String,
    width: WidgetWidth,
    rows: u8,
}

/// References already present in the caller's previous layout document so
/// rearranging or saving unaffected slots never fails when an older playlist
/// was later deleted, an admin was demoted, or a placed card's stock/sizes changed.
#[derive(Default)]
struct PriorRefs {
    playlist_ids: HashSet<String>,
    smart_playlist_ids: HashSet<String>,
    admin_download_ids: HashSet<String>,
    card_spots: HashMap<String, PriorCardSpot>,
}

impl PriorRefs {
    fn from_doc(doc: Option<&PageLayoutDocument>) -> Self {
        let Some(doc) = doc else {
            return Self::default();
        };
        let mut refs = Self::default();
        for item in &doc.items {
            match item {
                BoardItem::Custom { id, config, .. } => match config {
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
                },
                BoardItem::Card {
                    id,
                    card_id,
                    width,
                    rows,
                    ..
                } => {
                    refs.card_spots.insert(
                        id.clone(),
                        PriorCardSpot {
                            card_id: card_id.clone(),
                            width: *width,
                            rows: rows.unwrap_or(1),
                        },
                    );
                }
                BoardItem::Builtin { .. } => {}
            }
        }
        refs
    }

    fn has_card_spot(&self, item_id: &str, card_id: &str) -> bool {
        self.card_spots
            .get(item_id)
            .is_some_and(|spot| spot.card_id == card_id)
    }

    fn is_unchanged_card_spot(
        &self,
        item_id: &str,
        card_id: &str,
        width: WidgetWidth,
        rows: Option<u8>,
    ) -> bool {
        self.card_spots.get(item_id).is_some_and(|spot| {
            spot.card_id == card_id && spot.width == width && spot.rows == rows.unwrap_or(1)
        })
    }
}

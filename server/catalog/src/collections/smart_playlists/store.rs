//! Storage and single-snapshot summary evaluation for saved smart playlists.
//! Every statement takes the caller's id, including updates and deletes.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::{
    clock::Clock,
    db::{Db, DbError, Lane},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::cache::{CachedSummary, CoverCandidate, UserSmartSnapshot};
use super::sql;
use crate::collections::{db::StoreError, error::CollectionsError};
use crate::local::view::kept::kept_rows;
use crate::local::view::{LibraryView, Seen};
use crate::local::{
    models::ListOrder,
    rules::{
        MAX_PLAYLIST_LIMIT, MIN_PLAYLIST_LIMIT, RatingOperator, SmartPlaylistSort, TrackRule,
        TrackRuleGroup,
        plan::{SmartPlan, plan_track_rules_with_artists, resolve_artists_on_conn},
        summary::evaluate_smart_playlist_summary,
    },
};
use rusqlite::types::Value;

/// Maximum saved smart playlists per user, keeping list reads bounded.
pub(super) const MAX_SMART_PLAYLISTS: i64 = 100;

/// Offload snapshot evaluation to `Db::read_long_async` when a listener has
/// more than this many saved smart playlists (or any playlist uses a `Catalog` walk).
const LONG_READ_PLAYLIST_THRESHOLD: usize = 8;

/// Retention window for deleted create-key tombstones before opportunistic pruning.
const DELETED_CREATE_KEY_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Stored definition of one smart playlist without computed track count or covers.
#[derive(Debug, Clone)]
pub(super) struct SmartPlaylistDef {
    pub id: String,
    pub name: String,
    pub revision: i64,
    pub rule_group: TrackRuleGroup,
    pub sort: SmartPlaylistSort,
    pub order: ListOrder,
    pub limit: Option<u32>,
}

/// Validated write payload for creating or replacing a smart playlist.
pub(super) struct SavePayload {
    pub name: String,
    pub rule_group: TrackRuleGroup,
    pub sort: SmartPlaylistSort,
    pub order: ListOrder,
    pub limit: Option<u32>,
}

#[derive(Serialize)]
struct CreateHashPayload<'a> {
    name: &'a str,
    rule_group: &'a TrackRuleGroup,
    sort: SmartPlaylistSort,
    order: ListOrder,
    limit: Option<u32>,
}

fn create_request_hash(payload: &SavePayload) -> String {
    let encoded = serde_json::to_string(&CreateHashPayload {
        name: &payload.name,
        rule_group: &payload.rule_group,
        sort: payload.sort,
        order: payload.order,
        limit: payload.limit,
    })
    .unwrap_or_default();
    format!("v2:{}", hex::encode(Sha256::digest(encoded.as_bytes())))
}

fn decode_row(row: sql::SmartPlaylistRow) -> Result<SmartPlaylistDef, String> {
    let parsed: TrackRuleGroup = serde_json::from_str(&row.rules_json)
        .map_err(|error| format!("invalid rules_json: {error}"))?;
    let rule_group = parsed.validate()?;
    let sort = SmartPlaylistSort::parse_db(&row.sort)
        .ok_or_else(|| format!("unknown sort {:?}", row.sort))?;
    let order = ListOrder::parse_db(&row.sort_order)
        .ok_or_else(|| format!("unknown sort_order {:?}", row.sort_order))?;
    let limit = match row.item_limit {
        None => None,
        Some(n) if (i64::from(MIN_PLAYLIST_LIMIT)..=i64::from(MAX_PLAYLIST_LIMIT)).contains(&n) => {
            Some(u32::try_from(n).unwrap_or(MAX_PLAYLIST_LIMIT))
        }
        Some(other) => return Err(format!("invalid item_limit {other}")),
    };
    Ok(SmartPlaylistDef {
        id: row.id,
        name: row.name,
        revision: row.revision,
        rule_group,
        sort,
        order,
        limit,
    })
}

/// Result of attempting to insert a new smart playlist.
pub(super) enum CreateOutcome {
    /// Stored and returned (summary read runs on the read pool after commit).
    Created(SmartPlaylistDef),
    /// An equivalent earlier create still has a live playlist.
    Reused(SmartPlaylistDef),
    /// Key belongs to a different payload or a deleted playlist within the TTL.
    KeyConflict,
    /// The user already has [`MAX_SMART_PLAYLISTS`] saved rules.
    LimitReached,
}

/// Result of loading one playlist definition by id without evaluating summaries.
pub(super) enum DefinitionLookup {
    Found(SmartPlaylistDef),
    Missing,
    Corrupt(String),
}

struct RatingCover {
    sort_key: String,
    cover_url: String,
    album_id: String,
    release_group_mbid: Option<String>,
}

/// Per-rating-tier track counts, rounded track seconds, and top candidate
/// cover URLs for one user, rolled up in memory across tiers `min_rating..=5`.
struct RatingSummary {
    tier_counts: [u64; 6],
    tier_seconds: [u64; 6],
    tier_covers: [Vec<RatingCover>; 6],
}

impl RatingSummary {
    fn read(conn: &Connection, seen: &Seen, user_id: &str) -> rusqlite::Result<Self> {
        let mut summary = Self {
            tier_counts: [0; 6],
            tier_seconds: [0; 6],
            tier_covers: std::array::from_fn(|_| Vec::new()),
        };
        let rows = kept_rows(
            conn,
            seen,
            sql::smart_rating_summary,
            &[Value::Text(user_id.to_owned())],
            sql::SmartRatingSummaryRow::read,
        )?;
        for row in rows {
            let tier = usize::from(row.tier);
            if !(1..=5).contains(&tier) {
                continue;
            }
            if let Some(cover_url) = row.cover_url {
                summary.tier_covers[tier].push(RatingCover {
                    sort_key: row.sort_key,
                    cover_url,
                    album_id: row.album_id.unwrap_or_default(),
                    release_group_mbid: row.release_group_mbid,
                });
            } else {
                summary.tier_counts[tier] = u64::try_from(row.track_count).unwrap_or(0);
                summary.tier_seconds[tier] = u64::try_from(row.seconds).unwrap_or(0);
            }
        }
        Ok(summary)
    }

    fn summary_for(&self, min_rating: u8) -> CachedSummary {
        let low = usize::from(min_rating.clamp(1, 5));
        let track_count: u64 = self.tier_counts[low..=5].iter().sum();
        let seconds: u64 = self.tier_seconds[low..=5].iter().sum();
        let mut candidates: Vec<(&str, &RatingCover)> = Vec::new();
        for covers in &self.tier_covers[low..=5] {
            for cover in covers {
                candidates.push((cover.sort_key.as_str(), cover));
            }
        }
        candidates
            .sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cover_url.cmp(&b.1.cover_url)));
        let mut covers = Vec::with_capacity(8);
        for (_, candidate) in candidates {
            if !covers
                .iter()
                .any(|existing: &CoverCandidate| existing.cover_url == candidate.cover_url)
            {
                covers.push(CoverCandidate {
                    cover_url: candidate.cover_url.clone(),
                    album_id: candidate.album_id.clone(),
                    release_group_mbid: candidate.release_group_mbid.clone(),
                });
                if covers.len() == 8 {
                    break;
                }
            }
        }
        CachedSummary {
            track_count,
            seconds: Some(seconds),
            covers,
        }
    }
}

/// Legacy single-rule `rating >= N` playlists sorted by title ascending with no
/// limit share one batched [`RatingSummary`] pass.
fn legacy_min_rating(def: &SmartPlaylistDef) -> Option<u8> {
    if def.sort != SmartPlaylistSort::Title || def.order != ListOrder::Asc || def.limit.is_some() {
        return None;
    }
    match def.rule_group.single_leaf() {
        Some(TrackRule::Rating {
            op: RatingOperator::AtLeast,
            value: Some(stars @ 1..=5),
        }) => Some(*stars),
        _ => None,
    }
}

enum SnapshotReadError {
    NeedsLongRead,
    Store(StoreError),
}

impl From<DbError> for SnapshotReadError {
    fn from(error: DbError) -> Self {
        Self::Store(StoreError::from(error))
    }
}

impl From<rusqlite::Error> for SnapshotReadError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(StoreError::from(error))
    }
}

fn evaluate_snapshot_on_conn(
    conn: &Connection,
    user_id: &str,
    db_commit: u64,
    now_ms: i64,
    sound_enabled: bool,
    allow_offload: bool,
) -> Result<UserSmartSnapshot, SnapshotReadError> {
    let raw_rows: Vec<sql::SmartPlaylistRow> = conn
        .prepare_cached(sql::LIST_SMART.text())?
        .query_map([user_id], sql::SmartPlaylistRow::read)?
        .collect::<rusqlite::Result<_>>()?;

    let mut defs = Vec::with_capacity(raw_rows.len());
    let mut corrupt_ids = HashSet::new();
    for row in raw_rows {
        let row_id = row.id.clone();
        match decode_row(row) {
            Ok(def) => defs.push(def),
            Err(error) => {
                tracing::error!(
                    playlist_id = %row_id,
                    user_id = %user_id,
                    %error,
                    "skipping smart playlist with unreadable rule definition"
                );
                corrupt_ids.insert(row_id);
            }
        }
    }

    if defs.is_empty() {
        return Ok(UserSmartSnapshot {
            db_commit,
            clock_bucket: None,
            sound_enabled: None,
            defs,
            corrupt_ids,
            artist_names: HashMap::new(),
            summaries: HashMap::new(),
        });
    }

    if allow_offload && defs.len() > LONG_READ_PLAYLIST_THRESHOLD {
        return Err(SnapshotReadError::NeedsLongRead);
    }

    let mut asked_artists: Vec<String> = Vec::new();
    for def in &defs {
        for artist_id in def.rule_group.artist_ids() {
            if !asked_artists.iter().any(|existing| existing == artist_id) {
                asked_artists.push(artist_id.to_owned());
            }
        }
    }
    let (artist_live_ids, artist_names) = resolve_artists_on_conn(conn, &asked_artists)?;
    // Summaries count what the person's library shows, read from their
    // account in the snapshot's own read.
    let seen = match LibraryView::of_account(conn, user_id)? {
        Some(view) => Seen::rule_in(conn, &view)?,
        None => Seen::everything(),
    };

    let clock_bucket = defs
        .iter()
        .any(|def| def.rule_group.uses_clock())
        .then_some(now_ms / 1_000);
    let sound_key = defs
        .iter()
        .any(|def| def.rule_group.uses_sound())
        .then_some(sound_enabled);

    let mut legacy_defs: Vec<(usize, u8)> = Vec::new();
    let mut planned_general: Vec<(usize, SmartPlan)> = Vec::new();
    for (idx, def) in defs.iter().enumerate() {
        if let Some(min_rating) = legacy_min_rating(def) {
            legacy_defs.push((idx, min_rating));
        } else {
            let plan = plan_track_rules_with_artists(
                conn,
                user_id,
                &def.rule_group,
                false,
                &artist_live_ids,
                now_ms,
                sound_enabled,
            )?;
            if allow_offload && matches!(plan, SmartPlan::Catalog { .. }) {
                return Err(SnapshotReadError::NeedsLongRead);
            }
            planned_general.push((idx, plan));
        }
    }

    let mut summaries = HashMap::with_capacity(defs.len());
    if !legacy_defs.is_empty() {
        let rating_summary = RatingSummary::read(conn, &seen, user_id)?;
        for (idx, min_rating) in legacy_defs {
            summaries.insert(defs[idx].id.clone(), rating_summary.summary_for(min_rating));
        }
    }

    for (idx, plan) in planned_general {
        let def = &defs[idx];
        let (sort, descending) = def
            .sort
            .summary_order(def.order.is_desc(), def.limit.is_some());
        let saved_order = def.sort != SmartPlaylistSort::Random;
        let (track_count, seconds, raw_covers) = evaluate_smart_playlist_summary(
            conn,
            &seen,
            user_id,
            &plan,
            sort,
            descending,
            def.limit,
            now_ms,
            saved_order,
        )?;
        let covers = raw_covers
            .into_iter()
            .map(|(cover_url, album_id, release_group_mbid)| CoverCandidate {
                cover_url,
                album_id,
                release_group_mbid,
            })
            .collect();
        summaries.insert(
            def.id.clone(),
            CachedSummary {
                track_count,
                seconds,
                covers,
            },
        );
    }

    Ok(UserSmartSnapshot {
        db_commit,
        clock_bucket,
        sound_enabled: sound_key,
        defs,
        corrupt_ids,
        artist_names,
        summaries,
    })
}

pub(super) struct Owned<'a> {
    pub db: &'a Db,
    pub clock: &'a dyn Clock,
    pub user_id: String,
}

/// The comparison and the following write share the same transaction.
fn revision_conflict(
    tx: &rusqlite::Transaction<'_>,
    user_id: &str,
    id: &str,
    expected: Option<i64>,
) -> Result<Option<CollectionsError>, StoreError> {
    if let Some(expected) = expected {
        let current: Option<i64> = tx
            .query_row(
                sql::GET_SMART_REVISION.text(),
                params![user_id, id],
                |row| row.get(0),
            )
            .optional()?;
        return Ok(match current {
            None => Some(CollectionsError::NotFound),
            Some(current) if current != expected => Some(CollectionsError::Conflict {
                message: "This smart playlist has changed. Open it again before making changes."
                    .to_owned(),
            }),
            Some(_) => None,
        });
    }
    Ok(None)
}

impl Owned<'_> {
    /// Compute one atomic snapshot of all smart playlists and summaries for this
    /// user in a single WAL read snapshot, offloading to `read_long_async` when
    /// the user has `> 8` playlists or any playlist uses a `Catalog` walk.
    pub async fn compute_snapshot(
        self,
        db_commit: u64,
        now_ms: i64,
        sound_enabled: bool,
    ) -> Result<UserSmartSnapshot, StoreError> {
        let user_id = self.user_id.clone();
        // Share one WAL snapshot across definitions, artist resolution, probes,
        // and summary queries so counts, covers, and definitions always agree.
        let fast = self
            .db
            .read("smart playlists snapshot", move |conn| {
                evaluate_snapshot_on_conn(conn, &user_id, db_commit, now_ms, sound_enabled, true)
            })
            .await;
        match fast {
            Ok(snapshot) => Ok(snapshot),
            Err(SnapshotReadError::Store(error)) => Err(error),
            Err(SnapshotReadError::NeedsLongRead) => {
                let user_id = self.user_id;
                // Offload larger or catalog-walk summary snapshots onto the long
                // read pool while keeping all queries inside one WAL snapshot.
                self.db
                    .read_long_async("smart playlists snapshot long", move |conn| {
                        match evaluate_snapshot_on_conn(
                            conn,
                            &user_id,
                            db_commit,
                            now_ms,
                            sound_enabled,
                            false,
                        ) {
                            Ok(snapshot) => Ok(snapshot),
                            Err(SnapshotReadError::Store(error)) => Err(error),
                            Err(SnapshotReadError::NeedsLongRead) => {
                                Err(StoreError::from(rusqlite::Error::InvalidQuery))
                            }
                        }
                    })
                    .await
            }
        }
    }

    /// Lightweight read of one smart playlist's definition without computing
    /// summaries, used by [`super::service::SmartPlaylistsService::tracks`].
    pub async fn definition(self, id: String) -> Result<DefinitionLookup, StoreError> {
        self.db
            .read("get smart playlist definition", move |conn| {
                let row = conn
                    .query_row(
                        sql::GET_SMART.text(),
                        params![&self.user_id, id],
                        sql::SmartPlaylistRow::read,
                    )
                    .optional()?;
                Ok(match row {
                    None => DefinitionLookup::Missing,
                    Some(row) => match decode_row(row) {
                        Ok(def) => DefinitionLookup::Found(def),
                        Err(error) => DefinitionLookup::Corrupt(error),
                    },
                })
            })
            .await
    }

    pub async fn create(
        self,
        payload: SavePayload,
        idempotency_key: Option<uuid::Uuid>,
    ) -> Result<CreateOutcome, StoreError> {
        let id = uuid::Uuid::new_v4().to_string();
        let rules_json = payload.rule_group.canonical_json();
        let sort_str = payload.sort.as_str();
        let order_str = payload.order.as_str();
        let limit_i64 = payload.limit.map(i64::from);
        let intent = idempotency_key.map(|key| (key.to_string(), create_request_hash(&payload)));
        let now_ms = self.clock.now_ms();
        let cutoff_ms = now_ms.saturating_sub(DELETED_CREATE_KEY_TTL_MS);
        self.db
            .write(Lane::Foreground, "create smart playlist", move |tx| {
                if let Some((key, hash)) = &intent {
                    tx.execute(
                        sql::PRUNE_SMART_CREATES.text(),
                        params![&self.user_id, cutoff_ms],
                    )?;
                    let receipt = tx
                        .query_row(
                            sql::GET_SMART_CREATE.text(),
                            params![&self.user_id, key],
                            sql::SmartCreateRow::read,
                        )
                        .optional()?;
                    if let Some(receipt) = receipt {
                        if let Some(playlist_id) = receipt.playlist_id
                            && receipt.request_hash == *hash
                        {
                            let row = tx.query_row(
                                sql::GET_SMART.text(),
                                params![&self.user_id, playlist_id],
                                sql::SmartPlaylistRow::read,
                            )?;
                            let def = decode_row(row).map_err(|_| rusqlite::Error::InvalidQuery)?;
                            return Ok(CreateOutcome::Reused(def));
                        }
                        return Ok(CreateOutcome::KeyConflict);
                    }
                }
                let count: i64 =
                    tx.query_row(sql::COUNT_SMART.text(), [&self.user_id], |row| row.get(0))?;
                if count >= MAX_SMART_PLAYLISTS {
                    return Ok(CreateOutcome::LimitReached);
                }
                tx.execute(
                    sql::INSERT_SMART.text(),
                    params![
                        &self.user_id,
                        &id,
                        &payload.name,
                        &rules_json,
                        sort_str,
                        order_str,
                        limit_i64
                    ],
                )?;
                if let Some((key, hash)) = intent {
                    tx.execute(
                        sql::RECORD_SMART_CREATE.text(),
                        params![&self.user_id, key, hash, &id, now_ms],
                    )?;
                }
                Ok(CreateOutcome::Created(SmartPlaylistDef {
                    id,
                    name: payload.name,
                    revision: 1,
                    rule_group: payload.rule_group,
                    sort: payload.sort,
                    order: payload.order,
                    limit: payload.limit,
                }))
            })
            .await
    }

    pub async fn update(
        self,
        id: String,
        payload: SavePayload,
        expected_revision: Option<i64>,
    ) -> Result<SmartPlaylistDef, CollectionsError> {
        let rules_json = payload.rule_group.canonical_json();
        let sort_str = payload.sort.as_str();
        let order_str = payload.order.as_str();
        let limit_i64 = payload.limit.map(i64::from);
        self.db
            .write::<_, StoreError, _>(Lane::Foreground, "update smart playlist", move |tx| {
                if let Some(error) = revision_conflict(tx, &self.user_id, &id, expected_revision)? {
                    return Ok(Err(error));
                }
                let row = tx
                    .query_row(
                        sql::UPDATE_SMART.text(),
                        params![
                            &self.user_id,
                            &id,
                            &payload.name,
                            &rules_json,
                            sort_str,
                            order_str,
                            limit_i64
                        ],
                        sql::SmartPlaylistRow::read,
                    )
                    .optional()?;
                Ok(match row {
                    None => Err(CollectionsError::NotFound),
                    Some(row) => {
                        decode_row(row).map_err(|cause| CollectionsError::Internal { cause })
                    }
                })
            })
            .await?
    }

    pub async fn delete(
        self,
        id: String,
        expected_revision: Option<i64>,
    ) -> Result<(), CollectionsError> {
        self.db
            .write::<_, StoreError, _>(Lane::Foreground, "delete smart playlist", move |tx| {
                if let Some(error) = revision_conflict(tx, &self.user_id, &id, expected_revision)? {
                    return Ok(Err(error));
                }
                let changed = tx.execute(sql::DELETE_SMART.text(), params![self.user_id, id])?;
                Ok((changed != 0)
                    .then_some(())
                    .ok_or(CollectionsError::NotFound))
            })
            .await?
    }
}

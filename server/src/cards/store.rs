//! SQLite persistence for `app_custom_cards` and `app_custom_card_state`,
//! including transactional layout spot stripping on card deletion and atomic
//! KV quota enforcement.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::ids::IdGenerator;
use droppedneedle_kernel::layouts::PageKey;
use rusqlite::{OptionalExtension as _, params};

use super::models::{
    CARD_SCHEMA_VERSION, CardCapabilities, CardDefinition, CardListScope, CardStateResponse,
    CustomCardDetail, CustomCardScope, CustomCardSource, CustomCardSummary,
    CustomCardUsageResponse, MAX_HOUSE_CARDS, MAX_PERSONAL_CARDS, MAX_STATE_KEYS,
    MAX_STATE_TOTAL_BYTES, SetCardStateResponse,
};
use super::service::CardError;
use super::sql::{
    self, DetailRow, HousePlacementRow, SharedLayoutRefRow, StateEntryRow, StateTotalsRow,
    SummaryRow, UsageRow, UserLayoutRefRow,
};
use super::validate::{ValidatedCard, compute_content_hash};

/// Shared layouts modified during a house card deletion, so the service can
/// broadcast `layout.shared_changed` after commit.
#[derive(Debug, Clone)]
pub struct SharedLayoutBump {
    pub page: PageKey,
    pub revision: i64,
}

/// Persistence layer over `app_custom_cards` and `app_custom_card_state`.
#[derive(Clone)]
pub struct CardStore {
    db: Db,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
}

impl CardStore {
    /// Build over the shared database, kernel clock, and id generator.
    pub fn new(db: Db, clock: Arc<dyn Clock>, ids: Arc<dyn IdGenerator>) -> Self {
        Self { db, clock, ids }
    }

    /// List summaries for `scope`. When `include_house_placements` is true
    /// (admins), house card summaries also include `placed_house_spots` and
    /// `placed_member_homes`.
    pub async fn list(
        &self,
        user_id: &str,
        scope: CardListScope,
        include_house_placements: bool,
    ) -> Result<Vec<CustomCardSummary>, CardError> {
        let user_id = user_id.to_owned();
        self.db
            .read("cards.list", move |conn| {
                // Card rows and house placement counts share one snapshot so
                // delete-confirmation counts agree with the returned card list.
                let rows = match scope {
                    CardListScope::Personal => conn
                        .prepare_cached(sql::LIST_PERSONAL_CARDS.text())?
                        .query_map(params![&user_id], SummaryRow::read)?
                        .collect::<Result<Vec<_>, _>>()?,
                    CardListScope::House => conn
                        .prepare_cached(sql::LIST_HOUSE_CARDS.text())?
                        .query_map([], SummaryRow::read)?
                        .collect::<Result<Vec<_>, _>>()?,
                    CardListScope::All => conn
                        .prepare_cached(sql::LIST_ALL_CARDS.text())?
                        .query_map(params![&user_id], SummaryRow::read)?
                        .collect::<Result<Vec<_>, _>>()?,
                };

                let placements: HashMap<String, (u64, u64)> =
                    if include_house_placements && scope != CardListScope::Personal {
                        conn.prepare_cached(sql::HOUSE_PLACEMENT_COUNTS.text())?
                            .query_map([], HousePlacementRow::read)?
                            .map(|res| {
                                res.map(|row| {
                                    (
                                        row.card_id,
                                        (
                                            u64::try_from(row.placed_house_spots).unwrap_or(0),
                                            u64::try_from(row.placed_member_homes).unwrap_or(0),
                                        ),
                                    )
                                })
                            })
                            .collect::<Result<HashMap<_, _>, _>>()?
                    } else {
                        HashMap::new()
                    };

                Ok::<_, DbError>(
                    rows.into_iter()
                        .map(|row| summary_from_row(row, include_house_placements, &placements))
                        .collect(),
                )
            })
            .await
            .map_err(CardError::from)
    }

    /// Read one card readable by `user_id` (`owner_user_id = user_id OR scope = 'house'`).
    pub async fn get_readable(
        &self,
        user_id: &str,
        card_id: &str,
    ) -> Result<Option<CustomCardDetail>, CardError> {
        let user_id = user_id.to_owned();
        let card_id = card_id.to_owned();
        self.db
            .read("cards.get", move |conn| {
                let row = conn
                    .prepare_cached(sql::GET_CARD_READABLE.text())?
                    .query_row(params![&card_id, &user_id], DetailRow::read)
                    .optional()?;
                row.map(detail_from_row).transpose()
            })
            .await
    }

    /// Read a personal card owned by `user_id` for validation prior to update
    /// or cloning checks.
    pub async fn get_personal_for_owner(
        &self,
        user_id: &str,
        card_id: &str,
    ) -> Result<Option<CustomCardDetail>, CardError> {
        let user_id = user_id.to_owned();
        let card_id = card_id.to_owned();
        self.db
            .read("cards.get_personal", move |conn| {
                let row = conn
                    .prepare_cached(sql::GET_CARD_PERSONAL.text())?
                    .query_row(params![&card_id, &user_id], DetailRow::read)
                    .optional()?;
                row.map(detail_from_row).transpose()
            })
            .await
    }

    /// Read a house card for validation prior to update.
    pub async fn get_house(&self, card_id: &str) -> Result<Option<CustomCardDetail>, CardError> {
        let card_id = card_id.to_owned();
        self.db
            .read("cards.get_house", move |conn| {
                let row = conn
                    .prepare_cached(sql::GET_CARD_HOUSE.text())?
                    .query_row(params![&card_id], DetailRow::read)
                    .optional()?;
                row.map(detail_from_row).transpose()
            })
            .await
    }

    /// Create a new personal or house card inside one write transaction,
    /// enforcing the 20-card cap for the target scope.
    pub async fn create(
        &self,
        scope: CustomCardScope,
        actor_user_id: &str,
        source_kind: CustomCardSource,
        card: ValidatedCard,
    ) -> Result<CustomCardDetail, CardError> {
        let actor_user_id = actor_user_id.to_owned();
        let now = self.clock.now_ms();
        let id = format!("cc_{}", self.ids.new_id().replace('-', ""));
        let content_hash = compute_content_hash(
            1,
            &card.title,
            &card.description,
            card.stock,
            card.default_width,
            card.default_rows,
            &card.definition_json,
        );
        self.db
            .write(Lane::Foreground, "cards.create", move |tx| {
                let (count, cap) = match scope {
                    CustomCardScope::Personal => {
                        let count: i64 = tx
                            .prepare_cached(sql::COUNT_PERSONAL_CARDS.text())?
                            .query_row(params![&actor_user_id], |row| row.get(0))?;
                        (count, i64::from(MAX_PERSONAL_CARDS))
                    }
                    CustomCardScope::House => {
                        let count: i64 = tx
                            .prepare_cached(sql::COUNT_HOUSE_CARDS.text())?
                            .query_row([], |row| row.get(0))?;
                        (count, i64::from(MAX_HOUSE_CARDS))
                    }
                };
                if count >= cap {
                    return Err(CardError::LimitReached { scope, max: cap });
                }

                let owner = match scope {
                    CustomCardScope::Personal => Some(actor_user_id.as_str()),
                    CustomCardScope::House => None,
                };
                tx.execute(
                    sql::INSERT_CARD.text(),
                    params![
                        &id,
                        owner,
                        &actor_user_id,
                        scope,
                        card.kind,
                        card.stock,
                        &card.title,
                        &card.description,
                        CARD_SCHEMA_VERSION,
                        card.default_width,
                        i64::from(card.default_rows),
                        &card.capabilities_json,
                        &card.definition_json,
                        &content_hash,
                        source_kind,
                        Millis(now),
                    ],
                )?;

                Ok(CustomCardDetail {
                    id,
                    scope,
                    kind: card.kind,
                    stock: card.stock,
                    title: card.title,
                    description: card.description,
                    schema_version: CARD_SCHEMA_VERSION,
                    revision: 1,
                    default_width: card.default_width,
                    default_rows: card.default_rows,
                    capabilities: card.capabilities,
                    content_hash,
                    source_kind,
                    created_at: now,
                    updated_at: now,
                    updated_by_user_id: (scope == CustomCardScope::House).then_some(actor_user_id),
                    definition: card.definition,
                })
            })
            .await
    }

    /// Atomically check ownership, kind immutability, and optimistic revision,
    /// then update a personal or house card.
    #[allow(clippy::too_many_arguments)]
    pub async fn update(
        &self,
        scope: CustomCardScope,
        actor_user_id: &str,
        card_id: &str,
        expected_revision: i64,
        card: ValidatedCard,
    ) -> Result<CustomCardDetail, CardError> {
        let actor_user_id = actor_user_id.to_owned();
        let card_id = card_id.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "cards.update", move |tx| {
                let existing = match scope {
                    CustomCardScope::Personal => tx
                        .prepare_cached(sql::GET_CARD_PERSONAL.text())?
                        .query_row(params![&card_id, &actor_user_id], DetailRow::read)
                        .optional()?,
                    CustomCardScope::House => tx
                        .prepare_cached(sql::GET_CARD_HOUSE.text())?
                        .query_row(params![&card_id], DetailRow::read)
                        .optional()?,
                };
                let Some(existing) = existing else {
                    return Err(CardError::NotFound);
                };
                if existing.kind != card.kind {
                    return Err(CardError::Invalid {
                        message: "Card kind cannot be changed after creation.".to_owned(),
                        field: Some("definition".to_owned()),
                    });
                }
                if existing.revision != expected_revision {
                    return Err(CardError::StaleRevision {
                        current_revision: existing.revision,
                    });
                }

                let next_revision = expected_revision + 1;
                let content_hash = compute_content_hash(
                    next_revision,
                    &card.title,
                    &card.description,
                    card.stock,
                    card.default_width,
                    card.default_rows,
                    &card.definition_json,
                );
                let stmt = match scope {
                    CustomCardScope::Personal => sql::UPDATE_PERSONAL_CARD.text(),
                    CustomCardScope::House => sql::UPDATE_HOUSE_CARD.text(),
                };
                let updated = tx.execute(
                    stmt,
                    params![
                        &card_id,
                        &actor_user_id,
                        card.stock,
                        &card.title,
                        &card.description,
                        card.default_width,
                        i64::from(card.default_rows),
                        &card.capabilities_json,
                        &card.definition_json,
                        &content_hash,
                        Millis(now),
                        expected_revision,
                    ],
                )?;
                if updated == 0 {
                    return Err(CardError::StaleRevision {
                        current_revision: existing.revision,
                    });
                }

                Ok(CustomCardDetail {
                    id: card_id,
                    scope,
                    kind: card.kind,
                    stock: card.stock,
                    title: card.title,
                    description: card.description,
                    schema_version: existing.schema_version,
                    revision: next_revision,
                    default_width: card.default_width,
                    default_rows: card.default_rows,
                    capabilities: card.capabilities,
                    content_hash,
                    source_kind: existing.source_kind,
                    created_at: existing.created_at.0,
                    updated_at: now,
                    updated_by_user_id: (scope == CustomCardScope::House).then_some(actor_user_id),
                    definition: card.definition,
                })
            })
            .await
    }

    /// Atomically delete a personal card owned by `user_id`, cascade its KV
    /// state, and strip any `BoardItem::Card` spots for `card_id` from the
    /// owner's `app_page_layouts` rows (bumping revision on modified rows).
    pub async fn delete_personal(&self, user_id: &str, card_id: &str) -> Result<(), CardError> {
        let user_id = user_id.to_owned();
        let card_id = card_id.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "cards.delete_personal", move |tx| {
                let deleted = tx.execute(
                    sql::DELETE_PERSONAL_CARD.text(),
                    params![&card_id, &user_id],
                )?;
                if deleted == 0 {
                    return Err(CardError::NotFound);
                }

                let layouts = tx
                    .prepare_cached(sql::SELECT_USER_LAYOUTS_WITH_CARD.text())?
                    .query_map(params![&user_id, &card_id], UserLayoutRefRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                for row in layouts {
                    if let Some(updated_json) = strip_card_spots(&row.document_json, &card_id) {
                        tx.execute(
                            sql::UPDATE_USER_LAYOUT_STRIPPED.text(),
                            params![&row.user_id, row.page, &updated_json, Millis(now)],
                        )?;
                    }
                }
                Ok(())
            })
            .await
    }

    /// Atomically delete a house card, cascade all users' KV state for it, and
    /// strip every `BoardItem::Card` spot referencing `card_id` from both
    /// `app_shared_page_layouts` and every user's `app_page_layouts` rows,
    /// bumping revisions on every modified layout.
    pub async fn delete_house(
        &self,
        admin_user_id: &str,
        card_id: &str,
    ) -> Result<Vec<SharedLayoutBump>, CardError> {
        let admin_user_id = admin_user_id.to_owned();
        let card_id = card_id.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "cards.delete_house", move |tx| {
                let deleted = tx.execute(sql::DELETE_HOUSE_CARD.text(), params![&card_id])?;
                if deleted == 0 {
                    return Err(CardError::NotFound);
                }

                let shared_rows = tx
                    .prepare_cached(sql::SELECT_SHARED_LAYOUTS_WITH_CARD.text())?
                    .query_map(params![&card_id], SharedLayoutRefRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut affected_pages: HashMap<PageKey, i64> = HashMap::new();
                for row in shared_rows {
                    if let Some(updated_json) = strip_card_spots(&row.document_json, &card_id) {
                        tx.execute(
                            sql::UPDATE_SHARED_LAYOUT_STRIPPED.text(),
                            params![row.page, &updated_json, Millis(now), &admin_user_id],
                        )?;
                        affected_pages.insert(row.page, row.revision + 1);
                    }
                }

                let user_rows = tx
                    .prepare_cached(sql::SELECT_ALL_USER_LAYOUTS_WITH_CARD.text())?
                    .query_map(params![&card_id], UserLayoutRefRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                for row in user_rows {
                    if let Some(updated_json) = strip_card_spots(&row.document_json, &card_id) {
                        tx.execute(
                            sql::UPDATE_USER_LAYOUT_STRIPPED.text(),
                            params![&row.user_id, row.page, &updated_json, Millis(now)],
                        )?;
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            affected_pages.entry(row.page)
                        {
                            let shared_rev = tx
                                .prepare_cached(sql::GET_SHARED_LAYOUT_REVISION.text())?
                                .query_row(params![row.page], |r| r.get::<_, i64>(0))
                                .optional()?
                                .unwrap_or(0);
                            entry.insert(shared_rev);
                        }
                    }
                }

                let bumped = affected_pages
                    .into_iter()
                    .map(|(page, revision)| SharedLayoutBump { page, revision })
                    .collect();
                Ok(bumped)
            })
            .await
    }

    /// Read instance-wide custom card and Code Card spot counts in one query.
    pub async fn usage(&self) -> Result<CustomCardUsageResponse, CardError> {
        self.db
            .read("cards.usage", move |conn| {
                let row = conn
                    .prepare_cached(sql::USAGE_STATS.text())?
                    .query_row([], UsageRow::read)?;
                Ok::<_, DbError>(CustomCardUsageResponse {
                    code_spots_admin_homes: u64::try_from(row.code_spots_admin_homes).unwrap_or(0),
                    code_spots_member_homes: u64::try_from(row.code_spots_member_homes)
                        .unwrap_or(0),
                    code_spots_house: u64::try_from(row.code_spots_house).unwrap_or(0),
                    personal_visual_cards: u64::try_from(row.personal_visual_cards).unwrap_or(0),
                    personal_code_cards: u64::try_from(row.personal_code_cards).unwrap_or(0),
                    house_visual_cards: u64::try_from(row.house_visual_cards).unwrap_or(0),
                    house_code_cards: u64::try_from(row.house_code_cards).unwrap_or(0),
                })
            })
            .await
            .map_err(CardError::from)
    }

    // -----------------------------------------------------------------------
    // Per-(user_id, card_id) KV state
    // -----------------------------------------------------------------------

    /// Read all KV entries for `(user_id, card_id)` if `card_id` is readable.
    pub async fn get_state(
        &self,
        user_id: &str,
        card_id: &str,
    ) -> Result<CardStateResponse, CardError> {
        let user_id = user_id.to_owned();
        let card_id = card_id.to_owned();
        self.db
            .read("cards.state.get", move |conn| {
                // Card readability and KV entries share one snapshot so a
                // concurrent delete never yields partial state for a gone card.
                let readable = conn
                    .prepare_cached(sql::CHECK_CARD_READABLE.text())?
                    .query_row(params![&card_id, &user_id], |_| Ok(()))
                    .optional()?
                    .is_some();
                if !readable {
                    return Err(CardError::NotFound);
                }
                let rows = conn
                    .prepare_cached(sql::LIST_STATE.text())?
                    .query_map(params![&user_id, &card_id], StateEntryRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut entries = BTreeMap::new();
                let mut total_bytes: usize = 0;
                for row in rows {
                    total_bytes = total_bytes.saturating_add(row.value_json.len());
                    let parsed = match serde_json::from_str::<serde_json::Value>(&row.value_json) {
                        Ok(value) => value,
                        Err(err) => {
                            tracing::warn!(
                                card_id = %card_id,
                                key = %row.key,
                                error = %err,
                                "stored card state value_json failed to decode; using null"
                            );
                            serde_json::Value::Null
                        }
                    };
                    entries.insert(row.key, parsed);
                }
                Ok(CardStateResponse {
                    key_count: u32::try_from(entries.len()).unwrap_or(u32::MAX),
                    total_bytes: u32::try_from(total_bytes).unwrap_or(u32::MAX),
                    entries,
                    max_keys: MAX_STATE_KEYS,
                    max_total_bytes: MAX_STATE_TOTAL_BYTES,
                })
            })
            .await
    }

    /// Atomically check readability and `(32 keys, 65_536 B)` quotas
    /// (subtracting the existing row's bytes/count on overwrite), then upsert
    /// `(user_id, card_id, key)`.
    pub async fn set_state_key(
        &self,
        user_id: &str,
        card_id: &str,
        key: &str,
        value: serde_json::Value,
        value_json: String,
    ) -> Result<SetCardStateResponse, CardError> {
        let user_id = user_id.to_owned();
        let card_id = card_id.to_owned();
        let key = key.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Foreground, "cards.state.set", move |tx| {
                let readable = tx
                    .prepare_cached(sql::CHECK_CARD_READABLE.text())?
                    .query_row(params![&card_id, &user_id], |_| Ok(()))
                    .optional()?
                    .is_some();
                if !readable {
                    return Err(CardError::NotFound);
                }

                let totals = tx
                    .prepare_cached(sql::STATE_TOTALS.text())?
                    .query_row(params![&user_id, &card_id], StateTotalsRow::read)?;
                let existing_bytes: Option<i64> = tx
                    .prepare_cached(sql::GET_STATE_KEY_BYTES.text())?
                    .query_row(params![&user_id, &card_id, &key], |row| row.get(0))
                    .optional()?;

                let new_key_count = if existing_bytes.is_some() {
                    totals.key_count
                } else {
                    totals.key_count + 1
                };
                let incoming_bytes = i64::try_from(value_json.len()).unwrap_or(i64::MAX);
                let new_total_bytes = totals
                    .total_bytes
                    .saturating_sub(existing_bytes.unwrap_or(0))
                    .saturating_add(incoming_bytes);

                if new_key_count > i64::from(MAX_STATE_KEYS) {
                    return Err(CardError::StateLimitExceeded(format!(
                        "A card can store at most {MAX_STATE_KEYS} keys per user."
                    )));
                }
                if new_total_bytes > i64::from(MAX_STATE_TOTAL_BYTES) {
                    return Err(CardError::StateLimitExceeded(format!(
                        "Card storage exceeds the {MAX_STATE_TOTAL_BYTES}-byte limit."
                    )));
                }

                tx.execute(
                    sql::UPSERT_STATE_KEY.text(),
                    params![&user_id, &card_id, &key, &value_json, Millis(now)],
                )?;

                Ok(SetCardStateResponse {
                    key,
                    value,
                    key_count: u32::try_from(new_key_count).unwrap_or(u32::MAX),
                    total_bytes: u32::try_from(new_total_bytes).unwrap_or(u32::MAX),
                })
            })
            .await
    }

    /// Delete one KV key for `(user_id, card_id)` (`404` if card unreadable;
    /// idempotent when the key itself is absent).
    pub async fn delete_state_key(
        &self,
        user_id: &str,
        card_id: &str,
        key: &str,
    ) -> Result<(), CardError> {
        let user_id = user_id.to_owned();
        let card_id = card_id.to_owned();
        let key = key.to_owned();
        self.db
            .write(Lane::Foreground, "cards.state.delete_key", move |tx| {
                let readable = tx
                    .prepare_cached(sql::CHECK_CARD_READABLE.text())?
                    .query_row(params![&card_id, &user_id], |_| Ok(()))
                    .optional()?
                    .is_some();
                if !readable {
                    return Err(CardError::NotFound);
                }
                tx.execute(
                    sql::DELETE_STATE_KEY.text(),
                    params![&user_id, &card_id, &key],
                )?;
                Ok(())
            })
            .await
    }

    /// Clear all KV entries for `(user_id, card_id)` (`404` if card unreadable).
    pub async fn clear_state(&self, user_id: &str, card_id: &str) -> Result<(), CardError> {
        let user_id = user_id.to_owned();
        let card_id = card_id.to_owned();
        self.db
            .write(Lane::Foreground, "cards.state.clear", move |tx| {
                let readable = tx
                    .prepare_cached(sql::CHECK_CARD_READABLE.text())?
                    .query_row(params![&card_id, &user_id], |_| Ok(()))
                    .optional()?
                    .is_some();
                if !readable {
                    return Err(CardError::NotFound);
                }
                tx.execute(sql::DELETE_ALL_STATE.text(), params![&user_id, &card_id])?;
                Ok(())
            })
            .await
    }
}

/// Remove every `items` entry with `kind == "card"` and `card_id == target_id`
/// from a stored layout document JSON without altering unrelated items, hidden
/// entries, or unknown future fields. Returns `Some(updated_json)` only if at
/// least one spot was removed.
fn strip_card_spots(document_json: &str, target_card_id: &str) -> Option<String> {
    let mut doc: serde_json::Value = match serde_json::from_str(document_json) {
        Ok(doc) => doc,
        Err(err) => {
            tracing::warn!(
                card_id = %target_card_id,
                error = %err,
                "stored layout document_json failed to decode while stripping deleted card"
            );
            return None;
        }
    };
    let items = doc.get_mut("items")?.as_array_mut()?;
    let before = items.len();
    items.retain(|item| {
        let is_match = item.get("kind").and_then(serde_json::Value::as_str) == Some("card")
            && item.get("card_id").and_then(serde_json::Value::as_str) == Some(target_card_id);
        !is_match
    });
    if items.len() == before {
        return None;
    }
    match serde_json::to_string(&doc) {
        Ok(encoded) => Some(encoded),
        Err(err) => {
            tracing::warn!(
                card_id = %target_card_id,
                error = %err,
                "failed to serialize layout document_json after stripping deleted card"
            );
            None
        }
    }
}

fn decode_capabilities_lenient(card_id: &str, raw: &str) -> CardCapabilities {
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

fn summary_from_row(
    row: SummaryRow,
    include_admin_fields: bool,
    placements: &HashMap<String, (u64, u64)>,
) -> CustomCardSummary {
    let capabilities = decode_capabilities_lenient(&row.id, &row.capabilities_json);
    let is_admin_house = include_admin_fields && row.scope == CustomCardScope::House;
    let (placed_house_spots, placed_member_homes) = if is_admin_house {
        let (spots, homes) = placements.get(&row.id).copied().unwrap_or((0, 0));
        (Some(spots), Some(homes))
    } else {
        (None, None)
    };
    CustomCardSummary {
        id: row.id,
        scope: row.scope,
        kind: row.kind,
        stock: row.stock,
        title: row.title,
        description: row.description,
        schema_version: row.schema_version,
        revision: row.revision,
        default_width: row.default_width,
        default_rows: u8::try_from(row.default_rows).unwrap_or(1),
        capabilities,
        content_hash: row.content_hash,
        source_kind: row.source_kind,
        created_at: row.created_at.0,
        updated_at: row.updated_at.0,
        updated_by_user_id: if is_admin_house {
            row.updated_by_user_id
        } else {
            None
        },
        placed_house_spots,
        placed_member_homes,
    }
}

fn detail_from_row(row: DetailRow) -> Result<CustomCardDetail, CardError> {
    let capabilities = decode_capabilities_lenient(&row.id, &row.capabilities_json);
    let definition: CardDefinition = serde_json::from_str(&row.definition_json).map_err(|err| {
        CardError::CorruptDefinition(format!("stored card '{}' failed to decode: {err}", row.id))
    })?;
    let updated_by_user_id = if row.scope == CustomCardScope::House {
        row.updated_by_user_id
    } else {
        None
    };
    Ok(CustomCardDetail {
        id: row.id,
        scope: row.scope,
        kind: row.kind,
        stock: row.stock,
        title: row.title,
        description: row.description,
        schema_version: row.schema_version,
        revision: row.revision,
        default_width: row.default_width,
        default_rows: u8::try_from(row.default_rows).unwrap_or(1),
        capabilities,
        content_hash: row.content_hash,
        source_kind: row.source_kind,
        created_at: row.created_at.0,
        updated_at: row.updated_at.0,
        updated_by_user_id,
        definition,
    })
}

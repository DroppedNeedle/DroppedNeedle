//! Business logic for reusable custom Home cards, house card snapshots,
//! portable export/import, policy enforcement, and per-(user, card) KV state.

use droppedneedle_auth::{Admin, Principal};
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::events::{Event, EventHub, LayoutSharedChanged};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{CodeCardsPolicy, CustomCards};

use super::models::{
    CardDefinition, CardListScope, CardStateResponse, CreateCustomCardRequest, CustomCardDetail,
    CustomCardKind, CustomCardLimits, CustomCardListResponse, CustomCardScope, CustomCardSource,
    CustomCardUsageResponse, DuplicateCustomCardRequest, ExportCustomCardResponse,
    ImportCustomCardRequest, PortableVisualCardFile, SetCardStateRequest, SetCardStateResponse,
    UpdateCustomCardRequest, card_runs_code,
};
use super::store::CardStore;
use super::validate::{
    PORTABLE_VISUAL_FORMAT, ValidationError, parse_import_payload, sanitize_visual_for_export,
    slugify_filename, validate_card, validate_state_key, validate_state_value,
};

/// Typed errors produced by [`CardService`]. Mapped to HTTP status codes only
/// in `handlers.rs`.
#[derive(Debug, thiserror::Error)]
pub enum CardError {
    /// Card does not exist or is not visible/owned by the caller.
    #[error("custom card not found")]
    NotFound,
    /// Card metadata, manifest, or visual schema failed validation.
    #[error("invalid custom card: {message}")]
    Invalid {
        message: String,
        field: Option<String>,
    },
    /// Personal or house card count limit (20) reached.
    #[error("custom card limit reached for {scope:?} ({max})")]
    LimitReached { scope: CustomCardScope, max: i64 },
    /// Code Cards policy forbids this caller from authoring/editing/importing Code Cards.
    #[error("code cards are forbidden by server policy")]
    CodeCardsForbidden,
    /// Shared house card attempted to use personal-only sources (`smart_playlists.*`).
    #[error("personal-only source cannot be saved on a house card")]
    PrivateWidgetNotShared,
    /// Optimistic concurrency revision mismatch on PUT.
    #[error("stale custom card revision (current: {current_revision})")]
    StaleRevision { current_revision: i64 },
    /// KV state key or single value failed validation.
    #[error("invalid card state: {message}")]
    InvalidState {
        message: String,
        field: Option<String>,
    },
    /// KV state exceeded per-(user, card) key count (32) or total byte (64 KiB) cap.
    #[error("card state limit exceeded: {0}")]
    StateLimitExceeded(String),
    /// Custom cards policy could not be read during a mutating request; fail closed.
    #[error("custom cards policy is temporarily unavailable")]
    PolicyUnavailable,
    /// Stored card definition failed to decode.
    #[error("corrupt stored card definition: {0}")]
    CorruptDefinition(String),
    /// Database error from the store.
    #[error("card store error: {0}")]
    Store(#[from] DbError),
}

impl From<rusqlite::Error> for CardError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(DbError::from(error))
    }
}

impl From<ValidationError> for CardError {
    fn from(error: ValidationError) -> Self {
        Self::Invalid {
            message: error.message,
            field: error.field,
        }
    }
}

/// Service owning custom card library CRUD, house cloning, export/import,
/// usage stats, and card-private KV state.
#[derive(Clone)]
pub struct CardService {
    store: CardStore,
    custom_cards: Live<CustomCards>,
    events: EventHub,
}

impl CardService {
    /// Build over the card store, live custom cards policy, and event hub.
    pub fn new(store: CardStore, custom_cards: Live<CustomCards>, events: EventHub) -> Self {
        Self {
            store,
            custom_cards,
            events,
        }
    }

    /// Read live `code_cards_policy` for mutations, failing closed if the
    /// section cannot be read.
    fn require_policy(&self) -> Result<CodeCardsPolicy, CardError> {
        self.custom_cards
            .read()
            .map(|section| section.code_cards_policy)
            .ok_or(CardError::PolicyUnavailable)
    }

    /// List caller's personal cards and/or shared house cards (omitting definitions).
    pub async fn list(
        &self,
        caller: &Principal,
        scope: CardListScope,
    ) -> Result<CustomCardListResponse, CardError> {
        let items = self
            .store
            .list(caller.user_id(), scope, caller.is_admin())
            .await?;
        Ok(CustomCardListResponse {
            items,
            limits: CustomCardLimits::default(),
        })
    }

    /// Read one card readable by `caller` (`owner_user_id = caller OR scope = 'house'`).
    pub async fn get(
        &self,
        caller: &Principal,
        card_id: &str,
    ) -> Result<CustomCardDetail, CardError> {
        let mut detail = self
            .store
            .get_readable(caller.user_id(), card_id)
            .await?
            .ok_or(CardError::NotFound)?;
        if !caller.is_admin() {
            detail.updated_by_user_id = None;
        }
        Ok(detail)
    }

    /// Create a new `scope = 'personal'` custom card.
    pub async fn create_personal(
        &self,
        caller: &Principal,
        request: CreateCustomCardRequest,
    ) -> Result<CustomCardDetail, CardError> {
        let validated = validate_card(
            request.kind,
            &request.title,
            &request.description,
            request.stock,
            request.default_width,
            request.default_rows,
            request.definition,
        )?;
        if card_runs_code(validated.kind, &validated.capabilities) {
            let policy = self.require_policy()?;
            if !policy.allows_author(caller.is_admin()) {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        self.store
            .create(
                CustomCardScope::Personal,
                caller.user_id(),
                request.source_kind.into(),
                validated,
            )
            .await
    }

    /// Update an existing `scope = 'personal'` card owned by `caller`.
    pub async fn update_personal(
        &self,
        caller: &Principal,
        card_id: &str,
        request: UpdateCustomCardRequest,
    ) -> Result<CustomCardDetail, CardError> {
        if request.expected_revision < 1 {
            return Err(CardError::Invalid {
                message: "expected_revision must be 1 or greater.".to_owned(),
                field: Some("expected_revision".to_owned()),
            });
        }
        let existing = self
            .store
            .get_personal_for_owner(caller.user_id(), card_id)
            .await?
            .ok_or(CardError::NotFound)?;
        if existing.kind != request.definition.kind() {
            return Err(CardError::Invalid {
                message: "Card kind cannot be changed after creation.".to_owned(),
                field: Some("definition".to_owned()),
            });
        }
        if existing.kind == CustomCardKind::Code {
            let policy = self.require_policy()?;
            if !policy.allows_author(caller.is_admin()) {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        let validated = validate_card(
            existing.kind,
            &request.title,
            &request.description,
            request.stock,
            request.default_width,
            request.default_rows,
            request.definition,
        )?;
        if validated.capabilities.has_custom_code {
            let policy = self.require_policy()?;
            if !policy.allows_author(caller.is_admin()) {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        self.store
            .update(
                CustomCardScope::Personal,
                caller.user_id(),
                card_id,
                request.expected_revision,
                validated,
            )
            .await
    }

    /// Delete a `scope = 'personal'` card owned by `caller`, stripping any
    /// placements from the owner's layouts in the same transaction.
    pub async fn delete_personal(
        &self,
        caller: &Principal,
        card_id: &str,
    ) -> Result<(), CardError> {
        self.store.delete_personal(caller.user_id(), card_id).await
    }

    /// Duplicate caller's personal card OR any `scope = 'house'` card into a
    /// new `scope = 'personal'` card (`source_kind = 'authored'`).
    pub async fn duplicate(
        &self,
        caller: &Principal,
        card_id: &str,
        request: DuplicateCustomCardRequest,
    ) -> Result<CustomCardDetail, CardError> {
        let source = self
            .store
            .get_readable(caller.user_id(), card_id)
            .await?
            .ok_or(CardError::NotFound)?;
        if card_runs_code(source.kind, &source.capabilities) {
            let policy = self.require_policy()?;
            if !policy.allows_author(caller.is_admin()) {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        let title = match request.title {
            Some(custom) => custom,
            None => copy_title(&source.title),
        };
        let validated = validate_card(
            source.kind,
            &title,
            &source.description,
            source.stock,
            source.default_width,
            source.default_rows,
            source.definition,
        )?;
        if card_runs_code(validated.kind, &validated.capabilities) {
            let policy = self.require_policy()?;
            if !policy.allows_author(caller.is_admin()) {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        self.store
            .create(
                CustomCardScope::Personal,
                caller.user_id(),
                CustomCardSource::Authored,
                validated,
            )
            .await
    }

    /// Export a readable card as a portable `.dncard.html` or `.dncard.json`
    /// file with zero user IDs or host secrets.
    pub async fn export(
        &self,
        caller: &Principal,
        card_id: &str,
    ) -> Result<ExportCustomCardResponse, CardError> {
        let card = self
            .store
            .get_readable(caller.user_id(), card_id)
            .await?
            .ok_or(CardError::NotFound)?;
        let slug = slugify_filename(&card.title);
        match card.definition {
            CardDefinition::Code { html } => Ok(ExportCustomCardResponse {
                filename: format!("{slug}.dncard.html"),
                media_type: "text/html; charset=utf-8".to_owned(),
                content: html,
            }),
            CardDefinition::Visual(visual) => {
                let portable = PortableVisualCardFile {
                    format: PORTABLE_VISUAL_FORMAT.to_owned(),
                    version: 1,
                    title: card.title,
                    description: card.description,
                    stock: card.stock,
                    default_width: card.default_width,
                    default_rows: card.default_rows,
                    definition: sanitize_visual_for_export(visual),
                };
                let content = serde_json::to_string_pretty(&portable).map_err(|err| {
                    CardError::CorruptDefinition(format!("could not serialize export: {err}"))
                })?;
                Ok(ExportCustomCardResponse {
                    filename: format!("{slug}.dncard.json"),
                    media_type: "application/json".to_owned(),
                    content,
                })
            }
        }
    }

    /// Import a `.dncard.html` or `.dncard.json` payload into the caller's
    /// personal library (`source_kind = 'imported'`).
    pub async fn import(
        &self,
        caller: &Principal,
        request: ImportCustomCardRequest,
    ) -> Result<CustomCardDetail, CardError> {
        let validated = parse_import_payload(&request.content)?;
        if card_runs_code(validated.kind, &validated.capabilities) {
            let policy = self.require_policy()?;
            if !policy.allows_author(caller.is_admin()) {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        self.store
            .create(
                CustomCardScope::Personal,
                caller.user_id(),
                CustomCardSource::Imported,
                validated,
            )
            .await
    }

    // -----------------------------------------------------------------------
    // Admin house card routes
    // -----------------------------------------------------------------------

    /// Create a `scope = 'house'` card directly (admin only).
    pub async fn create_house(
        &self,
        admin: &Admin,
        request: CreateCustomCardRequest,
    ) -> Result<CustomCardDetail, CardError> {
        let validated = validate_card(
            request.kind,
            &request.title,
            &request.description,
            request.stock,
            request.default_width,
            request.default_rows,
            request.definition,
        )?;
        if card_runs_code(validated.kind, &validated.capabilities) {
            let policy = self.require_policy()?;
            if policy == CodeCardsPolicy::Off {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        if validated.capabilities.uses_personal_sources {
            return Err(CardError::PrivateWidgetNotShared);
        }
        self.store
            .create(
                CustomCardScope::House,
                admin.user_id(),
                request.source_kind.into(),
                validated,
            )
            .await
    }

    /// Update an existing `scope = 'house'` card (admin only).
    pub async fn update_house(
        &self,
        admin: &Admin,
        card_id: &str,
        request: UpdateCustomCardRequest,
    ) -> Result<CustomCardDetail, CardError> {
        if request.expected_revision < 1 {
            return Err(CardError::Invalid {
                message: "expected_revision must be 1 or greater.".to_owned(),
                field: Some("expected_revision".to_owned()),
            });
        }
        let existing = self
            .store
            .get_house(card_id)
            .await?
            .ok_or(CardError::NotFound)?;
        if existing.kind != request.definition.kind() {
            return Err(CardError::Invalid {
                message: "Card kind cannot be changed after creation.".to_owned(),
                field: Some("definition".to_owned()),
            });
        }
        if existing.kind == CustomCardKind::Code {
            let policy = self.require_policy()?;
            if policy == CodeCardsPolicy::Off {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        let validated = validate_card(
            existing.kind,
            &request.title,
            &request.description,
            request.stock,
            request.default_width,
            request.default_rows,
            request.definition,
        )?;
        if validated.capabilities.has_custom_code {
            let policy = self.require_policy()?;
            if policy == CodeCardsPolicy::Off {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        if validated.capabilities.uses_personal_sources {
            return Err(CardError::PrivateWidgetNotShared);
        }
        self.store
            .update(
                CustomCardScope::House,
                admin.user_id(),
                card_id,
                request.expected_revision,
                validated,
            )
            .await
    }

    /// Delete a `scope = 'house'` card (admin only), stripping placements from
    /// shared house layouts and all personal layouts in the same transaction.
    pub async fn delete_house(&self, admin: &Admin, card_id: &str) -> Result<(), CardError> {
        let bumped = self.store.delete_house(admin.user_id(), card_id).await?;
        for shared in bumped {
            self.events
                .publish(Event::LayoutSharedChanged(LayoutSharedChanged {
                    page: shared.page,
                    revision: shared.revision,
                }));
        }
        Ok(())
    }

    /// Snapshot an admin's own personal card (or an existing house card) into a
    /// fresh `scope = 'house'` row (`source_kind = 'house_copy'`).
    pub async fn clone_to_house(
        &self,
        admin: &Admin,
        card_id: &str,
        request: DuplicateCustomCardRequest,
    ) -> Result<CustomCardDetail, CardError> {
        let source = self
            .store
            .get_readable(admin.user_id(), card_id)
            .await?
            .ok_or(CardError::NotFound)?;
        if card_runs_code(source.kind, &source.capabilities) {
            let policy = self.require_policy()?;
            if policy == CodeCardsPolicy::Off {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        let title = request.title.unwrap_or(source.title);
        let validated = validate_card(
            source.kind,
            &title,
            &source.description,
            source.stock,
            source.default_width,
            source.default_rows,
            source.definition,
        )?;
        if card_runs_code(validated.kind, &validated.capabilities) {
            let policy = self.require_policy()?;
            if policy == CodeCardsPolicy::Off {
                return Err(CardError::CodeCardsForbidden);
            }
        }
        if validated.capabilities.uses_personal_sources {
            return Err(CardError::PrivateWidgetNotShared);
        }
        self.store
            .create(
                CustomCardScope::House,
                admin.user_id(),
                CustomCardSource::HouseCopy,
                validated,
            )
            .await
    }

    /// Read instance-wide custom card and Code Card spot counts (admin only).
    pub async fn usage(&self, _admin: &Admin) -> Result<CustomCardUsageResponse, CardError> {
        self.store.usage().await
    }

    // -----------------------------------------------------------------------
    // Per-(user_id, card_id) KV state
    // -----------------------------------------------------------------------

    /// Read all KV entries for `(caller, card_id)`.
    pub async fn get_state(
        &self,
        caller: &Principal,
        card_id: &str,
    ) -> Result<CardStateResponse, CardError> {
        self.store.get_state(caller.user_id(), card_id).await
    }

    /// Upsert one KV entry for `(caller, card_id, key)`.
    pub async fn set_state_key(
        &self,
        caller: &Principal,
        card_id: &str,
        key: &str,
        request: SetCardStateRequest,
    ) -> Result<SetCardStateResponse, CardError> {
        validate_state_key(key).map_err(|err| CardError::InvalidState {
            message: err.message,
            field: err.field,
        })?;
        let value_json =
            validate_state_value(&request.value).map_err(|err| CardError::InvalidState {
                message: err.message,
                field: err.field,
            })?;
        self.store
            .set_state_key(caller.user_id(), card_id, key, request.value, value_json)
            .await
    }

    /// Delete one KV key for `(caller, card_id)`.
    pub async fn delete_state_key(
        &self,
        caller: &Principal,
        card_id: &str,
        key: &str,
    ) -> Result<(), CardError> {
        validate_state_key(key).map_err(|err| CardError::InvalidState {
            message: err.message,
            field: err.field,
        })?;
        self.store
            .delete_state_key(caller.user_id(), card_id, key)
            .await
    }

    /// Delete all KV entries for `(caller, card_id)`.
    pub async fn clear_state(&self, caller: &Principal, card_id: &str) -> Result<(), CardError> {
        self.store.clear_state(caller.user_id(), card_id).await
    }
}

/// Build a default duplicate title (`"<title> (copy)"`) clamped to 60 chars.
fn copy_title(original: &str) -> String {
    const SUFFIX: &str = " (copy)";
    const MAX: usize = 60;
    let max_prefix = MAX - SUFFIX.chars().count();
    let prefix: String = original.trim().chars().take(max_prefix).collect();
    format!("{}{SUFFIX}", prefix.trim_end())
}

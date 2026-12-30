//! Business logic for personal and shared page layouts: policy resolution,
//! role-, service-, and source-preserving projection, optimistic concurrency,
//! reference checks, and live SSE notifications.

use std::collections::HashSet;

use droppedneedle_auth::{Admin, Curator, Principal};
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::events::{Event, EventHub, LayoutSharedChanged};
use droppedneedle_kernel::layouts::PageKey;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{
    CodeCardsPolicy, ContentSecurityPolicyMode, CustomCards, ListenBrainzSettings, Personalization,
    PersonalizationMode, SecuritySettings, SoundAnalysisSettings, listenbrainz_reads_on,
};

use super::models::{
    BoardItem, BuiltinHomeWidget, BuiltinRequirement, BuiltinWidgetInfo, CustomWidgetConfig,
    EditTarget, InheritedPageLayoutResponse, LayoutSource, LayoutStatMetricsResponse,
    PageLayoutDocument, PageLayoutResponse, ResetAllPersonalLayoutsResponse, ResolvedBoardItem,
    ResolvedPageLayoutDocument, SavePageLayoutRequest, SharedPageLayoutResponse, UnavailableReason,
    default_document, merge_missing_builtins,
};
use super::store::{EffectiveStored, LayoutStore, LiveSources, SourceRefs};
use super::validate::{DecodedLayout, decode_lenient, validate_and_serialize};
use crate::cards::models::CustomCardScope;

/// Typed errors produced by [`LayoutService`]. Mapped to HTTP status codes only
/// in `handlers.rs`.
#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    /// Path parameter does not name a known [`PageKey`].
    #[error("unknown page: {0}")]
    UnknownPage(String),
    /// Request body failed structural or capability bounds validation.
    #[error("invalid layout: {message}")]
    InvalidLayout {
        message: String,
        item_id: Option<String>,
    },
    /// A newly added playlist or smart playlist reference does not exist or is
    /// not readable by the caller.
    #[error("invalid widget reference on {item_id}: {message}")]
    InvalidWidgetReference { message: String, item_id: String },
    /// A shared house layout attempted to include a private or personal widget.
    #[error("private widget not allowed in shared layout on {item_id}: {message}")]
    PrivateWidgetNotShared { message: String, item_id: String },
    /// `reset-all` was called while the saved policy is not `house_default`.
    #[error("reset-all requires house_default personalization mode")]
    ResetRequiresHouseDefault,
    /// Personal layout mutation attempted while policy is `force`.
    #[error("personal layouts are locked by server policy")]
    LayoutLocked,
    /// Personalization policy could not be read during a mutating request;
    /// mutations fail closed instead of silently falling back to `allow`.
    #[error("personalization policy is temporarily unavailable")]
    PolicyUnavailable,
    /// Non-admin attempted to add a new `admin_downloads` custom widget.
    #[error("admin widget forbidden on {item_id}")]
    AdminWidgetForbidden { item_id: String },
    /// Caller attempted to place a Code Card disallowed by server policy.
    #[error("code card forbidden on {item_id}")]
    CodeCardsForbidden { item_id: String },
    /// `expected_revision` did not match the stored revision.
    #[error("stale layout revision (current: {current_revision})")]
    StaleRevision { current_revision: i64 },
    /// Database error from the store.
    #[error("layout store error: {0}")]
    Store(#[from] DbError),
}

impl From<rusqlite::Error> for LayoutError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(DbError::from(error))
    }
}

/// Service owning personal and admin shared layout reads and writes.
#[derive(Clone)]
pub struct LayoutService {
    store: LayoutStore,
    personalization: Live<Personalization>,
    custom_cards: Live<CustomCards>,
    security: Live<SecuritySettings>,
    listenbrainz: Live<ListenBrainzSettings>,
    sound_analysis: Live<SoundAnalysisSettings>,
    events: EventHub,
}

impl LayoutService {
    /// Build over the layout store, live policy, security, ListenBrainz, and
    /// sound analysis settings, and event hub.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: LayoutStore,
        personalization: Live<Personalization>,
        custom_cards: Live<CustomCards>,
        security: Live<SecuritySettings>,
        listenbrainz: Live<ListenBrainzSettings>,
        sound_analysis: Live<SoundAnalysisSettings>,
        events: EventHub,
    ) -> Self {
        Self {
            store,
            personalization,
            custom_cards,
            security,
            listenbrainz,
            sound_analysis,
            events,
        }
    }

    /// Sound and mastering figures backing the Home board `stat_ticket` metrics
    /// for `caller`'s own library view. Returns `sound_analysed = 0` while
    /// sound analysis is switched off or unreadable.
    pub async fn stat_metrics(
        &self,
        caller: &Principal,
    ) -> Result<LayoutStatMetricsResponse, LayoutError> {
        let sound_enabled = self
            .sound_analysis
            .read()
            .is_some_and(|section| section.sound_analysis_enabled);
        self.store.stat_metrics(caller, sound_enabled).await
    }

    /// Read personalization mode for read-only requests, degrading to `Allow`
    /// with a warning if the live section could not be read.
    fn read_mode_lenient(&self) -> PersonalizationMode {
        match self.personalization.read() {
            Some(section) => section.mode,
            None => {
                tracing::warn!(
                    "personalization section could not be read; defaulting GET to allow"
                );
                PersonalizationMode::Allow
            }
        }
    }

    /// Read personalization mode for mutating requests, failing closed with
    /// [`LayoutError::PolicyUnavailable`] if the section cannot be read so a
    /// `force` lock or `house_default` gate is never bypassed.
    fn require_mode(&self) -> Result<PersonalizationMode, LayoutError> {
        self.personalization
            .read()
            .map(|section| section.mode)
            .ok_or(LayoutError::PolicyUnavailable)
    }

    /// Read code cards policy for read-only requests, failing closed to `Off`
    /// if the section cannot be read.
    fn read_code_cards_policy_lenient(&self) -> CodeCardsPolicy {
        match self.custom_cards.read() {
            Some(section) => section.code_cards_policy,
            None => {
                tracing::warn!(
                    "custom_cards section could not be read; defaulting GET policy to off"
                );
                CodeCardsPolicy::Off
            }
        }
    }

    /// Read code cards policy for mutating requests, failing closed if unreadable.
    fn require_code_cards_policy(&self) -> Result<CodeCardsPolicy, LayoutError> {
        self.custom_cards
            .read()
            .map(|section| section.code_cards_policy)
            .ok_or(LayoutError::PolicyUnavailable)
    }

    /// Whether the parent web app enforces CSP framing rules (`!= Off`).
    fn csp_enforced(&self) -> bool {
        self.security
            .read()
            .is_none_or(|section| section.content_security_policy != ContentSecurityPolicyMode::Off)
    }

    /// Compute viewer service availability matching `section_prefs.rs`:
    /// ListenBrainz requires both the admin master switch and a linked account;
    /// the native library is always present.
    fn service_availability(&self, listenbrainz_linked: bool) -> ServiceAvailability {
        ServiceAvailability {
            listenbrainz: listenbrainz_reads_on(&self.listenbrainz) && listenbrainz_linked,
            library: true,
        }
    }

    /// Parse `{page}` from a route path.
    pub fn parse_page(raw: &str) -> Result<PageKey, LayoutError> {
        PageKey::parse(raw).ok_or_else(|| LayoutError::UnknownPage(raw.to_owned()))
    }

    /// Resolve the caller's effective layout for `page` with role-, service-,
    /// and source-preserving item availability annotations.
    pub async fn get_personal(
        &self,
        caller: &Principal,
        page: PageKey,
    ) -> Result<PageLayoutResponse, LayoutError> {
        let mode = self.read_mode_lenient();
        let code_cards_policy = self.read_code_cards_policy_lenient();
        let stored = self.store.read_effective(caller.user_id(), page).await?;
        self.build_personal_response(page, mode, code_cards_policy, caller, stored)
            .await
    }

    /// Read the layout the caller would see once their own is dropped: the
    /// house layout under `house_default` or `force` when one is saved,
    /// otherwise the built-in default, projected for the caller.
    pub async fn get_inherited(
        &self,
        caller: &Principal,
        page: PageKey,
    ) -> Result<InheritedPageLayoutResponse, LayoutError> {
        let mode = self.read_mode_lenient();
        let code_cards_policy = self.read_code_cards_policy_lenient();
        let stored = self.store.read_effective(caller.user_id(), page).await?;
        let viewer = ViewerRoles::from_principal(caller);
        let services = self.service_availability(stored.listenbrainz_linked);
        let (house, decoded) = match (mode, stored.shared) {
            (PersonalizationMode::HouseDefault | PersonalizationMode::Force, Some(row)) => {
                (true, decode_lenient(page, &row.document_json))
            }
            _ => (
                false,
                DecodedLayout {
                    document: default_document(page),
                    auto_merged: HashSet::new(),
                },
            ),
        };
        let live = self
            .store
            .check_live_sources(
                caller.user_id(),
                house,
                SourceRefs::collect(&decoded.document),
            )
            .await?;
        Ok(InheritedPageLayoutResponse {
            page,
            document: project_document(
                decoded.document,
                viewer,
                services,
                code_cards_policy,
                &live,
            ),
        })
    }

    /// Validate and save the caller's personal layout for `page`.
    pub async fn save_personal(
        &self,
        caller: &Principal,
        page: PageKey,
        request: SavePageLayoutRequest,
    ) -> Result<PageLayoutResponse, LayoutError> {
        let mode = self.require_mode()?;
        let code_cards_policy = self.require_code_cards_policy()?;
        if mode == PersonalizationMode::Force {
            return Err(LayoutError::LayoutLocked);
        }
        if request.expected_revision < 0 {
            return Err(LayoutError::InvalidLayout {
                message: "expected_revision must be 0 or greater.".to_owned(),
                item_id: None,
            });
        }
        let (mut doc, json) = validate_and_serialize(request.document)?;
        let saved = self
            .store
            .save_personal(
                caller.user_id(),
                page,
                request.expected_revision,
                doc.clone(),
                json,
                caller.is_admin(),
                mode == PersonalizationMode::HouseDefault,
                code_cards_policy,
            )
            .await?;

        let auto_merged = merge_missing_builtins(&mut doc);
        let viewer = ViewerRoles::from_principal(caller);
        let services = self.service_availability(saved.listenbrainz_linked);
        let live = self
            .store
            .check_live_sources(caller.user_id(), false, SourceRefs::collect(&doc))
            .await?;
        let builtins = builtin_catalog(viewer, services, &auto_merged);
        Ok(PageLayoutResponse {
            page,
            mode,
            code_cards_policy,
            can_author_code_cards: code_cards_policy.allows_author(viewer.is_admin),
            csp_enforced: self.csp_enforced(),
            source: LayoutSource::Own,
            edit_targets: edit_targets(mode, viewer.is_admin),
            has_personal_layout: true,
            revision: saved.revision,
            shared_revision: saved.shared_revision,
            updated_at: Some(saved.updated_at),
            document: project_document(doc, viewer, services, code_cards_policy, &live),
            builtins,
        })
    }

    /// Delete the caller's personal layout row for `page`, falling back to the
    /// house layout (in `house_default`) or built-in default (in `allow`).
    pub async fn delete_personal(
        &self,
        caller: &Principal,
        page: PageKey,
    ) -> Result<PageLayoutResponse, LayoutError> {
        let mode = self.require_mode()?;
        let code_cards_policy = self.read_code_cards_policy_lenient();
        if mode == PersonalizationMode::Force {
            return Err(LayoutError::LayoutLocked);
        }
        let stored = self.store.delete_personal(caller.user_id(), page).await?;
        self.build_personal_response(page, mode, code_cards_policy, caller, stored)
            .await
    }

    /// Read the shared house layout for `page` (admin only).
    pub async fn get_shared(
        &self,
        admin: &Admin,
        page: PageKey,
    ) -> Result<SharedPageLayoutResponse, LayoutError> {
        let mode = self.read_mode_lenient();
        let code_cards_policy = self.read_code_cards_policy_lenient();
        let stored = self.store.read_shared(admin.user_id(), page).await?;
        let viewer = ViewerRoles::from_principal(admin);
        let services = self.service_availability(stored.listenbrainz_linked);
        let (is_customized, revision, updated_at, decoded) = match stored.row {
            Some(row) => (
                true,
                row.revision,
                Some(row.updated_at),
                decode_lenient(page, &row.document_json),
            ),
            None => (
                false,
                0,
                None,
                DecodedLayout {
                    document: default_document(page),
                    auto_merged: HashSet::new(),
                },
            ),
        };
        let live = self
            .store
            .check_live_sources(
                admin.user_id(),
                true,
                SourceRefs::collect(&decoded.document),
            )
            .await?;
        let builtins = builtin_catalog(viewer, services, &decoded.auto_merged);
        let csp_enforced = self.csp_enforced();
        Ok(SharedPageLayoutResponse {
            page,
            mode,
            code_cards_policy,
            can_author_code_cards: code_cards_policy.allows_author(viewer.is_admin),
            csp_enforced,
            is_customized,
            revision,
            updated_at,
            updated_by_user_id: stored.updated_by_user_id,
            personal_override_count: stored.personal_override_count,
            document: project_document(
                decoded.document,
                viewer,
                services,
                code_cards_policy,
                &live,
            ),
            builtins,
        })
    }

    /// Validate and save the shared house layout for `page` (admin only), then
    /// notify all connected clients via `layout.shared_changed`.
    pub async fn save_shared(
        &self,
        admin: &Admin,
        page: PageKey,
        request: SavePageLayoutRequest,
    ) -> Result<SharedPageLayoutResponse, LayoutError> {
        let mode = self.require_mode()?;
        let code_cards_policy = self.require_code_cards_policy()?;
        if request.expected_revision < 0 {
            return Err(LayoutError::InvalidLayout {
                message: "expected_revision must be 0 or greater.".to_owned(),
                item_id: None,
            });
        }
        let (mut doc, json) = validate_and_serialize(request.document)?;
        let saved = self
            .store
            .save_shared(
                admin.user_id(),
                page,
                request.expected_revision,
                doc.clone(),
                json,
                code_cards_policy,
            )
            .await?;

        self.events
            .publish(Event::LayoutSharedChanged(LayoutSharedChanged {
                page,
                revision: saved.revision,
            }));

        let auto_merged = merge_missing_builtins(&mut doc);
        let viewer = ViewerRoles::from_principal(admin);
        let services = self.service_availability(saved.listenbrainz_linked);
        let live = self
            .store
            .check_live_sources(admin.user_id(), true, SourceRefs::collect(&doc))
            .await?;
        let builtins = builtin_catalog(viewer, services, &auto_merged);
        let csp_enforced = self.csp_enforced();
        Ok(SharedPageLayoutResponse {
            page,
            mode,
            code_cards_policy,
            can_author_code_cards: code_cards_policy.allows_author(viewer.is_admin),
            csp_enforced,
            is_customized: true,
            revision: saved.revision,
            updated_at: Some(saved.updated_at),
            updated_by_user_id: Some(admin.user_id().to_owned()),
            personal_override_count: saved.personal_override_count,
            document: project_document(doc, viewer, services, code_cards_policy, &live),
            builtins,
        })
    }

    /// Reset the shared house layout back to the built-in default (admin only)
    /// and publish `layout.shared_changed`.
    pub async fn delete_shared(
        &self,
        admin: &Admin,
        page: PageKey,
    ) -> Result<SharedPageLayoutResponse, LayoutError> {
        let mode = self.require_mode()?;
        let code_cards_policy = self.read_code_cards_policy_lenient();
        let deleted = self.store.delete_shared(admin.user_id(), page).await?;
        self.events
            .publish(Event::LayoutSharedChanged(LayoutSharedChanged {
                page,
                revision: 0,
            }));
        let viewer = ViewerRoles::from_principal(admin);
        let services = self.service_availability(deleted.listenbrainz_linked);
        let empty = HashSet::new();
        let builtins = builtin_catalog(viewer, services, &empty);
        let live = LiveSources::default();
        let csp_enforced = self.csp_enforced();
        Ok(SharedPageLayoutResponse {
            page,
            mode,
            code_cards_policy,
            can_author_code_cards: code_cards_policy.allows_author(viewer.is_admin),
            csp_enforced,
            is_customized: false,
            revision: 0,
            updated_at: None,
            updated_by_user_id: None,
            personal_override_count: deleted.personal_override_count,
            document: project_document(
                default_document(page),
                viewer,
                services,
                code_cards_policy,
                &live,
            ),
            builtins,
        })
    }

    /// Clear all personal layout rows for `page` when the saved personalization
    /// policy is `house_default`, and publish `layout.shared_changed`.
    pub async fn reset_all_personal(
        &self,
        _admin: &Admin,
        page: PageKey,
    ) -> Result<ResetAllPersonalLayoutsResponse, LayoutError> {
        if self.require_mode()? != PersonalizationMode::HouseDefault {
            return Err(LayoutError::ResetRequiresHouseDefault);
        }
        let reset = self.store.reset_all_personal(page).await?;
        self.events
            .publish(Event::LayoutSharedChanged(LayoutSharedChanged {
                page,
                revision: reset.shared_revision,
            }));
        Ok(ResetAllPersonalLayoutsResponse {
            page,
            cleared_users: reset.cleared_users,
        })
    }

    async fn build_personal_response(
        &self,
        page: PageKey,
        mode: PersonalizationMode,
        code_cards_policy: CodeCardsPolicy,
        caller: &Principal,
        stored: EffectiveStored,
    ) -> Result<PageLayoutResponse, LayoutError> {
        let viewer = ViewerRoles::from_principal(caller);
        let services = self.service_availability(stored.listenbrainz_linked);
        let has_personal_layout = stored.personal.is_some();
        let personal_revision = stored.personal.as_ref().map_or(0, |row| row.revision);
        let shared_revision = stored.shared.as_ref().map_or(0, |row| row.revision);

        let default_decoded = || DecodedLayout {
            document: default_document(page),
            auto_merged: HashSet::new(),
        };

        let (source, updated_at, decoded) = match mode {
            PersonalizationMode::Allow => match stored.personal {
                Some(row) => (
                    LayoutSource::Own,
                    Some(row.updated_at),
                    decode_lenient(page, &row.document_json),
                ),
                None => (LayoutSource::Default, None, default_decoded()),
            },
            PersonalizationMode::HouseDefault => match stored.personal {
                Some(row) => (
                    LayoutSource::Own,
                    Some(row.updated_at),
                    decode_lenient(page, &row.document_json),
                ),
                None => match stored.shared {
                    Some(row) => (
                        LayoutSource::House,
                        Some(row.updated_at),
                        decode_lenient(page, &row.document_json),
                    ),
                    None => (LayoutSource::Default, None, default_decoded()),
                },
            },
            PersonalizationMode::Force => match stored.shared {
                Some(row) => (
                    LayoutSource::House,
                    Some(row.updated_at),
                    decode_lenient(page, &row.document_json),
                ),
                None => (LayoutSource::Default, None, default_decoded()),
            },
        };

        let shared_playlist_rules = source == LayoutSource::House;
        let live = self
            .store
            .check_live_sources(
                caller.user_id(),
                shared_playlist_rules,
                SourceRefs::collect(&decoded.document),
            )
            .await?;
        let builtins = builtin_catalog(viewer, services, &decoded.auto_merged);

        Ok(PageLayoutResponse {
            page,
            mode,
            code_cards_policy,
            can_author_code_cards: code_cards_policy.allows_author(viewer.is_admin),
            csp_enforced: self.csp_enforced(),
            source,
            edit_targets: edit_targets(mode, viewer.is_admin),
            has_personal_layout,
            revision: personal_revision,
            shared_revision,
            updated_at,
            document: project_document(
                decoded.document,
                viewer,
                services,
                code_cards_policy,
                &live,
            ),
            builtins,
        })
    }
}

/// Capabilities derived once from a signed-in [`Principal`] without touching
/// raw `Role` comparisons.
#[derive(Debug, Clone, Copy)]
struct ViewerRoles {
    is_admin: bool,
    is_curator: bool,
}

impl ViewerRoles {
    fn from_principal(principal: &Principal) -> Self {
        Self {
            is_admin: principal.is_admin(),
            is_curator: Curator::try_from(principal.clone()).is_ok(),
        }
    }
}

/// Per-viewer availability of external and local services required by built-in
/// widgets.
#[derive(Debug, Clone, Copy)]
struct ServiceAvailability {
    listenbrainz: bool,
    library: bool,
}

/// Which layout targets are offered in the page chrome for `mode` and role.
#[must_use]
pub fn edit_targets(mode: PersonalizationMode, is_admin: bool) -> Vec<EditTarget> {
    match (mode, is_admin) {
        (PersonalizationMode::Allow, _) => vec![EditTarget::Own],
        (PersonalizationMode::HouseDefault, false) => vec![EditTarget::Own],
        (PersonalizationMode::HouseDefault, true) => vec![EditTarget::Own, EditTarget::House],
        (PersonalizationMode::Force, false) => Vec::new(),
        (PersonalizationMode::Force, true) => vec![EditTarget::House],
    }
}

fn builtin_unavailable_reason(
    widget: BuiltinHomeWidget,
    viewer: ViewerRoles,
    services: ServiceAvailability,
) -> Option<UnavailableReason> {
    if widget == BuiltinHomeWidget::ImportCard && !viewer.is_curator {
        return Some(UnavailableReason::Role);
    }
    match widget.requires() {
        Some(BuiltinRequirement::Listenbrainz) if !services.listenbrainz => {
            Some(UnavailableReason::Service)
        }
        Some(BuiltinRequirement::Library) if !services.library => Some(UnavailableReason::Service),
        _ => None,
    }
}

fn builtin_catalog(
    viewer: ViewerRoles,
    services: ServiceAvailability,
    auto_merged: &HashSet<BuiltinHomeWidget>,
) -> Vec<BuiltinWidgetInfo> {
    BuiltinHomeWidget::ALL
        .into_iter()
        .map(|widget| {
            let unavailable_reason = builtin_unavailable_reason(widget, viewer, services);
            BuiltinWidgetInfo {
                widget,
                requires: widget.requires(),
                available: unavailable_reason.is_none(),
                unavailable_reason,
                is_new: auto_merged.contains(&widget),
            }
        })
        .collect()
}

fn project_document(
    doc: PageLayoutDocument,
    viewer: ViewerRoles,
    services: ServiceAvailability,
    code_cards_policy: CodeCardsPolicy,
    live: &LiveSources,
) -> ResolvedPageLayoutDocument {
    let items = doc
        .items
        .into_iter()
        .map(|item| project_item(item, viewer, services, code_cards_policy, live))
        .collect();
    ResolvedPageLayoutDocument {
        version: doc.version,
        show_year_in_review: doc.show_year_in_review,
        items,
        hidden: doc.hidden,
    }
}

fn project_item(
    item: BoardItem,
    viewer: ViewerRoles,
    services: ServiceAvailability,
    code_cards_policy: CodeCardsPolicy,
    live: &LiveSources,
) -> ResolvedBoardItem {
    let mut card_meta = None;
    let unavailable_reason = match &item {
        BoardItem::Builtin { widget, .. } => builtin_unavailable_reason(*widget, viewer, services),
        BoardItem::Custom { config, .. } => match config {
            CustomWidgetConfig::AdminDownloads { .. } if !viewer.is_admin => {
                Some(UnavailableReason::Role)
            }
            CustomWidgetConfig::PlaylistShelf { playlist_ids, .. }
                if !playlist_ids.iter().any(|id| live.playlists.contains(id)) =>
            {
                Some(UnavailableReason::SourceGone)
            }
            CustomWidgetConfig::SmartPlaylistShelf {
                smart_playlist_ids, ..
            } if !smart_playlist_ids
                .iter()
                .any(|id| live.smart_playlists.contains(id)) =>
            {
                Some(UnavailableReason::SourceGone)
            }
            CustomWidgetConfig::ArtistSpotlight { artist_id, .. }
                if !live.artists.contains(artist_id) =>
            {
                Some(UnavailableReason::SourceGone)
            }
            _ => None,
        },
        BoardItem::Card { card_id, .. } => match live.cards.get(card_id) {
            None => Some(UnavailableReason::SourceGone),
            Some(card) => {
                card_meta = Some(card);
                if card.runs_code() {
                    match code_cards_policy {
                        CodeCardsPolicy::Off => Some(UnavailableReason::PolicyOff),
                        CodeCardsPolicy::AdminsOnly => {
                            if viewer.is_admin || card.scope == CustomCardScope::House {
                                None
                            } else {
                                Some(UnavailableReason::PolicyOff)
                            }
                        }
                        CodeCardsPolicy::AllUsers => None,
                    }
                } else {
                    None
                }
            }
        },
    };
    let available = unavailable_reason.is_none();
    item.resolve(available, unavailable_reason, card_meta)
}

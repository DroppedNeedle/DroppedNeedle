//! Declared statements, enum CHECK coverage, FK indexes, forget coverage,
//! and mutation-path allowlists for playlist links and track moves.

use std::collections::BTreeMap;
use std::time::Instant;

use droppedneedle_kernel::db::statement::{Declared, Schema, StatementFile};
use regex::Regex;

use super::{column_names, migrated, table_names, texts};
use crate::common::sources::{is_sql_file, split_literals, workspace_sources};

/// Every table with a column whose name ends in `user_id` or a foreign key
/// referencing `auth_users` is named once in `server/forget-coverage.txt` as
/// forgotten, kept with its reason, or not personal, and the list names no
/// other table: a new table about a person fails here until it says what
/// "Forget my history" does to it.
#[test]
fn every_personal_table_says_what_forget_does() {
    let mut listed = BTreeMap::new();
    for line in include_str!("../../../forget-coverage.txt")
        .lines()
        .map(str::trim)
    {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
        let (class, reason) = rest.split_once(':').unwrap_or((rest, ""));
        let class = class.trim();
        assert!(
            ["forgotten", "kept", "not_personal"].contains(&class),
            "{name}: `{class}` is not forgotten, kept or not_personal"
        );
        assert_eq!(
            class == "kept",
            !reason.trim().is_empty(),
            "{name}: a kept table gives its reason, and only a kept one"
        );
        assert!(
            listed.insert(name, class).is_none(),
            "{name} is listed twice"
        );
    }
    let connection = migrated();
    let references_auth_users = |table: &str| -> bool {
        let mut stmt = connection
            .prepare("SELECT \"table\" FROM pragma_foreign_key_list(?1)")
            .unwrap();
        let targets: Vec<String> = stmt
            .query_map([table], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        targets
            .iter()
            .any(|target| target.eq_ignore_ascii_case("auth_users"))
    };
    let personal: Vec<String> = table_names(&connection)
        .into_iter()
        .filter(|table| {
            column_names(&connection, table)
                .iter()
                .any(|column| column.ends_with("user_id"))
                || references_auth_users(table)
        })
        .collect();
    let unlisted: Vec<&String> = personal
        .iter()
        .filter(|table| !listed.contains_key(table.as_str()))
        .collect();
    assert!(
        unlisted.is_empty(),
        "not in forget-coverage.txt: {unlisted:?}"
    );
    let stray: Vec<&&str> = listed
        .keys()
        .filter(|name| !personal.iter().any(|table| table == *name))
        .collect();
    assert!(
        stray.is_empty(),
        "listed but no such table with a user_id column or auth_users FK: {stray:?}"
    );
}

/// Every foreign key has an index whose leading columns are the key's
/// columns: without one, deleting or rekeying a parent row scans the
/// child table once per row. A primary key or unique index counts; a
/// partial index counts only when it leaves out just the rows whose
/// leading column is null, which no parent's lookup reads.
#[test]
fn every_foreign_key_is_indexed() {
    let connection = migrated();
    let mut unindexed = Vec::new();
    for table in table_names(&connection) {
        let keys: Vec<(i64, String)> = connection
            .prepare("SELECT id, \"from\" FROM pragma_foreign_key_list(?1) ORDER BY id, seq")
            .unwrap()
            .query_map([&table], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        if keys.is_empty() {
            continue;
        }
        let mut by_key: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        for (id, column) in keys {
            by_key.entry(id).or_default().push(column);
        }
        let indexes: Vec<(String, bool)> = connection
            .prepare("SELECT name, partial FROM pragma_index_list(?1)")
            .unwrap()
            .query_map([&table], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut leading = Vec::new();
        for (index, partial) in indexes {
            let columns: Vec<String> = connection
                .prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
                .unwrap()
                .query_map([&index], |row| row.get::<_, Option<String>>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .into_iter()
                .flatten()
                .collect();
            if partial {
                let text = texts(
                    &connection,
                    "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    [&index],
                )
                .concat()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
                let not_null = columns
                    .first()
                    .is_some_and(|first| text.ends_with(&format!("where {first} is not null")));
                if !not_null {
                    continue;
                }
            }
            leading.push(columns);
        }
        // An INTEGER PRIMARY KEY is the rowid and has no index of its own.
        leading.push(texts(
            &connection,
            "SELECT name FROM pragma_table_info(?1) WHERE pk = 1 AND upper(type) = 'INTEGER' \
             AND (SELECT COUNT(*) FROM pragma_table_info(?1) WHERE pk > 0) = 1",
            [&table],
        ));
        for columns in by_key.into_values() {
            let mut wanted = columns.clone();
            wanted.sort();
            let covered = leading.iter().any(|index| {
                index.len() >= wanted.len() && {
                    let mut head = index[..wanted.len()].to_vec();
                    head.sort();
                    head == wanted
                }
            });
            if !covered {
                unindexed.push(format!("{table}({})", columns.join(", ")));
            }
        }
    }
    assert!(
        unindexed.is_empty(),
        "foreign keys with no index:\n{}",
        unindexed.join("\n")
    );
}

/// A state column and the values its CHECK must list, read from the enum
/// that reads and writes it.
struct StateColumn {
    table: &'static str,
    column: &'static str,
    values: Vec<&'static str>,
}

fn state<T: Copy>(
    table: &'static str,
    column: &'static str,
    all: &[T],
    text: fn(T) -> &'static str,
) -> StateColumn {
    StateColumn {
        table,
        column,
        values: all.iter().map(|value| text(*value)).collect(),
    }
}

/// Every state column held to its enum.
#[rustfmt::skip]
fn state_columns() -> Vec<StateColumn> {
    use droppedneedle::appearance::{CssThemeVisibility, ThemeChoice, TrackPopularityFlames};
    use droppedneedle::cards::models::{
        CardFeedFormat, CardStock, CustomCardKind, CustomCardScope, CustomCardSource,
    };
    use droppedneedle::layouts::models::WidgetWidth;
    use droppedneedle_acquire::dispatch::DispatchOrigin;
    use droppedneedle_acquire::downloads::landing_rows::ImportOutcome;
    use droppedneedle_acquire::downloads::quarantine::QuarantineReason;
    use droppedneedle_acquire::downloads::state::{AttemptDisposition, AttemptState, TaskStatus};
    use droppedneedle_acquire::drop_import::store::{DropItemStatus, DropJobSource, DropJobStatus};
    use droppedneedle_acquire::held::store::{EntryOrigin, EntryState, FileState, HeldRoot};
    use droppedneedle_acquire::reason::Reason;
    use droppedneedle_acquire::requests::batches::models::{BatchOutcome, BatchSource};
    use droppedneedle_acquire::requests::ledger::{ApprovalState, RequestStatus, WatchKind, WatchState};
    use droppedneedle_acquire::requests::models::RequestKind;
    use droppedneedle_acquire::search_jobs::store::JobStatus;
    use droppedneedle_acquire::spotify_sync::models::{SyncFailure, SyncHold};
    use droppedneedle_auth::federated::password_import::HashScheme;
    use droppedneedle_auth::session::store::SessionKind;
    use droppedneedle_auth::users::models::{ApiKeyScope, LibraryMode};
    use droppedneedle_library::holdings::HoldingState;
    use droppedneedle_library::holdings::songs::MarkState;
    use droppedneedle_auth::users::roles::Role;
    use droppedneedle_catalog::collections::models::{AlbumPick, FiledKind, SourceAlbumKind};
    use droppedneedle_catalog::collections::rotation::RotationIdea;
    use droppedneedle_catalog::collections::store::favorites::FavoriteKind;
    use droppedneedle_catalog::collections::store::ratings::RatedKind;
    use droppedneedle_catalog::concerts::matching::{Confidence, MatchBasis};
    use droppedneedle_catalog::concerts::models::{ConcertStatus, EventSource};
    use droppedneedle_catalog::concerts::store::CheckOutcome;
    use droppedneedle_catalog::discover::cache::PageKind;
    use droppedneedle_catalog::discover::engine::candidate::{BandLinkRole, CandidateKind, PathKind, PathSource};
    use droppedneedle_catalog::discover::listening::band_links::{BandLinkKind, LinkDirection};
    use droppedneedle_catalog::discover::engine::taste::Trend;
    use droppedneedle_catalog::discover::feedback::{FeedbackKind, FeedbackTarget};
    use droppedneedle_catalog::discover::facts::{FactKind, FactSource, ListSource, MeteredSource, Outcome};
    use droppedneedle_catalog::discover::models::{MixTrackKind, TimeMixTrackKind, TimeSlot};
    use droppedneedle_catalog::discover::record::MadeFrom;
    use droppedneedle_catalog::discover::tunings::TuningKind;
    use droppedneedle_catalog::discover::engine::weekly::{Depth, SetDay, ShortReason};
    use droppedneedle_catalog::discover::scheduler::Feature;
    use droppedneedle_compat::jellyfin::ids::IdKind;
    use droppedneedle_compat::shares::ShareKind;
    use droppedneedle_kernel::events::JamPersonState;
    use droppedneedle_kernel::jobs::queue::State as QueueState;
    use droppedneedle_kernel::layouts::PageKey;
    use droppedneedle_kernel::runtime_config::ingest::IngestOutcome;
    use droppedneedle_library::activity::store::EventStream;
    use droppedneedle_library::catalog_actions::ActionKind;
    use droppedneedle_library::contrib::models::{
        AttemptState as IdentificationAttemptState, ContributionState, ResultSource,
    };
    use droppedneedle_library::corrections::models::{
        AlbumAliasKind, ArtistAliasKind, MergeCandidateState,
    };
    use droppedneedle_library::identify::artist_links::{CreditState, ProofSubject};
    use droppedneedle_library::identify::merged_ids::CheckState;
    use droppedneedle_library::identify::models::{
        FingerprintState, IdentifyKind, JobState, MatchFlagState, ReviewState,
    };
    use droppedneedle_library::identity::DecisionSource;
    use droppedneedle_library::identity::remap::RemapOrigin;
    use droppedneedle_library::jobs::models::Control;
    use droppedneedle_library::loudness::LoudnessOutcome;
    use droppedneedle_library::sound::{CuratedSoundTag, SoundOutcome};
    use droppedneedle_library::tags::forensics::{
        FlacMd5Status, TranscodeVerdict, UnmeasurableReason,
    };
    use droppedneedle_library::jobs::{
        ControlRequest, ManagementPhase, OperationKind, OperationState, WorkState,
    };
    use droppedneedle_library::management::models::{
        Eligibility, JobMode, Origin, OverrideMode, TagScope,
    };
    use droppedneedle_library::management::takeover::Cause;
    use droppedneedle_library::publish::OutputKind;
    use droppedneedle_library::publish::journal::{JournalKind, JournalState, MgmtState};
    use droppedneedle_library::publish::snapshots::BlobOwner;
    use droppedneedle_library::repairs::models::{FindingState, Phase as RepairPhase, Purpose};
    use droppedneedle_library::scan::RevisionKind;
    use droppedneedle_library::scan::models::{
        ArtistKind, ArtworkSource, Availability, EffectivePolicy, EndPassName, GenreSource, GroupingSource,
        InventoryState, Phase as StartedPhase, RequestedControl, ScanKind, ScanPhase, ScanState, ScanTrigger, ScopeDiscoveryState, TagProvenance, Verdict,
    };
    use droppedneedle_library::scan::sqlite_store::retag_pairs::{RetagPairReason, RetagPairState};
    use droppedneedle_library::tags::lyrics::LyricsSource;
    use droppedneedle_media::history::{HistoryImportSource, HistoryImportState};
    use droppedneedle_media::playback::events::{PlayClient, PlayEnd, PlayOrigin, PlaySource};
    use droppedneedle_media::playback::forwarding::Service as ScrobbleService;
    use droppedneedle_media::playback::ports::Visibility;
    use droppedneedle_media::scrobblers::models::ScrobblerProblem;
    use droppedneedle_media::remotes::folders::FolderMode;
    use droppedneedle_tool::export::sections::{LinkMode, RefKind};
    use droppedneedle_tool::import::report::ExitCode;

    vec![
        // acquire
        state("acquire_discovery_batch_items", "outcome", &BatchOutcome::ALL, BatchOutcome::as_str),
        state("acquire_discovery_batches", "made_from", &MadeFrom::ALL, MadeFrom::as_str),
        state("acquire_discovery_batches", "request_kind", &RequestKind::ALL, RequestKind::as_str),
        state("acquire_discovery_batches", "source", &BatchSource::ALL, BatchSource::as_str),
        state("acquire_held_entries", "origin", &EntryOrigin::ALL, EntryOrigin::as_str),
        state("acquire_held_entries", "state", &EntryState::ALL, EntryState::as_str),
        state("acquire_held_files", "reason", &Reason::HELD, Reason::code),
        state("acquire_held_files", "root", &HeldRoot::ALL, HeldRoot::as_str),
        state("acquire_held_files", "state", &FileState::ALL, FileState::as_str),
        state("acquire_playlist_syncs", "failure", &SyncFailure::ALL, SyncFailure::as_str),
        state("acquire_playlist_syncs", "grant_state", &ApprovalState::ALL, ApprovalState::as_str),
        state("acquire_playlist_syncs", "hold", &SyncHold::ALL, SyncHold::as_str),
        state("auto_download_approvals", "state", &ApprovalState::ALL, ApprovalState::as_str),
        state("download_attempts", "disposition", &AttemptDisposition::ALL, AttemptDisposition::as_str),
        state("download_attempts", "state", &AttemptState::ALL, AttemptState::as_str),
        state("download_import_decisions", "outcome", &ImportOutcome::ALL, ImportOutcome::as_str),
        state("download_quarantine", "reason", &QuarantineReason::ALL, QuarantineReason::as_str),
        state("download_tasks", "origin", &DispatchOrigin::ALL, DispatchOrigin::as_str),
        state("download_tasks", "status", &TaskStatus::ALL, TaskStatus::as_str),
        state("drop_import_items", "status", &DropItemStatus::ALL, DropItemStatus::as_str),
        state("drop_import_jobs", "status", &DropJobStatus::ALL, DropJobStatus::as_str),
        state("drop_import_jobs", "source", &DropJobSource::ALL, DropJobSource::as_str),
        state("personal_mix_approvals", "state", &ApprovalState::ALL, ApprovalState::as_str),
        state("request_history", "origin", &DispatchOrigin::ALL, DispatchOrigin::as_str),
        state("request_history", "request_kind", &RequestKind::ALL, RequestKind::as_str),
        state("request_history", "status", &RequestStatus::ALL, RequestStatus::as_str),
        state("request_history_requesters", "made_from", &MadeFrom::ALL, MadeFrom::as_str),
        state("search_jobs", "status", &JobStatus::ALL, JobStatus::as_str),
        state("wanted_watches", "kind", &WatchKind::ALL, WatchKind::as_str),
        state("wanted_watches", "state", &WatchState::ALL, WatchState::as_str),
        // catalog
        state("catalog_artist_event_checks", "last_status", &CheckOutcome::ALL, CheckOutcome::as_str),
        state("catalog_artist_event_checks", "source", &EventSource::ALL, EventSource::as_str),
        state("catalog_artist_event_resolutions", "match_basis", &MatchBasis::ALL, MatchBasis::as_str),
        state("catalog_artist_event_resolutions", "source", &EventSource::ALL, EventSource::as_str),
        state("catalog_artist_event_source_ids", "source", &EventSource::ALL, EventSource::as_str),
        state("catalog_artist_neighbours", "source", &ListSource::ALL, ListSource::as_str),
        state("catalog_background_read_days", "source", &MeteredSource::ALL, MeteredSource::as_str),
        state("catalog_band_links", "direction", &LinkDirection::ALL, LinkDirection::as_str),
        state("catalog_band_links", "kind", &BandLinkKind::ALL, BandLinkKind::as_str),
        state("catalog_cached_pages", "page", &PageKind::ALL, PageKind::as_str),
        state("catalog_mix_tracks", "kind", &MixTrackKind::ALL, MixTrackKind::as_str),
        state("catalog_time_mix_tracks", "kind", &TimeMixTrackKind::ALL, TimeMixTrackKind::as_str),
        state("catalog_time_mixes", "slot", &TimeSlot::ALL, TimeSlot::as_str),
        state("catalog_discover_activity", "feature", &Feature::ALL, Feature::as_str),
        state("catalog_discover_candidate_paths", "fact_role", &BandLinkRole::ALL, BandLinkRole::as_str),
        state("catalog_discover_candidate_paths", "kind", &PathKind::ALL, PathKind::as_str),
        state("catalog_discover_candidate_paths", "source", &PathSource::ALL, PathSource::as_str),
        state("catalog_discover_candidates", "kind", &CandidateKind::ALL, CandidateKind::as_str),
        state("catalog_discover_feedback", "kind", &FeedbackKind::ALL, FeedbackKind::as_str),
        state("catalog_discover_feedback", "made_from", &MadeFrom::ALL, MadeFrom::as_str),
        state("catalog_discover_feedback", "target", &FeedbackTarget::ALL, FeedbackTarget::as_str),
        state("catalog_discover_picks", "feedback_kind", &FeedbackKind::ALL, FeedbackKind::as_str),
        state("catalog_discover_picks", "first_surface", &MadeFrom::ALL, MadeFrom::as_str),
        state("catalog_discover_picks", "requested_from", &MadeFrom::ALL, MadeFrom::as_str),
        state("catalog_discover_pool_builds", "depth", &Depth::ALL, Depth::as_str),
        state("catalog_discover_prefs", "depth", &Depth::ALL, Depth::as_str),
        state("catalog_discover_prefs", "set_day", &SetDay::ALL, SetDay::as_str),
        state("catalog_discover_tunings", "kind", &TuningKind::ALL, TuningKind::as_str),
        state("catalog_fact_fetches", "kind", &FactKind::ALL, FactKind::as_str),
        state("catalog_fact_fetches", "outcome", &Outcome::ALL, Outcome::as_str),
        state("catalog_fact_fetches", "source", &FactSource::ALL, FactSource::as_str),
        state("catalog_jam_people", "state", &JamPersonState::ALL, JamPersonState::as_str),
        state("catalog_live_event_feed", "match_confidence", &Confidence::ALL, Confidence::as_str),
        state("catalog_live_event_feed", "source", &EventSource::ALL, EventSource::as_str),
        state("catalog_live_event_feed", "status", &ConcertStatus::ALL, ConcertStatus::as_str),
        state("catalog_playlist_source_songs", "album_kind", &SourceAlbumKind::ALL, SourceAlbumKind::as_str),
        state("catalog_playlist_source_songs", "album_pick", &AlbumPick::ALL, AlbumPick::as_str),
        state("catalog_playlist_source_songs", "filed_kind", &FiledKind::ALL, FiledKind::as_str),
        state("catalog_rotation_lists", "idea", &RotationIdea::ALL, RotationIdea::as_str),
        state("catalog_taste_groups", "trend", &Trend::ALL, Trend::as_str),
        state("catalog_user_favorites", "item_kind", &FavoriteKind::ALL, FavoriteKind::as_str),
        state("catalog_user_ratings", "item_kind", &RatedKind::ALL, RatedKind::as_str),
        state("media_server_play_counts", "item_kind", &RatedKind::ALL, RatedKind::as_str),
        state("catalog_weekly_sets", "depth", &Depth::ALL, Depth::as_str),
        state("catalog_weekly_sets", "short_reason", &ShortReason::ALL, ShortReason::as_str),
        // compat
        state("compat_jellyfin_ids", "kind", &IdKind::ALL, IdKind::as_str),
        state("compat_shares", "kind", &ShareKind::ALL, ShareKind::as_str),
        // kernel
        state("config_ingests", "outcome", &IngestOutcome::ALL, IngestOutcome::as_str),
        state("durable_jobs", "state", &QueueState::ALL, QueueState::as_str),
        // media
        state("media_history_imports", "source", &HistoryImportSource::ALL, HistoryImportSource::as_str),
        state("media_history_imports", "state", &HistoryImportState::ALL, HistoryImportState::as_str),
        state("media_navidrome_folder_preferences", "mode", &FolderMode::ALL, FolderMode::as_str),
        state("media_playback_events", "came_from", &PlayOrigin::ALL, PlayOrigin::as_str),
        state("media_playback_events", "client", &PlayClient::ALL, PlayClient::as_str),
        state("media_playback_events", "ended_by", &PlayEnd::ALL, PlayEnd::as_str),
        state("media_playback_events", "source", &PlaySource::ALL, PlaySource::as_str),
        state("media_scrobble_status", "service", &ScrobbleService::ALL, ScrobbleService::as_str),
        state("media_scrobbler_links", "problem", &ScrobblerProblem::ALL, ScrobblerProblem::as_str),
        state("user_listening_prefs", "now_playing_visibility", &Visibility::ALL, Visibility::as_str),
        // tool
        state("import_pending_links", "mode", &LinkMode::ALL, LinkMode::as_str),
        state("import_pending_links", "ref_kind", &RefKind::ALL, RefKind::as_str),
        state("import_runs", "exit_code", &ExitCode::ALL, ExitCode::as_str),
        // app
        state("app_card_feeds", "format", &CardFeedFormat::ALL, CardFeedFormat::as_str),
        state("app_custom_cards", "default_width", &WidgetWidth::ALL, WidgetWidth::as_str),
        state("app_custom_cards", "kind", &CustomCardKind::ALL, CustomCardKind::as_str),
        state("app_custom_cards", "scope", &CustomCardScope::ALL, CustomCardScope::as_str),
        state("app_custom_cards", "source_kind", &CustomCardSource::ALL, CustomCardSource::as_str),
        state("app_custom_cards", "stock", &CardStock::ALL, CardStock::as_str),
        state("app_page_layouts", "page", &PageKey::ALL, PageKey::as_str),
        state("app_shared_page_layouts", "page", &PageKey::ALL, PageKey::as_str),
        state("app_user_appearances", "theme", &ThemeChoice::ALL, ThemeChoice::as_str),
        state("app_user_appearances", "track_popularity_flames", &TrackPopularityFlames::ALL, TrackPopularityFlames::as_str),
        state("app_css_themes", "visibility", &CssThemeVisibility::ALL, CssThemeVisibility::as_str),
        state("app_notification_targets", "scope", &droppedneedle::notifications::NotificationScope::ALL, droppedneedle::notifications::NotificationScope::as_str),
        state("app_notification_targets", "kind", &droppedneedle::notifications::NotificationKind::ALL, droppedneedle::notifications::NotificationKind::as_str),
        state("app_notification_targets", "last_error_code", &droppedneedle::notifications::DeliveryErrorCode::ALL, droppedneedle::notifications::DeliveryErrorCode::as_str),
        state("app_notification_outbox", "event_kind", &droppedneedle::notifications::NotificationEventKind::ALL, droppedneedle::notifications::NotificationEventKind::as_str),
        // auth
        state("auth_api_keys", "scope", &ApiKeyScope::ALL, ApiKeyScope::as_str),
        state("auth_providers", "hash_scheme", &HashScheme::ALL, |scheme| scheme.as_tag()),
        state("auth_tokens", "session_kind", &SessionKind::ALL, SessionKind::as_str),
        state("auth_users", "library_mode", &LibraryMode::ALL, LibraryMode::as_str),
        state("auth_users", "role", &Role::ALL, Role::as_str),
        // library
        state("library_album_match_state", "state", &MatchFlagState::ALL, MatchFlagState::as_str),
        state("library_album_takeovers", "cause", &Cause::ALL, Cause::as_str),
        state("library_artist_credit_proofs", "subject_kind", &ProofSubject::ALL, ProofSubject::as_str),
        state("library_artist_reconciliation_state", "state", &CreditState::ALL, CreditState::as_str),
        state("library_audio_fingerprint_outcomes", "state", &FingerprintState::ALL, FingerprintState::as_str),
        state("library_catalog_actions", "action_kind", &ActionKind::ALL, ActionKind::as_str),
        state("library_contribution_drafts", "result_source", &ResultSource::ALL, ResultSource::as_str),
        state("library_contribution_drafts", "state", &ContributionState::ALL, ContributionState::as_str),
        state("library_edition_remap_queue", "origin", &RemapOrigin::ALL, RemapOrigin::as_str),
        state("library_event_stream_revisions", "stream_kind", &EventStream::ALL, EventStream::as_str),
        state("library_identification_attempts", "state", &IdentificationAttemptState::ALL, IdentificationAttemptState::as_str),
        state("library_identify_artist_id_checks", "state", &CheckState::ALL, CheckState::as_str),
        state("library_identify_jobs", "kind", &IdentifyKind::ALL, IdentifyKind::as_str),
        state("library_identify_jobs", "state", &JobState::ALL, JobState::as_str),
        state("library_identify_reviews", "state", &ReviewState::ALL, ReviewState::as_str),
        state("library_identity_repair_findings", "state", &FindingState::ALL, FindingState::as_str),
        state("library_loudness_measurements", "outcome", &LoudnessOutcome::ALL, LoudnessOutcome::as_str),
        state("library_loudness_measurements", "flac_md5_status", &FlacMd5Status::ALL, FlacMd5Status::as_str),
        state("library_loudness_measurements", "transcode_verdict", &TranscodeVerdict::ALL, TranscodeVerdict::as_str),
        state("library_loudness_measurements", "unmeasurable_reason", &UnmeasurableReason::ALL, UnmeasurableReason::as_str),
        state("library_sound_analyses", "outcome", &SoundOutcome::ALL, SoundOutcome::as_str),
        state("library_track_sound_tags", "tag_slug", &CuratedSoundTag::ALL, CuratedSoundTag::as_str),
        state("library_management_job_snapshots", "mode", &JobMode::ALL, JobMode::as_str),
        state("library_management_job_snapshots", "origin", &Origin::ALL, Origin::as_str),
        state("library_management_job_snapshots", "phase", &ManagementPhase::ALL, ManagementPhase::as_str),
        state("library_management_overrides", "mode", &OverrideMode::ALL, OverrideMode::as_str),
        state("library_management_overrides", "subject_kind", &TagScope::ALL, TagScope::as_str),
        state("library_management_plan_items", "eligibility", &Eligibility::ALL, Eligibility::as_str),
        state("library_operation_control_idempotency", "control", &Control::ALL, Control::as_str),
        state("library_operation_jobs", "control_request", &ControlRequest::ALL, ControlRequest::as_str),
        state("library_operation_jobs", "kind", &OperationKind::ALL, OperationKind::as_str),
        state("library_operation_jobs", "state", &OperationState::ALL, OperationState::as_str),
        state("library_operation_work", "state", &WorkState::ALL, WorkState::as_str),
        state("library_publish_journal", "commit_as", &MgmtState::ALL, MgmtState::as_str),
        state("library_publish_journal", "kind", &JournalKind::ALL, JournalKind::as_str),
        state("library_publish_journal", "state", &JournalState::ALL, JournalState::as_str),
        state("library_publish_blob_refs", "owner_kind", &BlobOwner::ALL, BlobOwner::as_str),
        state("library_publish_outputs", "kind", &OutputKind::ALL, OutputKind::as_str),
        state("library_repair_snapshots", "phase", &RepairPhase::ALL, RepairPhase::as_str),
        state("library_repair_snapshots", "purpose", &Purpose::ALL, Purpose::as_str),
        state("library_retag_pairs", "reason", &RetagPairReason::ALL, RetagPairReason::as_str),
        state("library_retag_pairs", "state", &RetagPairState::ALL, RetagPairState::as_str),
        state("library_scan_failures", "phase", &StartedPhase::ALL, StartedPhase::as_str),
        state("library_scan_inventory", "comparison_result", &Verdict::ALL, Verdict::as_str),
        state("library_scan_inventory", "effective_policy", &EffectivePolicy::ALL, EffectivePolicy::as_str),
        state("library_scan_inventory", "processing_state", &InventoryState::ALL, InventoryState::as_str),
        state("library_scan_run_scopes", "discovery_state", &ScopeDiscoveryState::ALL, ScopeDiscoveryState::as_str),
        state("library_scan_run_scopes", "effective_policy", &EffectivePolicy::ALL, EffectivePolicy::as_str),
        state("library_scan_runs", "kind", &ScanKind::ALL, ScanKind::as_str),
        state("library_scan_runs", "next_end_pass", &EndPassName::ALL, EndPassName::as_str),
        state("library_scan_runs", "phase", &ScanPhase::ALL, ScanPhase::as_str),
        state("library_scan_runs", "requested_control", &RequestedControl::ALL, RequestedControl::as_str),
        state("library_scan_runs", "resume_phase", &ScanPhase::ALL, ScanPhase::as_str),
        state("library_scan_runs", "state", &ScanState::ALL, ScanState::as_str),
        state("library_scan_runs", "trigger", &ScanTrigger::ALL, ScanTrigger::as_str),
        state("library_user_albums", "state", &HoldingState::ALL, HoldingState::as_str),
        state("library_user_track_marks", "state", &MarkState::ALL, MarkState::as_str),
        state("local_album_aliases", "kind", &AlbumAliasKind::ALL, AlbumAliasKind::as_str),
        state("local_album_artwork", "source", &ArtworkSource::ALL, ArtworkSource::as_str),
        state("local_album_external_identities", "decision_source", &DecisionSource::ALL, DecisionSource::as_str),
        state("local_albums", "grouping_source", &GroupingSource::ALL, GroupingSource::as_str),
        state("local_artist_aliases", "kind", &ArtistAliasKind::ALL, ArtistAliasKind::as_str),
        state("local_artist_external_identities", "decision_source", &DecisionSource::ALL, DecisionSource::as_str),
        state("local_artist_merge_candidates", "state", &MergeCandidateState::ALL, MergeCandidateState::as_str),
        state("local_artists", "kind", &ArtistKind::ALL, ArtistKind::as_str),
        state("local_track_external_identities", "decision_source", &DecisionSource::ALL, DecisionSource::as_str),
        state("local_track_genres", "source", &GenreSource::ALL, GenreSource::as_str),
        state("local_track_lyrics", "source", &LyricsSource::ALL, LyricsSource::as_str),
        state("local_tracks", "album_artist_provenance", &TagProvenance::ALL, TagProvenance::as_str),
        state("local_tracks", "album_title_provenance", &TagProvenance::ALL, TagProvenance::as_str),
        state("local_tracks", "applied_policy", &EffectivePolicy::ALL, EffectivePolicy::as_str),
        state("local_tracks", "availability", &Availability::ALL, Availability::as_str),
        state("local_tracks", "membership_source", &GroupingSource::ALL, GroupingSource::as_str),
        state("local_tracks", "stat_revision_kind", &RevisionKind::ALL, RevisionKind::as_str),
        state("local_tracks", "title_provenance", &TagProvenance::ALL, TagProvenance::as_str),
        state(
            "catalog_smart_playlists",
            "sort",
            &droppedneedle_catalog::local::rules::SmartPlaylistSort::ALL,
            droppedneedle_catalog::local::rules::SmartPlaylistSort::as_str,
        ),
        state(
            "catalog_smart_playlists",
            "sort_order",
            &droppedneedle_catalog::local::models::ListOrder::ALL,
            droppedneedle_catalog::local::models::ListOrder::as_str,
        ),
        state(
            "library_audio_health_dismissals",
            "category",
            &droppedneedle_library::audio_health::AudioHealthDismissalCategory::ALL,
            droppedneedle_library::audio_health::AudioHealthDismissalCategory::as_str,
        ),
    ]
}

/// Why a download source column holds no closed set.
const DOWNLOAD_SOURCE: &str = "a download source; a plugin's is plugin:<name>";

/// State-like TEXT columns not held to an enum, with the reason: they hold
/// something else, or a set with no end.
#[rustfmt::skip]
const NOT_STATE: &[(&str, &str, &str)] = &[
    ("acquire_held_files", "source", DOWNLOAD_SOURCE),
    ("auth_oidc_states", "state", "a random sign-in token"),
    ("auto_download_approvals", "source", "a label for what filed the ask, carried from v2 as written"),
    ("catalog_cached_pages", "source", "the MusicBrainz source's cache namespace"),
    ("catalog_discover_activity", "source", "the MusicBrainz source's cache namespace"),
    ("catalog_user_favorite_names", "item_kind", "its foreign key holds it to catalog_user_favorites"),
    ("download_attempts", "source", DOWNLOAD_SOURCE),
    ("download_quarantine", "source", DOWNLOAD_SOURCE),
    ("download_tasks", "source", DOWNLOAD_SOURCE),
    ("durable_jobs", "kind", "a job kind each area names"),
    ("library_play_history", "source", "where a play was reported from, carried from v2 as written"),
    ("spotify_auth_requests", "state", "a random sign-in token"),
    ("library_management_baselines", "restore_status", "v2's, carried by the upgrade; nothing reads it"),
    ("library_management_blobs", "kind", "v2's, carried by the upgrade; nothing reads it"),
    ("library_management_metadata_snapshots", "entity_kind", "a provider's entity type"),
    ("local_album_artists", "role", "credits carried from v2 keep v2's role names"),
    ("local_album_external_identities", "provider_source_mode", "v2's, carried by the upgrade; nothing reads it"),
    ("local_artist_external_identities", "provider_source_mode", "v2's, carried by the upgrade; nothing reads it"),
    ("local_entity_source_links", "decision_source", "v2's, carried by the upgrade; nothing reads it"),
    ("local_track_artists", "role", "credits carried from v2 keep v2's role names"),
    ("local_track_external_identities", "provider_source_mode", "v2's, carried by the upgrade; nothing reads it"),
    ("local_tracks", "ingest_source", "how a file came in; v2's rows and provenance name their own"),
    ("wanted_seen_candidates", "source", DOWNLOAD_SOURCE),
];

/// Every state column's CHECK lists exactly its enum's values. A column
/// counts as state when it has a `CHECK (column IN (...))` list or is TEXT
/// with a name ending in a state word; each is registered with its enum or
/// exempt with a reason.
#[test]
fn every_state_column_lists_exactly_its_enums_values() {
    let named_state =
        Regex::new(r"(^|_)(state|status|phase|role|kind|mode|source|origin|disposition)$").unwrap();
    // `column NOT IN (...)` matches with `NOT` as the column, and is skipped.
    let listed_values =
        Regex::new(r#"(?i)\b"?(\w+)"?\s+IN\s*\(\s*('[^']*'(?:\s*,\s*'[^']*')*)\s*\)"#).unwrap();
    let connection = migrated();
    let tables: Vec<(String, String)> = connection
        .prepare(
            "SELECT name, sql FROM sqlite_master WHERE type = 'table' \
             AND sql NOT LIKE 'CREATE VIRTUAL%' AND name NOT LIKE 'sqlite_%' \
             AND name NOT LIKE 'local_tracks_fts_%' ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    let mut checked: BTreeMap<(String, String), std::collections::BTreeSet<String>> =
        BTreeMap::new();
    let mut columns = std::collections::BTreeSet::new();
    let mut state_like = std::collections::BTreeSet::new();
    for (table, sql) in &tables {
        for found in listed_values.captures_iter(sql) {
            if found[1].eq_ignore_ascii_case("not") {
                continue;
            }
            let values = found[2]
                .split(',')
                .map(|value| value.trim().trim_matches('\'').to_owned());
            checked
                .entry((table.clone(), found[1].to_owned()))
                .or_default()
                .extend(values);
        }
        let info: Vec<(String, String)> = connection
            .prepare("SELECT name, upper(type) FROM pragma_table_info(?1)")
            .unwrap()
            .query_map([table], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for (column, kind) in info {
            if kind == "TEXT" && named_state.is_match(&column) {
                state_like.insert((table.clone(), column.clone()));
            }
            columns.insert((table.clone(), column));
        }
    }

    let mut problems = Vec::new();
    let registered = state_columns();
    let mut entries: Vec<(&str, &str, &str)> = registered
        .iter()
        .map(|row| (row.table, row.column, "registered"))
        .collect();
    entries.extend(
        NOT_STATE
            .iter()
            .map(|(table, column, _)| (*table, *column, "not state")),
    );
    let mut accounted = BTreeMap::new();
    for (table, column, list) in entries {
        let key = (table.to_owned(), column.to_owned());
        if !columns.contains(&key) {
            problems.push(format!("{table}.{column} ({list}) is not in the schema"));
        }
        if let Some(earlier) = accounted.insert(key, list) {
            problems.push(format!(
                "{table}.{column} is listed as {earlier} and as {list}"
            ));
        }
    }

    for row in &registered {
        let wanted: std::collections::BTreeSet<String> =
            row.values.iter().map(|value| (*value).to_owned()).collect();
        if wanted.len() != row.values.len() {
            problems.push(format!(
                "{}.{}: its enum spells two values the same",
                row.table, row.column
            ));
        }
        match checked.get(&(row.table.to_owned(), row.column.to_owned())) {
            None => problems.push(format!("{}.{} has no CHECK list", row.table, row.column)),
            Some(listed) if *listed != wanted => problems.push(format!(
                "{}.{}: only the CHECK lists {:?}, only the enum has {:?}",
                row.table,
                row.column,
                listed.difference(&wanted).collect::<Vec<_>>(),
                wanted.difference(listed).collect::<Vec<_>>(),
            )),
            Some(_) => {}
        }
    }
    for key in checked.keys().chain(state_like.iter()) {
        if !accounted.contains_key(key) {
            problems.push(format!(
                "{}.{} holds a state: register its enum here, or say why it is not one",
                key.0, key.1
            ));
        }
    }
    problems.sort();
    problems.dedup();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A crate's list of its `sql.rs` files.
type StatementFiles = fn() -> Vec<StatementFile>;

/// Every crate that holds a `sql.rs`, by its folder under `server/` (`.`
/// for the server crate), with the function that lists its files.
pub(super) const REGISTRIES: &[(&str, StatementFiles)] = &[
    (
        "kernel",
        droppedneedle_kernel::test_support::statement_files,
    ),
    ("auth", droppedneedle_auth::test_support::statement_files),
    (
        "catalog",
        droppedneedle_catalog::test_support::statement_files,
    ),
    (
        "acquire",
        droppedneedle_acquire::test_support::statement_files,
    ),
    (
        "library",
        droppedneedle_library::test_support::statement_files,
    ),
    (
        "plugins",
        droppedneedle_plugins::test_support::statement_files,
    ),
    ("media", droppedneedle_media::test_support::statement_files),
    (
        "compat",
        droppedneedle_compat::test_support::statement_files,
    ),
    ("tool", droppedneedle_tool::test_support::statement_files),
    (".", droppedneedle::test_support::statement_files),
];

/// The crate name of a folder under `server/`.
fn crate_of(folder: &str) -> String {
    if folder == "." {
        "droppedneedle".to_owned()
    } else {
        format!("droppedneedle_{folder}")
    }
}

/// The crate folder of a `sql.rs` (or `sql/` module file) on disk and the
/// module it must register as: `catalog/src/a/sql.rs` and
/// `catalog/src/a/sql/mod.rs` are `droppedneedle_catalog::a::sql`, and
/// `src/a/sql.rs` is `droppedneedle::a::sql`.
fn module_of(path: &str) -> (&str, String) {
    let (folder, rest) = match path.strip_prefix("src/") {
        Some(rest) => (".", rest),
        None => path.split_once("/src/").expect("a source path"),
    };
    let module = if let Some((prefix, _)) = rest.split_once("/sql/") {
        format!("{prefix}::sql").replace('/', "::")
    } else if rest.starts_with("sql/") {
        "sql".to_owned()
    } else {
        rest.trim_end_matches(".rs").replace('/', "::")
    };
    (folder, format!("{}::{module}", crate_of(folder)))
}

/// Declarations written in a `sql.rs`: every `NAME = ...` line, inside the
/// `sql!` block or a constant beside it.
fn declarations_in(text: &str) -> usize {
    let (code, _) = split_literals(text);
    Regex::new(
        r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:const|static|fragment|family)\s+)?[A-Z][A-Z0-9_]*\s*(?::[^=\n]*)?=[^=>]",
    )
    .unwrap()
    .find_iter(&code)
    .count()
}

/// The importer's statements run on the target with the export bundle
/// attached.
pub(super) const IMPORT_MODULE: &str = "droppedneedle_tool::import::";

/// A copy of the migrated template with a bundle attached that holds every
/// column of every section spec.
fn import_target(dir: &crate::common::ScratchDir) -> rusqlite::Connection {
    let bundle_path = dir.join("bundle.db");
    let bundle = rusqlite::Connection::open(&bundle_path).expect("bundle opens");
    for section in droppedneedle_tool::export::sections::ALL {
        let columns = section
            .columns
            .iter()
            .map(|column| format!("\"{}\"", column.name))
            .collect::<Vec<_>>()
            .join(", ");
        bundle
            .execute_batch(&format!("CREATE TABLE \"{}\" ({columns})", section.name))
            .expect("section table builds");
    }
    drop(bundle);
    let path = dir.join("import-target.db");
    crate::common::migrated_db(&path);
    let target = rusqlite::Connection::open(&path).expect("template copy opens");
    target
        .execute(
            "ATTACH DATABASE ?1 AS bundle",
            [bundle_path.to_string_lossy()],
        )
        .expect("bundle attaches");
    target
}

/// Prepare one statement, and refuse a text holding more than one.
fn prepare_one(connection: &rusqlite::Connection, name: &str, text: &str) -> Option<String> {
    use rusqlite::fallible_iterator::FallibleIterator as _;
    let mut batch = rusqlite::Batch::new(connection, text);
    match batch.next() {
        Err(error) => Some(format!("{name}: {error}")),
        Ok(None) => Some(format!("{name}: holds no statement")),
        Ok(Some(_)) => match batch.next() {
            Ok(None) => None,
            Ok(Some(_)) => Some(format!("{name}: holds more than one statement")),
            Err(error) => Some(format!("{name}: holds more than one statement ({error})")),
        },
    }
}

/// A `row` reads by position, so the columns a statement answers must be the
/// struct's fields, by name and in order.
fn row_mismatch(
    connection: &rusqlite::Connection,
    shape: &droppedneedle_kernel::db::statement::RowShape,
    statement: &str,
    text: &str,
) -> Option<String> {
    let prepared = connection.prepare(text).ok()?;
    let answers: Vec<&str> = prepared.column_names().collect();
    (answers != shape.columns()).then(|| {
        format!(
            "{} reads {}: the statement answers {answers:?}, the struct has {:?}",
            shape.name(),
            statement,
            shape.columns()
        )
    })
}

/// Decision 5: every declared statement, and every statement a family can
/// make, prepares against the migrated schema, or a `schema = V2` block's
/// against the v2 fixture database, or the importer's against the migrated
/// schema with a bundle attached, so a renamed column or a dropped table
/// fails here. Every `sql.rs` on disk is registered under the
/// module its path names, with as many declarations as its text holds.
/// Preparing does not check how many values a call site binds, that a
/// column list matches its row mapper, or the query plan.
#[test]
fn every_registered_statement_prepares() {
    let started = Instant::now();
    let mut wrong = Vec::new();

    let mut on_disk: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for source in workspace_sources() {
        if !is_sql_file(&source.path) || source.is_unit_test_file() {
            continue;
        }
        let (folder, module) = module_of(&source.path);
        if !REGISTRIES.iter().any(|(row, _)| *row == folder) {
            wrong.push(format!(
                "{}: crate folder `{folder}` holds a sql.rs and has no row here",
                source.path
            ));
        }
        let count = declarations_in(&source.text);
        on_disk
            .entry(module)
            .and_modify(|(path, written)| {
                *written += count;
                if source.path.ends_with("/sql/mod.rs") || source.path == "src/sql/mod.rs" {
                    *path = source.path.clone();
                }
            })
            .or_insert_with(|| (source.path.clone(), count));
    }

    let mut registered = BTreeMap::new();
    for (folder, list) in REGISTRIES {
        let files = list();
        if files.is_empty() {
            wrong.push(format!("`{folder}` has a row but lists no sql.rs"));
        }
        for file in files {
            if !file.module.starts_with(&format!("{}::", crate_of(folder))) {
                wrong.push(format!(
                    "{}: listed by `{folder}`, another crate",
                    file.module
                ));
            }
            if registered
                .insert(file.module, (file.schema, file.declared))
                .is_some()
            {
                wrong.push(format!("{}: listed twice", file.module));
            }
        }
    }

    for (module, (path, written)) in &on_disk {
        match registered.get(module.as_str()) {
            None => wrong.push(format!("{path}: missing from its crate's list of sql.rs files")),
            Some((_, declared))
                if declared.iter().filter(|one| !matches!(one, Declared::Row(_))).count()
                    != *written =>
            {
                wrong.push(format!(
                    "{path}: {written} declarations written, {} registered; declare SQL only inside its sql! block",
                    declared.len()
                ))
            }
            Some(_) => {}
        }
    }
    for module in registered.keys() {
        if !on_disk.contains_key(*module) {
            wrong.push(format!(
                "{module}: registered, but no sql.rs is at its path (a sql.rs is never reached through #[path])"
            ));
        }
    }

    let dir = crate::common::ScratchDir::new("statements");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");
    let v2_root = dir.join("v2");
    droppedneedle_tool::test_support::fixture::build_v2_fixture(&v2_root)
        .expect("v2 fixture builds");
    let v2 = rusqlite::Connection::open(v2_root.join("cache").join("library.db"))
        .expect("v2 fixture opens");
    let cache =
        rusqlite::Connection::open(dir.join("metadata-cache.db")).expect("cache file opens");
    cache
        .execute_batch(droppedneedle_kernel::db::cache::SCHEMA)
        .expect("cache schema builds");
    let import = import_target(&dir);
    let (mut statements, mut families, mut made) = (0, 0, 0);
    for (module, schema, declared) in registered.iter().flat_map(|(module, (schema, declared))| {
        declared.iter().map(move |one| (*module, *schema, one))
    }) {
        let connection = match schema {
            Schema::App if module.starts_with(IMPORT_MODULE) => &import,
            Schema::App => &app,
            Schema::V2 => &v2,
            Schema::Cache => &cache,
        };
        match declared {
            Declared::Statement(statement) => {
                statements += 1;
                wrong.extend(prepare_one(connection, statement.name(), statement.text()));
            }
            Declared::Family(family) => {
                families += 1;
                match family.texts() {
                    Err(combinations) => wrong.push(format!(
                        "{}: {combinations} combinations, over the limit; split the family",
                        family.name()
                    )),
                    Ok(texts) => {
                        for (at, text) in texts.iter().enumerate() {
                            made += 1;
                            let name = format!("{} (combination {at})", family.name());
                            wrong.extend(prepare_one(connection, &name, text));
                        }
                    }
                }
            }
            Declared::Row(shape) => {
                for statement in shape.statements() {
                    wrong.extend(row_mismatch(
                        connection,
                        shape,
                        statement.name(),
                        statement.text(),
                    ));
                }
                for family in shape.families() {
                    for text in family.texts().unwrap_or_default() {
                        wrong.extend(row_mismatch(connection, shape, family.name(), &text));
                    }
                }
            }
            Declared::Fragment(_) => {}
        }
    }
    eprintln!(
        "prepared {statements} statements and {families} families ({made} statements) from {} files in {:?}",
        registered.len(),
        started.elapsed()
    );
    assert!(wrong.is_empty(), "declared SQL:\n{}", wrong.join("\n"));
}

/// Every statement that links a playlist entry to a library file
/// (`catalog_playlist_tracks.library_file_id`), with how the linked album
/// reaches the owner's library. A song in a person's own playlist puts its
/// album in their library, so each linking path says how it does that.
const PLAYLIST_FILE_LINKS: &[(&str, &str)] = &[
    (
        "droppedneedle_catalog::collections::sql::INSERT_ENTRY",
        "insert_entries, insert_source_entries and rewrite_entries hand the entries they \
         inserted to hold_listed_albums (holdings::from_playlist)",
    ),
    (
        "droppedneedle_catalog::collections::sql::LINK_LIBRARY_COPY",
        "link_library_copies hands the entries it linked to hold_listed_albums",
    ),
    (
        "droppedneedle_library::corrections::sql::REPOINT_PLAYLIST_ROWS",
        "a continuation moves a link to the track that took its place, and \
         follow_moved_albums gives the old album's holders the new one",
    ),
];

/// Every registered statement, read whole (fragments and macros
/// expanded), that sets `catalog_playlist_tracks.library_file_id` to a
/// file is listed in [`PLAYLIST_FILE_LINKS`], so a new linking path fails
/// until it says how the album lands. Clearing a link (`= NULL`) is not
/// linking.
#[test]
fn every_playlist_file_link_is_listed() {
    let writes = Regex::new(
        r"(?i)\b(?:INSERT(?:\s+OR\s+\w+)?\s+INTO|REPLACE\s+INTO|UPDATE(?:\s+OR\s+\w+)?)\s+(?:main\s*\.\s*)?catalog_playlist_tracks\b",
    )
    .unwrap();
    let inserted = Regex::new(r"(?i)\b(?:INSERT|REPLACE)\b[^(]*\(([^)]*)\)").unwrap();
    let assigned =
        Regex::new(r"(?i)(?:\bSET|,)\s*(?:\w+\.)?library_file_id\s*=\s*([^\s,)]+)").unwrap();
    let mut found = std::collections::BTreeSet::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                let (name, texts) = match declared {
                    Declared::Statement(one) => (one.name(), vec![one.text().to_owned()]),
                    Declared::Family(family) => (family.name(), family.texts().unwrap_or_default()),
                    Declared::Fragment(_) | Declared::Row(_) => continue,
                };
                for text in texts {
                    if !writes.is_match(&text) {
                        continue;
                    }
                    let links = inserted
                        .captures(&text)
                        .is_some_and(|columns| columns[1].contains("library_file_id"))
                        || assigned
                            .captures_iter(&text)
                            .any(|value| !value[1].eq_ignore_ascii_case("NULL"));
                    if links {
                        found.insert(name.to_owned());
                    }
                }
            }
        }
    }
    let listed: std::collections::BTreeSet<String> = PLAYLIST_FILE_LINKS
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        found, listed,
        "a statement that links a playlist entry to a library file must put the album in \
         the owner's library and be listed in PLAYLIST_FILE_LINKS"
    );
}

/// Every registered SQL statement that changes `local_tracks.local_album_id`
/// on existing rows, with how each person's `added` albums follow the moved
/// songs. Migration 0230 dropped the per-track trigger in favour of
/// statement-level calls, so any new mover fails until it calls
/// `holdings::follow_moved_albums` or `holdings::follow_album` and is listed
/// here.
const TRACK_ALBUM_MOVES: &[(&str, &str)] = &[
    (
        "droppedneedle_library::corrections::sql::LOCK_TRACKS_TO_ALBUM",
        "membership::regroup retires emptied sources via follow_album and calls \
         follow_moved_albums for live sources",
    ),
    (
        "droppedneedle_library::corrections::sql::MOVE_ALBUM_TRACKS",
        "retag_merge::merge_album calls retire -> retarget_references -> follow_album",
    ),
    (
        "droppedneedle_library::corrections::sql::SET_TRACK_ALBUM",
        "reset::reset calls follow_moved_albums for every destination album that took tracks",
    ),
    (
        "droppedneedle_library::identity::sql::MOVE_TRACK_TO",
        "fold::undo_fold calls follow_moved_albums for (target, source)",
    ),
    (
        "droppedneedle_library::identity::sql::RESTORE_MEMBERSHIP",
        "copies::undo_copy_join calls follow_moved_albums for (survivor, copy)",
    ),
    (
        "droppedneedle_library::repairs::sql::MOVE_TRACKS_TO_ALBUM",
        "repairs::hygiene calls retire -> retarget_references -> follow_album",
    ),
    (
        "droppedneedle_library::scan::sql::MOVE_ALBUM_TRACKS",
        "scan::follow_regrouped calls retarget_references -> follow_album",
    ),
    (
        "droppedneedle_library::scan::sql::WRITE_TRACK_ROW",
        "scan::write_window and scan::adopt_file call follow_moved_albums when moved_from is set",
    ),
];

/// Every registered statement, read whole (fragments and macros expanded),
/// that updates `local_tracks.local_album_id` on existing rows (via `UPDATE`
/// or `INSERT ... ON CONFLICT DO UPDATE`) is listed in [`TRACK_ALBUM_MOVES`],
/// so a new track-moving path fails until it carries each person's `added`
/// albums along.
#[test]
fn every_track_album_move_is_listed() {
    let update_tracks = Regex::new(
        r#"(?is)\bUPDATE(?:\s+OR\s+\w+)?\s+(?:main\s*\.\s*)?(?:"local_tracks"|`local_tracks`|\[local_tracks\]|\blocal_tracks\b).*\bSET\b"#,
    )
    .unwrap();
    let upsert_tracks = Regex::new(
        r#"(?is)\bINSERT(?:\s+OR\s+\w+)?\s+INTO\s+(?:main\s*\.\s*)?(?:"local_tracks"|`local_tracks`|\[local_tracks\]|\blocal_tracks\b).*\bDO\s+UPDATE\s+SET\b"#,
    )
    .unwrap();
    let assigned = Regex::new(
        r#"(?is)(?:\bSET|,)\s*(?:(?:"local_album_id"|`local_album_id`|\[local_album_id\]|\blocal_album_id\b)\s*=|\([^)=]*(?:"local_album_id"|`local_album_id`|\[local_album_id\]|\blocal_album_id\b)[^)=]*\)\s*=)"#,
    )
    .unwrap();
    let mut found = std::collections::BTreeSet::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                let (name, texts) = match declared {
                    Declared::Statement(one) => (one.name(), vec![one.text().to_owned()]),
                    Declared::Family(family) => (
                        family.name(),
                        family.texts().expect("statement family texts must build"),
                    ),
                    Declared::Fragment(_) | Declared::Row(_) => continue,
                };
                for text in texts {
                    if (update_tracks.is_match(&text) || upsert_tracks.is_match(&text))
                        && assigned.is_match(&text)
                    {
                        found.insert(name.to_owned());
                    }
                }
            }
        }
    }
    let listed: std::collections::BTreeSet<String> = TRACK_ALBUM_MOVES
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        found, listed,
        "a statement that updates local_tracks.local_album_id must carry per-user holdings \
         and be listed in TRACK_ALBUM_MOVES"
    );
}

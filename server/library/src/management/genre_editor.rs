//! Assisted album genre editor, artist-wide genre apply, cache-first MB/LB
//! genre suggestions, and keyset-paged album genre cleanup queue.
//!
//! Opening the album genre editor never performs outbound HTTP requests: it
//! reads only local SQLite state, stored MusicBrainz releases, and cached
//! provider responses via [`super::enrich::EnrichmentPort`]. On-demand
//! suggestion refreshes dial only uncached providers at `UserInitiated`
//! priority. All audio-file header checks go through the publish sandbox and
//! [`crate::tags::TrackFile::open`] (no direct `std::fs` access).

use std::collections::{BTreeSet, HashMap};
use std::io::Read as _;

use droppedneedle_kernel::db::CancelFlag;
use droppedneedle_kernel::page::{Page, PageRequest};
use droppedneedle_kernel::runtime_config::sections::GenreManagementSettings;
use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::enrich::{CachePeek, GenreAnswer};
use super::genre::{
    Candidate, CompiledGenreRules, GenrePreviewStatus, canonical_genre_suggestions,
    evaluate_single_with_rules, fold, project_list_with_rules, release_musicbrainz_candidates,
};
use super::models::{ManagementError, OverrideMode, PinnedProfile, TagEditMode};
use super::planner;
use super::profile;
use super::service::Management;
use super::sql::{
    self, AlbumOverrideBatchRow, AlbumTrackGenreRow, ArtistAlbumRow, GenreEditorAlbumRow,
    GenreQueueAlbumRow, TrackOverrideBatchRow,
};
use crate::jobs::OperationState;
use crate::scan::models::EffectivePolicy;

/// Bounded album chunk read per step while scanning the cleanup queue.
const QUEUE_CHUNK_SIZE: usize = 200;

/// Keyset cursor for the album genre cleanup queue: `(title_folded, id)`.
pub type GenreQueueCursor = (String, String);

/// Scope for applying an album genre edit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreEditScope {
    #[default]
    Album,
    Artist,
}

/// Filter buckets for the album genre cleanup queue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreAlbumQueueFilter {
    #[default]
    NeedsReview,
    All,
    Untagged,
    Unmapped,
    Mixed,
    Overridden,
}

/// Upstream source for one genre suggestion pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreSuggestionSource {
    Musicbrainz,
    Listenbrainz,
}

/// Cache availability for one suggestion source on the album editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreSuggestionState {
    Cached,
    Uncached,
    Unmatched,
    Off,
    Unavailable,
}

/// One clickable suggestion pill from MusicBrainz or ListenBrainz.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreSuggestionItem {
    pub raw_name: String,
    pub mapped_outputs: Vec<String>,
    pub status: GenrePreviewStatus,
    pub source: GenreSuggestionSource,
    pub count: Option<i64>,
    pub curated: bool,
}

/// Per-track current genre summary for an album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumTrackGenreSummary {
    pub local_track_id: String,
    pub disc_number: i64,
    pub track_number: i64,
    pub title: String,
    pub genres: Vec<String>,
    pub has_track_override: bool,
}

/// Read model for the assisted album genre editor modal (zero outbound HTTP).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AlbumGenreEditorResponse {
    pub local_album_id: String,
    pub title: String,
    pub album_artist_id: Option<String>,
    pub album_artist_name: Option<String>,
    pub year: Option<i64>,
    pub has_cover: bool,
    pub root_id: String,
    pub profile_id: String,
    pub profile_name: String,
    pub settings_revision: String,
    pub policy_revision: String,
    pub track_count: i64,
    pub formats: Vec<String>,
    pub has_id3v23_mp3: bool,
    pub matched: bool,
    pub release_mbid: Option<String>,
    pub release_group_mbid: Option<String>,
    pub can_reset_to_rules: bool,
    pub current_genres: Vec<String>,
    pub proposed_genres: Vec<String>,
    pub excluded_by_limit: Vec<String>,
    pub mixed_across_tracks: bool,
    pub track_genres: Vec<AlbumTrackGenreSummary>,
    pub album_override_id: Option<String>,
    pub album_override_mode: Option<OverrideMode>,
    pub album_override_values: Vec<String>,
    pub album_override_row_revision: Option<i64>,
    pub track_override_count: i64,
    pub musicbrainz_cache_state: GenreSuggestionState,
    pub listenbrainz_cache_state: GenreSuggestionState,
    pub musicbrainz_suggestions: Vec<GenreSuggestionItem>,
    pub listenbrainz_suggestions: Vec<GenreSuggestionItem>,
    pub canonical_genres: Vec<String>,
    pub artist_album_count: i64,
    pub artist_writable_album_count: i64,
    pub artist_skipped_album_count: i64,
    pub artist_writable_track_count: i64,
}

/// On-demand refreshed suggestions from MusicBrainz and ListenBrainz.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AlbumGenreSuggestionsResponse {
    pub musicbrainz_cache_state: GenreSuggestionState,
    pub listenbrainz_cache_state: GenreSuggestionState,
    pub musicbrainz_suggestions: Vec<GenreSuggestionItem>,
    pub listenbrainz_suggestions: Vec<GenreSuggestionItem>,
}

/// Request body to apply genres to one album or across an album artist.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ApplyAlbumGenresRequest {
    #[serde(default)]
    pub scope: GenreEditScope,
    pub mode: TagEditMode,
    #[serde(default)]
    pub genres: Vec<String>,
    pub expected_settings_revision: String,
    pub expected_policy_revision: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Why an album was skipped during an artist-wide genre apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkippedGenreAlbumReason {
    NoTracks,
    ExcludedPath,
    KeepsOwnTags,
}

/// An album skipped during an artist-wide genre apply because its folder or
/// path policy disallows management writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkippedGenreAlbum {
    pub local_album_id: String,
    pub reason_code: SkippedGenreAlbumReason,
    pub message: String,
}

/// Outcome of applying genres to an album or artist.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ApplyAlbumGenresResponse {
    pub job_id: String,
    pub operation_row_revision: i64,
    pub state: OperationState,
    pub scope: GenreEditScope,
    pub affected_album_count: i64,
    pub affected_track_count: i64,
    pub skipped_albums: Vec<SkippedGenreAlbum>,
    pub existing: bool,
}

/// One row in the Library Management -> Genres -> Album queue list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct GenreCleanupAlbumRow {
    pub local_album_id: String,
    pub title: String,
    pub album_artist_id: Option<String>,
    pub album_artist_name: Option<String>,
    pub year: Option<i64>,
    pub has_cover: bool,
    pub root_id: String,
    pub track_count: i64,
    pub current_genres: Vec<String>,
    pub proposed_genres: Vec<String>,
    pub excluded_by_limit: Vec<String>,
    pub unmapped_genres: Vec<String>,
    pub mixed_across_tracks: bool,
    pub untagged: bool,
    pub has_album_override: bool,
    pub track_override_count: i64,
}

/// Filter parameters for the album genre cleanup queue.
#[derive(Debug, Clone, Default)]
pub struct GenreCleanupQueueQuery {
    pub filter: GenreAlbumQueueFilter,
    pub search: Option<String>,
    pub root_id: Option<String>,
    pub profile_id: Option<String>,
}

pub(super) struct TrackInfo {
    pub(super) id: String,
    pub(super) disc_number: i64,
    pub(super) track_number: i64,
    pub(super) title: String,
    pub(super) root_id: String,
    pub(super) relative_path: String,
    pub(super) file_format: String,
    pub(super) genres: Vec<String>,
}

fn group_track_genres(rows: Vec<AlbumTrackGenreRow>) -> HashMap<String, Vec<TrackInfo>> {
    let mut by_album: HashMap<String, Vec<TrackInfo>> = HashMap::new();
    for row in rows {
        let tracks = by_album.entry(row.local_album_id).or_default();
        let genre = row.genre_name.filter(|name| !name.trim().is_empty());
        if let Some(existing) = tracks.last_mut().filter(|t| t.id == row.local_track_id) {
            if let Some(name) = genre {
                existing.genres.push(name);
            }
        } else {
            let mut genres = Vec::new();
            if let Some(name) = genre {
                genres.push(name);
            }
            tracks.push(TrackInfo {
                id: row.local_track_id,
                disc_number: row.disc_number,
                track_number: row.track_number,
                title: row.title,
                root_id: row.root_id,
                relative_path: row.relative_path,
                file_format: row.file_format,
                genres,
            });
        }
    }
    by_album
}

fn summarize_album_genres(tracks: &[TrackInfo]) -> (Vec<String>, bool) {
    if tracks.is_empty() {
        return (Vec::new(), false);
    }
    let first_folded: Vec<String> = tracks[0].genres.iter().map(|g| fold(g)).collect();
    let mixed = tracks.iter().skip(1).any(|track| {
        let folded: Vec<String> = track.genres.iter().map(|g| fold(g)).collect();
        folded != first_folded
    });
    let mut seen = BTreeSet::new();
    let mut genres = Vec::new();
    for track in tracks {
        for genre_name in &track.genres {
            let key = fold(genre_name);
            if !key.is_empty() && seen.insert(key) {
                genres.push(genre_name.clone());
            }
        }
    }
    (genres, mixed)
}

fn parse_override_values(mode: OverrideMode, value_json: &str) -> Vec<String> {
    if mode == OverrideMode::Clear {
        return Vec::new();
    }
    match serde_json::from_str::<serde_json::Value>(value_json) {
        Ok(serde_json::Value::String(one)) if !one.trim().is_empty() => vec![one],
        Ok(serde_json::Value::Array(items)) => items
            .into_iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .filter(|s| !s.trim().is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn build_suggestions(
    candidates: Vec<Candidate>,
    source: GenreSuggestionSource,
    rules: &CompiledGenreRules,
) -> Vec<GenreSuggestionItem> {
    let mut ranked: Vec<Candidate> = Vec::new();
    let mut index_by_fold: HashMap<String, usize> = HashMap::new();
    for candidate in candidates {
        let key = fold(&candidate.name);
        if key.is_empty() {
            continue;
        }
        if let Some(&idx) = index_by_fold.get(&key) {
            let existing = &mut ranked[idx];
            existing.curated |= candidate.curated;
            existing.count = match (existing.count, candidate.count) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
        } else {
            index_by_fold.insert(key, ranked.len());
            ranked.push(candidate);
        }
    }
    ranked.sort_by(|a, b| {
        b.curated
            .cmp(&a.curated)
            .then_with(|| b.count.unwrap_or(-1).cmp(&a.count.unwrap_or(-1)))
            .then_with(|| fold(&a.name).cmp(&fold(&b.name)))
    });
    ranked
        .into_iter()
        .map(|candidate| {
            let eval = evaluate_single_with_rules(rules, &candidate.name);
            GenreSuggestionItem {
                raw_name: candidate.name,
                mapped_outputs: eval.outputs,
                status: eval.status,
                source,
                count: candidate.count,
                curated: candidate.curated,
            }
        })
        .collect()
}

fn has_id3v23_mp3(sandbox: &crate::publish::Sandbox, tracks: &[TrackInfo]) -> bool {
    for track in tracks {
        if !track.file_format.eq_ignore_ascii_case("mp3") {
            continue;
        }
        let Ok(path) = sandbox.resolve_no_symlink(&track.root_id, &track.relative_path) else {
            continue;
        };
        let Ok(root) = sandbox.root_dir(&track.root_id) else {
            continue;
        };
        let Ok(mut file) = crate::tags::TrackFile::new(root, &path).open() else {
            continue;
        };
        let mut header = [0u8; 10];
        if file.read_exact(&mut header).is_ok() && &header[..3] == b"ID3" && header[3] == 3 {
            return true;
        }
    }
    false
}

pub(super) fn check_album_writable_for_artist(
    registry: &crate::scan::RootRegistry,
    tracks: &[TrackInfo],
) -> Result<(), (SkippedGenreAlbumReason, &'static str)> {
    if tracks.is_empty() {
        return Err((
            SkippedGenreAlbumReason::NoTracks,
            "This album has no indexed tracks.",
        ));
    }
    for track in tracks {
        let Some(root) = registry.resolve(&track.root_id) else {
            return Err((
                SkippedGenreAlbumReason::ExcludedPath,
                "This album's library folder is unavailable or excluded.",
            ));
        };
        let policy = root.policy_for(&root.path.join(&track.relative_path));
        match policy {
            EffectivePolicy::Excluded => {
                return Err((
                    SkippedGenreAlbumReason::ExcludedPath,
                    "This album sits in an excluded library folder or path.",
                ));
            }
            EffectivePolicy::LocalMetadata => {
                return Err((
                    SkippedGenreAlbumReason::KeepsOwnTags,
                    "This album's folder keeps its own tags, so artist-wide edits skip it.",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn load_tracks_for_albums_json(
    conn: &rusqlite::Connection,
    json_ids: &str,
) -> rusqlite::Result<HashMap<String, Vec<TrackInfo>>> {
    let mut stmt = conn.prepare_cached(sql::ALBUM_TRACK_GENRES_FOR_ALBUMS.text())?;
    let rows = stmt
        .query_map(params![json_ids], AlbumTrackGenreRow::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(group_track_genres(rows))
}

pub(super) fn load_tracks_for_albums(
    conn: &rusqlite::Connection,
    album_ids: &[String],
) -> rusqlite::Result<HashMap<String, Vec<TrackInfo>>> {
    if album_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let json_ids = serde_json::to_string(album_ids).unwrap_or_else(|_| "[]".to_owned());
    load_tracks_for_albums_json(conn, &json_ids)
}

pub(crate) struct EditorLocalSnapshot {
    album: GenreEditorAlbumRow,
    tracks: Vec<TrackInfo>,
    album_override: Option<AlbumOverrideBatchRow>,
    track_override_ids: BTreeSet<String>,
    track_override_count: i64,
    pinned: PinnedProfile,
    settings_revision: String,
    policy_revision: String,
    matched: bool,
    release_mbid: Option<String>,
    release_group_mbid: Option<String>,
    release_mb_candidates: Vec<Candidate>,
    can_reset_to_rules: bool,
    has_id3v23_mp3: bool,
    artist_album_count: i64,
    artist_writable_album_count: i64,
    artist_skipped_album_count: i64,
    artist_writable_track_count: i64,
}

pub(crate) struct FetchSuggestionsContext {
    release_group_mbid: Option<String>,
    release_candidates: Vec<Candidate>,
    genre_settings: GenreManagementSettings,
}

impl Management {
    /// Load local DB state, stored release genres, and ID3v2.3 header check
    /// for the assisted album genre editor (blocking; zero outbound HTTP).
    pub(crate) fn load_album_genre_editor_local(
        &self,
        local_album_id: &str,
    ) -> Result<EditorLocalSnapshot, ManagementError> {
        self.load_editor_local_snapshot(local_album_id)
    }

    /// Complete the assisted album genre editor read model by peeking cached
    /// MB and LB suggestions (zero outbound HTTP).
    pub(crate) async fn finish_album_genre_editor(
        &self,
        local: EditorLocalSnapshot,
    ) -> AlbumGenreEditorResponse {
        let rules = CompiledGenreRules::compile(&local.pinned.profile.genres);
        let (
            musicbrainz_cache_state,
            musicbrainz_suggestions,
            listenbrainz_cache_state,
            listenbrainz_suggestions,
        ) = if let Some(rg_mbid) = local.release_group_mbid.as_deref() {
            let mb_peek = self
                .parts
                .enrichment
                .peek_musicbrainz_release_group_tags(rg_mbid)
                .await;
            let (mut mb_state, mut mb_candidates) = match mb_peek {
                CachePeek::Hit(tags) => (GenreSuggestionState::Cached, tags),
                CachePeek::Off => (GenreSuggestionState::Off, Vec::new()),
                CachePeek::Uncached => (GenreSuggestionState::Uncached, Vec::new()),
            };
            mb_candidates.extend(local.release_mb_candidates.clone());
            let mb_items =
                build_suggestions(mb_candidates, GenreSuggestionSource::Musicbrainz, &rules);
            if mb_state == GenreSuggestionState::Uncached && !mb_items.is_empty() {
                // Stored release genres already answered locally; report Cached
                // rather than showing "Not fetched yet" above populated pills.
                mb_state = GenreSuggestionState::Cached;
            }

            let lb_peek = self
                .parts
                .enrichment
                .peek_listenbrainz_genres(rg_mbid)
                .await;
            let (lb_state, lb_candidates) = match lb_peek {
                CachePeek::Hit(tags) => (GenreSuggestionState::Cached, tags),
                CachePeek::Off => (GenreSuggestionState::Off, Vec::new()),
                CachePeek::Uncached => (GenreSuggestionState::Uncached, Vec::new()),
            };
            let lb_items =
                build_suggestions(lb_candidates, GenreSuggestionSource::Listenbrainz, &rules);
            (mb_state, mb_items, lb_state, lb_items)
        } else {
            (
                GenreSuggestionState::Unmatched,
                Vec::new(),
                GenreSuggestionState::Unmatched,
                Vec::new(),
            )
        };

        let (current_genres, mixed_across_tracks) = summarize_album_genres(&local.tracks);
        let projection = project_list_with_rules(&rules, &current_genres);
        let mut formats: Vec<String> = local
            .tracks
            .iter()
            .map(|t| t.file_format.to_ascii_uppercase())
            .filter(|f| !f.is_empty())
            .collect();
        formats.sort();
        formats.dedup();
        let track_genres = local
            .tracks
            .iter()
            .map(|t| AlbumTrackGenreSummary {
                local_track_id: t.id.clone(),
                disc_number: t.disc_number,
                track_number: t.track_number,
                title: t.title.clone(),
                genres: t.genres.clone(),
                has_track_override: local.track_override_ids.contains(&t.id),
            })
            .collect();
        let (album_override_id, album_override_mode, album_override_values, album_override_rev) =
            match local.album_override {
                Some(ov) => (
                    Some(ov.id),
                    Some(ov.mode),
                    parse_override_values(ov.mode, &ov.value_json),
                    Some(ov.row_revision),
                ),
                None => (None, None, Vec::new(), None),
            };
        let canonical_genres = canonical_genre_suggestions(&local.pinned.profile.genres, &rules);

        AlbumGenreEditorResponse {
            local_album_id: local.album.id,
            title: local.album.title,
            album_artist_id: local.album.album_artist_id,
            album_artist_name: local.album.album_artist_name,
            year: local.album.year,
            has_cover: local.album.has_cover,
            root_id: local.album.root_id,
            profile_id: local.pinned.profile.id,
            profile_name: local.pinned.profile.name,
            settings_revision: local.settings_revision,
            policy_revision: local.policy_revision,
            track_count: local.tracks.len() as i64,
            formats,
            has_id3v23_mp3: local.has_id3v23_mp3,
            matched: local.matched,
            release_mbid: local.release_mbid,
            release_group_mbid: local.release_group_mbid,
            can_reset_to_rules: local.can_reset_to_rules,
            current_genres,
            proposed_genres: projection.proposed_genres,
            excluded_by_limit: projection.excluded_by_limit,
            mixed_across_tracks,
            track_genres,
            album_override_id,
            album_override_mode,
            album_override_values,
            album_override_row_revision: album_override_rev,
            track_override_count: local.track_override_count,
            musicbrainz_cache_state,
            listenbrainz_cache_state,
            musicbrainz_suggestions,
            listenbrainz_suggestions,
            canonical_genres,
            artist_album_count: local.artist_album_count,
            artist_writable_album_count: local.artist_writable_album_count,
            artist_skipped_album_count: local.artist_skipped_album_count,
            artist_writable_track_count: local.artist_writable_track_count,
        }
    }

    fn load_editor_local_snapshot(
        &self,
        local_album_id: &str,
    ) -> Result<EditorLocalSnapshot, ManagementError> {
        let album = self
            .parts
            .db
            .read_blocking("management.genre_editor_album", |conn| {
                conn.prepare_cached(sql::GENRE_EDITOR_ALBUM.text())?
                    .query_row(params![local_album_id], GenreEditorAlbumRow::read)
                    .optional()?
                    .ok_or(ManagementError::NotFound(
                        "This album is not in the library.",
                    ))
            })?;
        let stored = self.settings()?;
        let effective = profile::effective_settings(&stored);
        let pinned = profile::pin_assignment(
            &effective,
            &profile::root_assignment(&effective, &album.root_id),
        )?;
        let policy_revision = self
            .parts
            .core
            .policy_revision()
            .map_err(|error| ManagementError::Store(error.to_string()))?;
        let settings_revision = crate::management::settings::settings_revision(&stored);
        let manage_unconfirmed = planner::manage_unconfirmed(&self.parts);

        // Read the album's tracks, overrides, artist siblings, and match gate
        // under one WAL snapshot so counts and override state agree.
        let (
            tracks,
            album_override,
            track_override_ids,
            track_override_count,
            artist_albums,
            artist_tracks,
            match_gate_blocked,
        ) = self
            .parts
            .db
            .read_blocking("management.genre_editor_data", |conn| {
                let mut by_album = load_tracks_for_albums(conn, std::slice::from_ref(&album.id))?;
                let tracks = by_album.remove(&album.id).unwrap_or_default();
                let json_self =
                    serde_json::to_string(&[&album.id]).unwrap_or_else(|_| "[]".to_owned());
                let mut album_ov_stmt =
                    conn.prepare_cached(sql::ALBUM_OVERRIDES_FOR_ALBUMS.text())?;
                let album_override = album_ov_stmt
                    .query_map(params![&json_self, "genre"], AlbumOverrideBatchRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .next();
                let mut track_ov_stmt =
                    conn.prepare_cached(sql::ALBUM_TRACK_OVERRIDES_FOR_ALBUMS.text())?;
                let track_overrides = track_ov_stmt
                    .query_map(params![&json_self, "genre"], TrackOverrideBatchRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let track_override_count = track_overrides.len() as i64;
                let track_override_ids: BTreeSet<String> = track_overrides
                    .into_iter()
                    .map(|row| row.local_track_id)
                    .collect();

                let (artist_albums, artist_tracks) = if let Some(artist_id) =
                    album.album_artist_id.as_deref()
                {
                    let mut stmt = conn.prepare_cached(sql::GENRE_EDITOR_ARTIST_ALBUMS.text())?;
                    let albums = stmt
                        .query_map(params![artist_id], ArtistAlbumRow::read)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let ids: Vec<String> = albums.iter().map(|a| a.id.clone()).collect();
                    let tracks_map = load_tracks_for_albums(conn, &ids)?;
                    (albums, tracks_map)
                } else {
                    (Vec::new(), HashMap::new())
                };
                let gate = planner::match_gate(conn, &album.id, manage_unconfirmed)?;
                Ok::<_, ManagementError>((
                    tracks,
                    album_override,
                    track_override_ids,
                    track_override_count,
                    artist_albums,
                    artist_tracks,
                    gate.is_some(),
                ))
            })?;

        let identity = self.parts.identify_store.album_identity(&album.id)?;
        let (matched, release_mbid, release_group_mbid, release_mb_candidates) = match identity {
            Some(id)
                if !match_gate_blocked
                    && id.release_mbid.is_some()
                    && id.release_group_mbid.is_some() =>
            {
                let r_mbid = id.release_mbid.clone();
                let rg_mbid = id.release_group_mbid.clone();
                let release_candidates = match r_mbid.as_deref() {
                    Some(mbid) => self
                        .parts
                        .identify_store
                        .release(mbid, None)?
                        .map(|rel| release_musicbrainz_candidates(&rel, &pinned.profile.genres))
                        .unwrap_or_default(),
                    None => Vec::new(),
                };
                (true, r_mbid, rg_mbid, release_candidates)
            }
            Some(id) => (false, id.release_mbid, id.release_group_mbid, Vec::new()),
            None => (false, None, None, Vec::new()),
        };

        let can_reset_to_rules =
            matched && pinned.profile.genres.enabled && !profile::genre_kept(&pinned.profile);
        let has_v23 = self
            .parts
            .publishing
            .publish_sandbox()
            .map(|sandbox| has_id3v23_mp3(&sandbox, &tracks))
            .unwrap_or(false);

        let registry = self.parts.core.live_registry();
        let artist_album_count = artist_albums.len() as i64;
        let mut artist_writable_album_count = 0_i64;
        let mut artist_skipped_album_count = 0_i64;
        let mut artist_writable_track_count = 0_i64;
        for artist_album in &artist_albums {
            let album_tracks = artist_tracks
                .get(&artist_album.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if check_album_writable_for_artist(&registry, album_tracks).is_ok() {
                artist_writable_album_count += 1;
                artist_writable_track_count += album_tracks.len() as i64;
            } else {
                artist_skipped_album_count += 1;
            }
        }

        Ok(EditorLocalSnapshot {
            album,
            tracks,
            album_override,
            track_override_ids,
            track_override_count,
            pinned,
            settings_revision,
            policy_revision,
            matched,
            release_mbid,
            release_group_mbid,
            release_mb_candidates,
            can_reset_to_rules,
            has_id3v23_mp3: has_v23,
            artist_album_count,
            artist_writable_album_count,
            artist_skipped_album_count,
            artist_writable_track_count,
        })
    }

    /// Load album identity and genre settings before fetching uncached
    /// upstream genre suggestions (blocking).
    pub(crate) fn load_album_genre_suggestions_context(
        &self,
        local_album_id: &str,
    ) -> Result<FetchSuggestionsContext, ManagementError> {
        let album = self
            .parts
            .db
            .read_blocking("management.genre_fetch_album", |conn| {
                conn.prepare_cached(sql::GENRE_EDITOR_ALBUM.text())?
                    .query_row(params![local_album_id], GenreEditorAlbumRow::read)
                    .optional()?
                    .ok_or(ManagementError::NotFound(
                        "This album is not in the library.",
                    ))
            })?;
        let stored = self.settings()?;
        let effective = profile::effective_settings(&stored);
        let pinned = profile::pin_assignment(
            &effective,
            &profile::root_assignment(&effective, &album.root_id),
        )?;
        let identity = self.parts.identify_store.album_identity(&album.id)?;
        let (release_group_mbid, release_candidates) = match identity {
            Some(id) if id.release_group_mbid.is_some() => {
                let release_candidates = match id.release_mbid.as_deref() {
                    Some(r_mbid) => self
                        .parts
                        .identify_store
                        .release(r_mbid, None)?
                        .map(|rel| release_musicbrainz_candidates(&rel, &pinned.profile.genres))
                        .unwrap_or_default(),
                    None => Vec::new(),
                };
                (id.release_group_mbid, release_candidates)
            }
            _ => (None, Vec::new()),
        };
        Ok(FetchSuggestionsContext {
            release_group_mbid,
            release_candidates,
            genre_settings: pinned.profile.genres,
        })
    }

    /// Explicitly fetch uncached MusicBrainz and ListenBrainz genre suggestions
    /// for one album at `UserInitiated` priority (singleflight-coalesced in the
    /// provider cache). Cached sources return immediately with 0 outbound calls.
    pub(crate) async fn finish_fetch_album_genre_suggestions(
        &self,
        ctx: FetchSuggestionsContext,
    ) -> AlbumGenreSuggestionsResponse {
        let FetchSuggestionsContext {
            release_group_mbid,
            release_candidates,
            genre_settings,
        } = ctx;

        let Some(rg_mbid) = release_group_mbid else {
            return AlbumGenreSuggestionsResponse {
                musicbrainz_cache_state: GenreSuggestionState::Unmatched,
                listenbrainz_cache_state: GenreSuggestionState::Unmatched,
                musicbrainz_suggestions: Vec::new(),
                listenbrainz_suggestions: Vec::new(),
            };
        };

        let rules = CompiledGenreRules::compile(&genre_settings);

        let (mb_state, mut mb_candidates) = match self
            .parts
            .enrichment
            .peek_musicbrainz_release_group_tags(&rg_mbid)
            .await
        {
            CachePeek::Hit(tags) => (GenreSuggestionState::Cached, tags),
            CachePeek::Off => (GenreSuggestionState::Off, Vec::new()),
            CachePeek::Uncached => {
                match self
                    .parts
                    .enrichment
                    .fetch_musicbrainz_release_group_genres(&rg_mbid)
                    .await
                {
                    Ok(tags) => (GenreSuggestionState::Cached, tags),
                    Err(error) => {
                        tracing::warn!(%error, rg_mbid, "musicbrainz release-group genre fetch failed");
                        (GenreSuggestionState::Unavailable, Vec::new())
                    }
                }
            }
        };
        mb_candidates.extend(release_candidates);
        let musicbrainz_suggestions =
            build_suggestions(mb_candidates, GenreSuggestionSource::Musicbrainz, &rules);

        let (lb_state, lb_candidates) = match self
            .parts
            .enrichment
            .peek_listenbrainz_genres(&rg_mbid)
            .await
        {
            CachePeek::Hit(tags) => (GenreSuggestionState::Cached, tags),
            CachePeek::Off => (GenreSuggestionState::Off, Vec::new()),
            CachePeek::Uncached => {
                match self
                    .parts
                    .enrichment
                    .listenbrainz_genres(&rg_mbid, false)
                    .await
                {
                    Ok(GenreAnswer::Genres(tags)) => (GenreSuggestionState::Cached, tags),
                    Ok(GenreAnswer::Off) => (GenreSuggestionState::Off, Vec::new()),
                    Err(error) => {
                        tracing::warn!(%error, rg_mbid, "listenbrainz release-group genre fetch failed");
                        (GenreSuggestionState::Unavailable, Vec::new())
                    }
                }
            }
        };
        let listenbrainz_suggestions =
            build_suggestions(lb_candidates, GenreSuggestionSource::Listenbrainz, &rules);

        AlbumGenreSuggestionsResponse {
            musicbrainz_cache_state: mb_state,
            listenbrainz_cache_state: lb_state,
            musicbrainz_suggestions,
            listenbrainz_suggestions,
        }
    }

    /// Keyset-paged album genre cleanup queue (`Library Management -> Genres ->
    /// Album queue`). Scans bounded indexed album chunks (`<= 200` albums per
    /// step) with single batched `json_each` queries for track genres and
    /// overrides (zero N+1 queries, zero full table scans). Blocking.
    pub fn genre_cleanup_albums(
        &self,
        query: &GenreCleanupQueueQuery,
        page_req: &PageRequest<GenreQueueCursor>,
    ) -> Result<Page<GenreCleanupAlbumRow>, ManagementError> {
        let profile =
            self.resolve_genre_profile(query.profile_id.as_deref(), query.root_id.as_deref())?;
        let rules = CompiledGenreRules::compile(&profile.genres);
        let search_like = query
            .search
            .as_deref()
            .map(droppedneedle_kernel::db::fold_text)
            .filter(|text| !text.is_empty())
            .map(|folded| {
                let escaped = folded
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                format!("%{escaped}%")
            });
        let (mut cursor_title, mut cursor_id) = page_req
            .after
            .clone()
            .unwrap_or_else(|| (String::new(), String::new()));

        let target = page_req.limit + 1;
        let mut collected: Vec<(GenreCleanupAlbumRow, GenreQueueCursor)> =
            Vec::with_capacity(target);

        // Use the long-read lane so all bounded chunks share one WAL snapshot
        // for consistent keyset paging without tying up foreground reads.
        self.parts.db.read_long(
            "management.genre_cleanup_albums",
            &CancelFlag::never(),
            |conn| {
                loop {
                    let mut chunk_stmt =
                        conn.prepare_cached(sql::GENRE_QUEUE_ALBUM_CHUNK.text())?;
                    let chunk: Vec<GenreQueueAlbumRow> = chunk_stmt
                        .query_map(
                            params![
                                &cursor_title,
                                &cursor_id,
                                query.root_id.as_deref(),
                                search_like.as_deref(),
                                QUEUE_CHUNK_SIZE as i64,
                            ],
                            GenreQueueAlbumRow::read,
                        )?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    if chunk.is_empty() {
                        break;
                    }
                    let chunk_len = chunk.len();
                    if let Some(last) = chunk.last() {
                        cursor_title = last.title_folded.clone();
                        cursor_id = last.id.clone();
                    }

                    let album_ids: Vec<&str> = chunk.iter().map(|a| a.id.as_str()).collect();
                    let json_ids =
                        serde_json::to_string(&album_ids).unwrap_or_else(|_| "[]".to_owned());
                    let mut tracks_by_album = load_tracks_for_albums_json(conn, &json_ids)?;

                    let mut album_ov_stmt =
                        conn.prepare_cached(sql::ALBUM_OVERRIDES_FOR_ALBUMS.text())?;
                    let album_override_set: BTreeSet<String> = album_ov_stmt
                        .query_map(params![&json_ids, "genre"], AlbumOverrideBatchRow::read)?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                        .into_iter()
                        .map(|row| row.local_album_id)
                        .collect();

                    let mut track_ov_stmt =
                        conn.prepare_cached(sql::ALBUM_TRACK_OVERRIDES_FOR_ALBUMS.text())?;
                    let mut track_override_counts: HashMap<String, i64> = HashMap::new();
                    for row in track_ov_stmt
                        .query_map(params![&json_ids, "genre"], TrackOverrideBatchRow::read)?
                    {
                        let row = row?;
                        *track_override_counts.entry(row.local_album_id).or_insert(0) += 1;
                    }

                    for album in chunk {
                        let tracks = tracks_by_album.remove(&album.id).unwrap_or_default();
                        let track_count = tracks.len() as i64;
                        let (current_genres, mixed_across_tracks) = summarize_album_genres(&tracks);
                        let untagged = current_genres.is_empty();
                        let projection = project_list_with_rules(&rules, &current_genres);
                        let has_album_override = album_override_set.contains(&album.id);
                        let track_override_count =
                            track_override_counts.get(&album.id).copied().unwrap_or(0);
                        let overridden = has_album_override || track_override_count > 0;
                        let needs_review = untagged
                            || mixed_across_tracks
                            || !projection.unmapped_genres.is_empty();

                        let matches_filter = match query.filter {
                            GenreAlbumQueueFilter::All => true,
                            GenreAlbumQueueFilter::NeedsReview => needs_review,
                            GenreAlbumQueueFilter::Untagged => untagged,
                            GenreAlbumQueueFilter::Unmapped => {
                                !projection.unmapped_genres.is_empty()
                            }
                            GenreAlbumQueueFilter::Mixed => mixed_across_tracks,
                            GenreAlbumQueueFilter::Overridden => overridden,
                        };
                        if !matches_filter {
                            continue;
                        }
                        let key = (album.title_folded, album.id.clone());
                        collected.push((
                            GenreCleanupAlbumRow {
                                local_album_id: album.id,
                                title: album.title,
                                album_artist_id: album.album_artist_id,
                                album_artist_name: album.album_artist_name,
                                year: album.year,
                                has_cover: album.has_cover,
                                root_id: album.root_id,
                                track_count,
                                current_genres,
                                proposed_genres: projection.proposed_genres,
                                excluded_by_limit: projection.excluded_by_limit,
                                unmapped_genres: projection.unmapped_genres,
                                mixed_across_tracks,
                                untagged,
                                has_album_override,
                                track_override_count,
                            },
                            key,
                        ));
                        if collected.len() >= target {
                            break;
                        }
                    }

                    if collected.len() >= target || chunk_len < QUEUE_CHUNK_SIZE {
                        break;
                    }
                }
                Ok::<_, ManagementError>(())
            },
        )?;

        let has_more = collected.len() > page_req.limit;
        collected.truncate(page_req.limit);
        let next = if has_more {
            collected.last().map(|(_, key)| key.clone())
        } else {
            None
        };
        let items = collected.into_iter().map(|(row, _)| row).collect();
        Ok(Page::new(items, next))
    }
}

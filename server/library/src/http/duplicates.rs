//! The duplicates page's route: albums the library holds more than once, and
//! verified recordings held on two or more distinct release groups. Read-only.

use axum::{Json, extract::State};
use droppedneedle_auth::Curator;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidQuery;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::blocking;
use crate::duplicates::{
    DuplicateClass, DuplicateCopy, DuplicateEvidence, DuplicateGroup, DuplicateKind, Duplicates,
};
use crate::identity::DecisionSource;
use crate::tags::forensics::AlbumIntegrityStatus;

/// Largest page of groups.
const PAGE_MAX: usize = 100;
const PAGE_DEFAULT: usize = 50;

pub fn routes() -> Routes<crate::wiring::LibraryServices> {
    Routes::new().curator(routes!(list_duplicate_albums))
}

/// Paging and kind filter for the duplicates list.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DuplicatesQuery {
    /// Whether to list duplicate albums or repeated recordings (`albums` by
    /// default).
    #[serde(default)]
    pub kind: DuplicateKind,
    /// The previous page's `next_cursor`.
    pub cursor: Option<String>,
    /// Groups per page, 1 to 100 (50 by default); more is read as 100.
    pub limit: Option<u32>,
}

/// One album in a duplicate group.
#[derive(Debug, Serialize, ToSchema)]
pub struct DuplicateCopyView {
    /// The local album id; its page opens on it.
    pub album_id: String,
    pub title: String,
    pub artist: String,
    /// Indexed tracks the album holds.
    pub track_count: u64,
    /// Their bytes.
    pub total_size_bytes: u64,
    /// The distinct file formats of its indexed tracks, sorted.
    pub formats: Vec<String>,
    /// Mean DR14 dynamic range score across v3-measured tracks (or the recording's own DR on `recordings`).
    pub dr_score: Option<f64>,
    /// Minimum track DR14 score across v3-measured tracks (`null` on `recordings`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dr_min: Option<f64>,
    /// Maximum track DR14 score across v3-measured tracks (`null` on `recordings`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dr_max: Option<f64>,
    /// Compact album mastering integrity status (`corrupt | suspect | padded | verified`).
    pub integrity_status: Option<AlbumIntegrityStatus>,
    /// It has cover art of its own; otherwise a release group's cover
    /// stands in, and a `local:` group has none.
    pub cover_available: bool,
    /// The release group its match row names, when it matches this group.
    pub release_group_mbid: Option<String>,
    /// The release its match row names, when the row names this group.
    pub release_mbid: Option<String>,
    /// Who set that match.
    pub decision_source: Option<DecisionSource>,
    /// How the copy names its group: its match row, its files' tags, its
    /// title and album artist, or a verified recording.
    pub evidence: DuplicateEvidence,
    /// Its match is a guess its files contradict.
    pub doubted: bool,
}

impl From<&DuplicateCopy> for DuplicateCopyView {
    fn from(copy: &DuplicateCopy) -> Self {
        Self {
            album_id: copy.album_id.clone(),
            title: copy.title.clone(),
            artist: copy.artist.clone(),
            track_count: copy.track_count,
            total_size_bytes: copy.total_size_bytes,
            formats: copy.formats.clone(),
            dr_score: copy.dr_score,
            dr_min: copy.dr_min,
            dr_max: copy.dr_max,
            integrity_status: copy.integrity_status,
            cover_available: copy.cover_available,
            release_group_mbid: copy.release_group_mbid.clone(),
            release_mbid: copy.release_mbid.clone(),
            decision_source: copy.decision_source,
            evidence: copy.evidence,
            doubted: copy.doubted,
        }
    }
}

/// Albums or verified recordings the library lists more than once.
#[derive(Debug, Serialize, ToSchema)]
pub struct DuplicateGroupView {
    /// The release group the copies share, `local:<album id>` for same-named
    /// albums that own none, or `recording:<recording mbid>` for a repeated
    /// recording.
    pub id: String,
    /// Whether this group lists duplicate albums or a repeated recording.
    pub kind: DuplicateKind,
    /// The first copy's title (or the recording's title from the earliest
    /// holding album), to name the group by.
    pub title: String,
    /// The first copy's artist (or the recording's artist from the earliest
    /// holding album, falling back to the album artist).
    pub artist: String,
    /// What the copies show: a shared release, different releases, a copy
    /// with fewer tracks. Empty for recordings or when none applies.
    pub classes: Vec<DuplicateClass>,
    pub copies: Vec<DuplicateCopyView>,
}

impl From<&DuplicateGroup> for DuplicateGroupView {
    fn from(group: &DuplicateGroup) -> Self {
        Self {
            id: group.id.clone(),
            kind: group.kind,
            title: group.title.clone(),
            artist: group.artist.clone(),
            classes: group.classes.clone(),
            copies: group.copies.iter().map(Into::into).collect(),
        }
    }
}

/// Albums or repeated recordings the library holds more than once, a page of
/// groups at a time.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/duplicates",
    params(DuplicatesQuery),
    responses(
        (status = 200, description = "One page of duplicate groups", body = Page<DuplicateGroupView>),
        (status = 400, description = "Bad cursor"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
    )
)]
pub async fn list_duplicate_albums(
    State(duplicates): State<Duplicates>,
    _caller: Curator,
    ValidQuery(query): ValidQuery<DuplicatesQuery>,
) -> Result<Json<Page<DuplicateGroupView>>, ApiError> {
    let paging =
        PageRequest::<String>::read(query.limit, query.cursor.as_deref(), PAGE_DEFAULT, PAGE_MAX)?;
    let kind = query.kind;
    let page = blocking(move || duplicates.page(kind, paging.limit, paging.after)).await?;
    Ok(Json(Page::new(
        page.groups.iter().map(Into::into).collect(),
        page.next,
    )))
}

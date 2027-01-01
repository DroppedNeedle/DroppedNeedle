//! Label search and exact-edition catalogues. Provider pages are cached per
//! source, label, offset and size (7d catalogue, 1h search; 1h misses), with
//! singleflight. One cold search costs one MB read; browsing N editions costs
//! ceil(N/100) reads plus one label lookup, only on user action. No background
//! reads. Local holdings are batch-read afresh and never enter provider cache.

use std::collections::HashSet;
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_auth::User;
use droppedneedle_kernel::{
    error::ApiError,
    extract::ValidQuery,
    page::{Page, PageRequest},
};
use droppedneedle_providers::musicbrainz::{LabelBrowsePage, MbLabel, MbRelease};
use droppedneedle_providers::{CacheKey, Fetched, Policy, RequestPriority, Source};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::{Catalog, CatalogDeps, artist::checked_mbid, error::CatalogError, mapping};
use crate::local::{models::LibraryPlace, view::LibraryView};

/// One record label; its MBID, rather than its name, owns the route.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RecordLabel {
    pub id: String,
    pub name: String,
    pub country: Option<String>,
    pub disambiguation: Option<String>,
}

impl From<MbLabel> for RecordLabel {
    fn from(label: MbLabel) -> Self {
        Self {
            id: label.id,
            name: label.name,
            country: label.country,
            disambiguation: label.disambiguation,
        }
    }
}

/// A label credited on an exact release; co-labels remain separate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ReleaseLabel {
    pub id: String,
    pub name: String,
    pub catalog_number: Option<String>,
}

pub(super) fn release_labels(release: &MbRelease) -> Vec<ReleaseLabel> {
    let mut seen = HashSet::new();
    release
        .label_info
        .iter()
        .filter_map(|info| {
            let label = info.label.as_ref()?;
            let name = label.name.as_deref()?.trim();
            let id = droppedneedle_kernel::text::normalize_mbid(&label.id)?;
            if name.is_empty() || !seen.insert((id.clone(), info.catalog_number.clone())) {
                return None;
            }
            Some(ReleaseLabel {
                id,
                name: name.to_owned(),
                catalog_number: info.catalog_number.clone(),
            })
        })
        .collect()
}

/// One edition in the label's catalogue. Library matches use its release ID,
/// never another edition of the same group issued by a different label.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LabelRelease {
    pub release_mbid: String,
    pub release_group_mbid: Option<String>,
    pub title: String,
    pub artist_name: String,
    pub date: Option<String>,
    pub country: Option<String>,
    pub release_type: Option<String>,
    pub labels: Vec<ReleaseLabel>,
    pub local_album_id: Option<String>,
    pub place: LibraryPlace,
}

/// Label search and catalogue pagination.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LabelQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

/// Label search text and pagination.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LabelSearchQuery {
    pub q: String,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

const CATALOGUE: Policy = Policy {
    fresh: Duration::from_secs(7 * 86400),
    miss: Duration::from_secs(3600),
};
const SEARCH: Policy = Policy {
    fresh: Duration::from_secs(3600),
    miss: Duration::from_secs(3600),
};

impl Catalog {
    /// A bounded page of label names, on the selected metadata source.
    pub async fn search_labels(
        &self,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Page<RecordLabel>, CatalogError> {
        let query = query.trim();
        if query.chars().count() < 2 || query.len() > 512 {
            return Err(CatalogError::Invalid(
                "Enter a label name between 2 and 512 bytes.".to_owned(),
            ));
        }
        let (mb, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        let key = CacheKey::hashed(
            Source::MusicBrainz,
            "label_search_v1",
            &[
                &namespace,
                &query.to_lowercase(),
                &offset.to_string(),
                &limit.to_string(),
            ],
        );
        let query = query.to_owned();
        let page = self
            .cached(
                &key,
                SEARCH,
                RequestPriority::UserInitiated,
                move |_| async move {
                    let page = mb
                        .search_labels_text(&query, limit, offset)
                        .await
                        .map_err(super::mb_error)?;
                    Ok(Fetched::Found(LabelSearchPage {
                        total: page.count,
                        items: page.items.into_iter().map(RecordLabel::from).collect(),
                    }))
                },
            )
            .await?
            .ok_or(CatalogError::NotFound)?;
        Ok(Page::at_offset(
            page.items,
            u64::from(offset),
            u64::from(limit),
            page.total,
        ))
    }

    /// Label identity, shared by every catalogue visit.
    pub async fn label(&self, mbid: &str) -> Result<RecordLabel, CatalogError> {
        let id = checked_mbid(mbid, "label")?;
        let (mb, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        let key = CacheKey::hashed(Source::MusicBrainz, "label_v1", &[&namespace, &id]);
        self.cached(
            &key,
            CATALOGUE,
            RequestPriority::UserInitiated,
            move |_| async move {
                Ok(match mb.lookup_label(&id).await.map_err(super::mb_error)? {
                    Some(found) => Fetched::Found(RecordLabel::from(found.entity)),
                    None => Fetched::Missing,
                })
            },
        )
        .await?
        .ok_or(CatalogError::NotFound)
    }

    /// Exact release editions, batch-marked against the caller's current library.
    pub async fn label_releases(
        &self,
        view: &LibraryView,
        mbid: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Page<LabelRelease>, CatalogError> {
        let id = self.label(mbid).await?.id;
        let (mb, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        let key = CacheKey::hashed(
            Source::MusicBrainz,
            "label_releases_v1",
            &[&namespace, &id, &offset.to_string(), &limit.to_string()],
        );
        let page: LabelBrowsePage = self
            .cached(
                &key,
                CATALOGUE,
                RequestPriority::UserInitiated,
                move |_| async move {
                    Ok(Fetched::Found(
                        mb.browse_label_releases(&id, limit, offset)
                            .await
                            .map_err(super::mb_error)?,
                    ))
                },
            )
            .await?
            .ok_or(CatalogError::NotFound)?;
        if page.releases.is_empty() && u64::from(offset) < page.count {
            return Err(CatalogError::Internal(
                "Label catalogue ended before its reported count.".to_owned(),
            ));
        }
        let returned = page.releases.len() as u64;
        let ids: Vec<String> = page
            .releases
            .iter()
            .map(|r| r.id.to_ascii_lowercase())
            .collect();
        let marks = self
            .local()
            .album_places_by_mbid(view, &ids)
            .await
            .map_err(CatalogError::database)?;
        let items = page
            .releases
            .into_iter()
            .map(|release| {
                let held = marks.get(&release.id.to_ascii_lowercase());
                LabelRelease {
                    labels: release_labels(&release),
                    artist_name: mapping::first_credit(&release.artist_credit).0,
                    release_type: release
                        .release_group
                        .as_ref()
                        .and_then(|g| g.primary_type.clone()),
                    release_group_mbid: release.release_group.map(|g| g.id),
                    release_mbid: release.id,
                    title: release.title.unwrap_or_default(),
                    date: release.date,
                    country: release.country,
                    local_album_id: held.map(|h| h.local_id.clone()),
                    place: held.map_or(LibraryPlace::NotHeld, |h| h.place),
                }
            })
            .collect();
        Ok(Page::at_offset(
            items,
            u64::from(offset),
            returned,
            page.count,
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LabelSearchPage {
    total: u64,
    items: Vec<RecordLabel>,
}

fn paging(limit: Option<u32>, cursor: Option<&str>) -> Result<(u32, u32), ApiError> {
    let page = PageRequest::<u32>::read(limit, cursor, 100, 100)?;
    Ok((page.after.unwrap_or(0), page.limit as u32))
}

/// Search record label names and aliases.
#[utoipa::path(get, tag = "catalog", path = "/api/v3/labels", params(LabelSearchQuery),
    responses((status = 200, body = Page<RecordLabel>), (status = 400, description = "Invalid search or cursor"), (status = 401, description = "Not authenticated")))]
pub async fn search_labels(
    State(deps): State<CatalogDeps>,
    _user: User,
    ValidQuery(query): ValidQuery<LabelSearchQuery>,
) -> Result<Json<Page<RecordLabel>>, ApiError> {
    let (offset, limit) = paging(query.limit, query.cursor.as_deref())?;
    deps.catalog
        .search_labels(&query.q, offset, limit)
        .await
        .map(Json)
        .map_err(Into::into)
}

/// Read one label's identity.
#[utoipa::path(get, tag = "catalog", path = "/api/v3/labels/{label_mbid}", params(("label_mbid" = String, Path)),
    responses((status = 200, body = RecordLabel), (status = 401, description = "Not authenticated"), (status = 404, description = "Unknown label")))]
pub async fn label(
    State(deps): State<CatalogDeps>,
    _user: User,
    Path(id): Path<String>,
) -> Result<Json<RecordLabel>, ApiError> {
    deps.catalog.label(&id).await.map(Json).map_err(Into::into)
}

/// Browse the exact editions issued by a label.
#[utoipa::path(get, tag = "catalog", path = "/api/v3/labels/{label_mbid}/releases", params(("label_mbid" = String, Path), LabelQuery),
    responses((status = 200, body = Page<LabelRelease>), (status = 401, description = "Not authenticated"), (status = 400, description = "Invalid label or cursor")))]
pub async fn label_releases(
    State(deps): State<CatalogDeps>,
    User(user): User,
    Path(id): Path<String>,
    ValidQuery(query): ValidQuery<LabelQuery>,
) -> Result<Json<Page<LabelRelease>>, ApiError> {
    let (offset, limit) = paging(query.limit, query.cursor.as_deref())?;
    deps.catalog
        .label_releases(&LibraryView::mine(&user), &id, offset, limit)
        .await
        .map(Json)
        .map_err(Into::into)
}

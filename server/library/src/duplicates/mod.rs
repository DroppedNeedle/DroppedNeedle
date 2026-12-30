//! Albums the library holds more than once, and verified recordings held on
//! two or more distinct release groups. For albums, every release group two
//! or more albums own is marked when two copies name one release, when the
//! copies name different releases, or when a copy has fewer indexed tracks
//! than another; an album that owns no group is listed beside albums with
//! its title and album artist. For recordings, rows come from the
//! trigger-maintained `library_track_recordings` table. Read-only: nothing
//! here writes, plans a write or asks a provider.

use std::collections::BTreeMap;

use droppedneedle_kernel::db::{CancelFlag, Db};

use crate::identity::DecisionSource;
use crate::jobs::models::OperationError;
use crate::tags::forensics::AlbumIntegrityStatus;

pub mod sql;

const RECORDING_PREFIX: &str = "recording:";

/// Which duplicates list to return.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Deserialize,
    serde::Serialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateKind {
    /// Albums held more than once (same release group or same names).
    #[default]
    Albums,
    /// Verified recordings held on two or more distinct release groups.
    Recordings,
}

/// What a group's copies show. A group lists every one that applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateClass {
    /// Two or more copies name the same release.
    SameRelease,
    /// The copies name more than one release.
    DifferentReleases,
    /// A copy has fewer indexed tracks than another.
    IncompleteCopy,
}

/// How one copy names its group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateEvidence {
    /// Its match row names the group.
    StoredMatch,
    /// Its files' tags name the group.
    FileTags,
    /// It owns no group, and its title and album artist match an album in
    /// the group.
    SameNames,
    /// It holds a verified recording on an accepted release.
    Recording,
}

/// One album in a duplicate group.
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicateCopy {
    pub album_id: String,
    pub title: String,
    pub artist: String,
    /// Indexed tracks the album holds.
    pub track_count: u64,
    /// Their bytes.
    pub total_size_bytes: u64,
    /// The distinct file formats of its indexed tracks, sorted.
    pub formats: Vec<String>,
    /// Mean DR14 score across v3-measured indexed tracks (or the recording's own DR on `Recordings`).
    pub dr_score: Option<f64>,
    /// Minimum track DR14 score across v3-measured indexed tracks (`None` for single-track recordings).
    pub dr_min: Option<f64>,
    /// Maximum track DR14 score across v3-measured indexed tracks (`None` for single-track recordings).
    pub dr_max: Option<f64>,
    /// Album-level mastering integrity status (`corrupt | suspect | padded | verified`).
    pub integrity_status: Option<AlbumIntegrityStatus>,
    /// It has cover art of its own (a folder image or an embedded picture).
    pub cover_available: bool,
    /// The release group its match row names, when it matches this group.
    pub release_group_mbid: Option<String>,
    /// The release its match row names, when the row names this group.
    pub release_mbid: Option<String>,
    /// Who set that match.
    pub decision_source: Option<DecisionSource>,
    pub evidence: DuplicateEvidence,
    /// Its match is a guess its files contradict.
    pub doubted: bool,
}

/// Albums or verified recordings the library lists more than once, with
/// their copies.
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicateGroup {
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
    pub classes: Vec<DuplicateClass>,
    pub copies: Vec<DuplicateCopy>,
}

/// One page of duplicate groups.
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicatePage {
    pub groups: Vec<DuplicateGroup>,
    /// The cursor the next page starts after.
    pub next: Option<String>,
}

/// The duplicates list over the library database.
#[derive(Clone)]
pub struct Duplicates {
    db: Db,
}

impl Duplicates {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// One page of groups of `kind`, starting after the `after` cursor.
    pub fn page(
        &self,
        kind: DuplicateKind,
        limit: usize,
        after: Option<String>,
    ) -> Result<DuplicatePage, OperationError> {
        let limit = limit.max(1);
        match kind {
            DuplicateKind::Albums => {
                let rows = self.db.read_long(
                    "library.duplicate_albums",
                    &CancelFlag::never(),
                    |conn| {
                        let mut statement = conn.prepare_cached(sql::DUPLICATE_ALBUMS.text())?;
                        let rows = statement
                            .query_map(
                                rusqlite::params![after.as_deref(), limit as i64 + 1],
                                sql::DuplicateAlbumRow::read,
                            )?
                            .collect::<Result<Vec<_>, _>>()?;
                        Ok::<_, OperationError>(rows)
                    },
                )?;
                Ok(fold_albums(rows, limit))
            }
            DuplicateKind::Recordings => {
                let cursor = after
                    .as_deref()
                    .map(|cursor| cursor.strip_prefix(RECORDING_PREFIX).unwrap_or(cursor))
                    .unwrap_or("");
                let rows = self.db.read_long(
                    "library.repeated_recordings",
                    &CancelFlag::never(),
                    |conn| {
                        let mut statement = conn.prepare_cached(sql::REPEATED_RECORDINGS.text())?;
                        let rows = statement
                            .query_map(
                                rusqlite::params![cursor, limit as i64 + 1],
                                sql::RepeatedRecordingRow::read,
                            )?
                            .collect::<Result<Vec<_>, _>>()?;
                        Ok::<_, OperationError>(rows)
                    },
                )?;
                Ok(fold_recordings(rows, limit))
            }
        }
    }
}

/// The album duplicate page's groups, built from rows ordered by group, then
/// album.
fn fold_albums(rows: Vec<sql::DuplicateAlbumRow>, limit: usize) -> DuplicatePage {
    let mut groups: Vec<DuplicateGroup> = Vec::new();
    for row in rows {
        let release_group_mbid = row.stored_match.then(|| row.group_id.clone());
        let copy = DuplicateCopy {
            album_id: row.album_id,
            title: row.title,
            artist: row.artist_name,
            track_count: row.track_count,
            total_size_bytes: row.total_size_bytes,
            formats: formats(row.formats),
            dr_score: row.dr_score.map(|v| (v * 100.0).round() / 100.0),
            dr_min: row.dr_min.map(|v| (v * 100.0).round() / 100.0),
            dr_max: row.dr_max.map(|v| (v * 100.0).round() / 100.0),
            integrity_status: row.integrity_status,
            cover_available: row.cover_available,
            release_group_mbid,
            release_mbid: row.release_mbid,
            decision_source: row.decision_source,
            evidence: if row.by_names {
                DuplicateEvidence::SameNames
            } else if row.stored_match {
                DuplicateEvidence::StoredMatch
            } else {
                DuplicateEvidence::FileTags
            },
            doubted: row.doubted,
        };
        match groups.last_mut() {
            Some(group) if group.id == row.group_id => group.copies.push(copy),
            _ => groups.push(DuplicateGroup {
                id: row.group_id.clone(),
                kind: DuplicateKind::Albums,
                title: copy.title.clone(),
                artist: copy.artist.clone(),
                classes: Vec::new(),
                copies: vec![copy],
            }),
        }
    }
    for group in &mut groups {
        group.classes = classes(&group.copies);
    }
    let more = groups.len() > limit;
    groups.truncate(limit);
    let next = if more {
        groups.last().map(|group| group.id.clone())
    } else {
        None
    };
    DuplicatePage { groups, next }
}

/// The repeated recordings page's groups, built from rows ordered by
/// recording MBID, then earliest holding album.
fn fold_recordings(rows: Vec<sql::RepeatedRecordingRow>, limit: usize) -> DuplicatePage {
    let mut groups: Vec<DuplicateGroup> = Vec::new();
    for row in rows {
        let group_id = format!("{RECORDING_PREFIX}{}", row.recording_mbid);
        let copy = DuplicateCopy {
            album_id: row.album_id,
            title: row.title,
            artist: row.artist_name,
            track_count: row.track_count,
            total_size_bytes: row.total_size_bytes,
            formats: formats(row.formats),
            dr_score: row.dr_score.map(|v| (v * 100.0).round() / 100.0),
            dr_min: None,
            dr_max: None,
            integrity_status: row.integrity_status,
            cover_available: row.cover_available,
            release_group_mbid: row.release_group_mbid,
            release_mbid: row.release_mbid,
            decision_source: row.decision_source,
            evidence: DuplicateEvidence::Recording,
            doubted: false,
        };
        match groups.last_mut() {
            Some(group) if group.id == group_id => group.copies.push(copy),
            _ => groups.push(DuplicateGroup {
                id: group_id,
                kind: DuplicateKind::Recordings,
                title: row.track_title,
                artist: row.track_artist,
                classes: Vec::new(),
                copies: vec![copy],
            }),
        }
    }
    let more = groups.len() > limit;
    groups.truncate(limit);
    let next = if more {
        groups.last().map(|group| {
            group
                .id
                .strip_prefix(RECORDING_PREFIX)
                .unwrap_or(&group.id)
                .to_owned()
        })
    } else {
        None
    };
    DuplicatePage { groups, next }
}

/// The formats a copy's tracks use, split from the group's list.
fn formats(raw: Option<String>) -> Vec<String> {
    let mut formats: Vec<String> = raw
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|format| !format.is_empty())
        .map(str::to_owned)
        .collect();
    formats.sort();
    formats.dedup();
    formats
}

/// Every reason the copies make the group a duplicate.
fn classes(copies: &[DuplicateCopy]) -> Vec<DuplicateClass> {
    let mut releases: BTreeMap<&str, u32> = BTreeMap::new();
    for copy in copies {
        if let Some(release) = copy.release_mbid.as_deref() {
            *releases.entry(release).or_default() += 1;
        }
    }
    let mut classes = Vec::new();
    if releases.values().any(|copies| *copies > 1) {
        classes.push(DuplicateClass::SameRelease);
    }
    if releases.len() > 1 {
        classes.push(DuplicateClass::DifferentReleases);
    }
    let (fewest, most) = copies.iter().fold((u64::MAX, 0), |(fewest, most), copy| {
        (fewest.min(copy.track_count), most.max(copy.track_count))
    });
    if fewest < most {
        classes.push(DuplicateClass::IncompleteCopy);
    }
    classes
}

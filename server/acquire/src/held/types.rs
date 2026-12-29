//! Row types and enum spellings for the held list store.

use rusqlite::Row;
use serde::Serialize;
use utoipa::ToSchema;

use crate::reason::Reason;

/// Where an entry's files came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryOrigin {
    Download,
    Upload,
    /// Files the import folder could not place. They belong to no user and
    /// never expire: they are the person's own copies.
    ImportFolder,
}

droppedneedle_kernel::spelled!(EntryOrigin {
    Download => "download",
    Upload => "upload",
    ImportFolder => "import_folder",
});

/// Where an entry is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    /// Waiting for a person.
    Held,
    /// A person's action runs on it now.
    Placing,
    /// Every file was decided.
    Resolved,
    /// Kept past its expiry; its held copies were removed.
    Expired,
}

impl EntryState {
    /// Waiting for a person, or being acted on: the one meaning of open
    /// (the SQL side is [`super::sql::OPEN`]).
    pub fn is_open(self) -> bool {
        matches!(self, Self::Held | Self::Placing)
    }
}

droppedneedle_kernel::spelled!(EntryState {
    Held => "held",
    Placing => "placing",
    Resolved => "resolved",
    Expired => "expired",
});

/// Which folder a held file sits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldRoot {
    /// The held folder, where a download's file is copied.
    Held,
    /// The drop staging folder, where an upload waits.
    Drop,
    /// The import folder, where a person's own file stays until it is
    /// imported or discarded.
    Import,
}

droppedneedle_kernel::spelled!(HeldRoot {
    Held => "held",
    Drop => "drop",
    Import => "import",
});

/// Whether a held file waits, or how it was decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// Waiting for a decision.
    Held,
    Imported,
    AlreadyOwned,
    Discarded,
}

droppedneedle_kernel::spelled!(FileState {
    Held => "held",
    Imported => "imported",
    AlreadyOwned => "already_owned",
    Discarded => "discarded",
});

/// What an entry is about. Written once, by [`GroupKey::text`], when the
/// entry is made: one open entry per user and key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupKey {
    /// An upload's drop item.
    Upload(i64),
    /// A track download, by recording.
    Track(String),
    /// An album download, by release group.
    Album(String),
    /// A download held before any release was matched, by task.
    Task(String),
    /// Unmatched loose songs from an import-folder job and folder, bucketed
    /// to keep each held card bounded at 100 files.
    ImportLoose {
        job_id: String,
        folder: String,
        bucket: u32,
    },
}

impl GroupKey {
    /// A download's key: its recording for a track download, else its
    /// release group, else the task itself.
    pub fn for_download(
        download_type: &str,
        recording_mbid: Option<&str>,
        release_group_mbid: Option<&str>,
        task_id: &str,
    ) -> Self {
        fn given(value: Option<&str>) -> Option<&str> {
            value.filter(|value| !value.trim().is_empty())
        }
        match (
            download_type,
            given(recording_mbid),
            given(release_group_mbid),
        ) {
            ("track", Some(recording), _) => Self::Track(recording.to_ascii_lowercase()),
            (_, _, Some(group)) => Self::Album(group.to_ascii_lowercase()),
            _ => Self::Task(task_id.to_owned()),
        }
    }

    /// The stored key.
    pub fn text(&self) -> String {
        match self {
            Self::Upload(item) => format!("upload:{item}"),
            Self::Track(recording) => format!("track:{}", recording.to_ascii_lowercase()),
            Self::Album(group) => format!("album:{}", group.to_ascii_lowercase()),
            Self::Task(task) => format!("task:{task}"),
            Self::ImportLoose {
                job_id,
                folder,
                bucket,
            } => format!("import-loose:{job_id}:{folder}:{bucket}"),
        }
    }
}

/// The track a held file was paired to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pairing {
    pub release_mbid: Option<String>,
    pub release_track_mbid: Option<String>,
    pub recording_mbid: Option<String>,
    pub disc_number: Option<i64>,
    pub track_number: Option<i64>,
    pub track_title: Option<String>,
    pub expected_duration_seconds: Option<f64>,
}

/// Forensic measurements persisted on a held file so review screens never
/// touch disk.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ForensicEvidence {
    pub dr_score: Option<f64>,
    pub existing_dr_score: Option<f64>,
    pub cutoff_hz: Option<i64>,
    pub confidence: Option<f64>,
    pub md5_mismatch: Option<bool>,
    /// Quantized 68-band 85th-percentile measured spectral profile (`-120..=0 dBFS` -> `0..=255`).
    pub spectral_profile: Option<Vec<u8>>,
}

impl ForensicEvidence {
    /// True when no forensic measurement is attached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.dr_score.is_none()
            && self.existing_dr_score.is_none()
            && self.cutoff_hz.is_none()
            && self.confidence.is_none()
            && self.md5_mismatch.is_none()
            && self
                .spectral_profile
                .as_deref()
                .is_none_or(<[u8]>::is_empty)
    }
}

/// Album-level forensic rollup across a held entry's files so UI review slips
/// never rely on `files[0]` (which may be an inconclusive intro track).
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct HeldForensicSummary {
    pub median_dr_existing: Option<f64>,
    pub median_dr_incoming: Option<f64>,
    pub flagged_count: u64,
    pub decided_count: u64,
    pub median_cutoff_hz: Option<i64>,
    pub median_confidence: Option<f64>,
    /// Representative 68-band measured spectral profile from the highest-confidence
    /// flagged track (falling back to the first file with a stored profile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectral_profile: Option<Vec<u8>>,
}

impl HeldForensicSummary {
    /// Aggregate forensic evidence across `files`. Returns `None` when none of
    /// the entry's files were held for a forensic/DR reason or carry evidence.
    #[must_use]
    pub fn from_files(files: &[HeldFile]) -> Option<Self> {
        let has_forensic = files.iter().any(|f| {
            matches!(
                f.reason,
                Reason::SuspectTranscode | Reason::LowerDynamicRange | Reason::Corrupt
            ) || !f.forensics.is_empty()
        });
        if !has_forensic {
            return None;
        }
        let mut existing_drs: Vec<f64> = Vec::new();
        let mut incoming_drs: Vec<f64> = Vec::new();
        let mut cutoffs: Vec<i64> = Vec::new();
        let mut confidences: Vec<f64> = Vec::new();
        let mut flagged_count = 0u64;
        let mut decided_count = 0u64;
        let mut best_flagged_profile: Option<(f64, Vec<u8>)> = None;
        let mut fallback_profile: Option<Vec<u8>> = None;

        for file in files {
            if let Some(dr) = file.forensics.existing_dr_score {
                existing_drs.push(dr);
            }
            if let Some(dr) = file.forensics.dr_score {
                incoming_drs.push(dr);
            }
            let is_flagged = file.forensics.cutoff_hz.is_some()
                || file.forensics.md5_mismatch == Some(true)
                || file
                    .forensics
                    .dr_score
                    .zip(file.forensics.existing_dr_score)
                    .is_some_and(|(inc, old)| old > inc);
            if is_flagged {
                flagged_count += 1;
            }
            if is_flagged
                || file.forensics.md5_mismatch == Some(false)
                || file
                    .forensics
                    .spectral_profile
                    .as_deref()
                    .is_some_and(|p| !p.is_empty())
                || file.forensics.dr_score.is_some()
            {
                decided_count += 1;
            }
            if let Some(hz) = file.forensics.cutoff_hz {
                cutoffs.push(hz);
            }
            if let Some(conf) = file.forensics.confidence {
                confidences.push(conf);
            }
            if let Some(profile) = file
                .forensics
                .spectral_profile
                .as_ref()
                .filter(|p| !p.is_empty())
            {
                if fallback_profile.is_none() {
                    fallback_profile = Some(profile.clone());
                }
                if is_flagged {
                    let score = file.forensics.confidence.unwrap_or(0.0);
                    if best_flagged_profile
                        .as_ref()
                        .is_none_or(|(best, _)| score > *best)
                    {
                        best_flagged_profile = Some((score, profile.clone()));
                    }
                }
            }
        }

        let median_f64 = |mut values: Vec<f64>| -> Option<f64> {
            if values.is_empty() {
                return None;
            }
            values.sort_by(f64::total_cmp);
            let mid = values.len() / 2;
            let raw = if values.len() % 2 == 1 {
                values[mid]
            } else {
                (values[mid - 1] + values[mid]) / 2.0
            };
            Some((raw * 100.0).round() / 100.0)
        };
        let median_i64 = |mut values: Vec<i64>| -> Option<i64> {
            if values.is_empty() {
                return None;
            }
            values.sort_unstable();
            let mid = values.len() / 2;
            Some(if values.len() % 2 == 1 {
                values[mid]
            } else {
                (values[mid - 1] + values[mid]) / 2
            })
        };

        Some(Self {
            median_dr_existing: median_f64(existing_drs),
            median_dr_incoming: median_f64(incoming_drs),
            flagged_count,
            decided_count,
            median_cutoff_hz: median_i64(cutoffs),
            median_confidence: median_f64(confidences),
            spectral_profile: best_flagged_profile.map(|(_, p)| p).or(fallback_profile),
        })
    }
}

/// One held file.
#[derive(Debug, Clone, PartialEq)]
pub struct HeldFile {
    pub id: i64,
    pub entry_id: i64,
    pub root: HeldRoot,
    /// Below its root folder.
    pub path: String,
    pub original_name: String,
    pub pairing: Pairing,
    pub file_format: Option<String>,
    pub duration_seconds: Option<f64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub bit_rate: Option<i64>,
    pub evidence_title: Option<String>,
    pub evidence_artist: Option<String>,
    pub evidence_score: Option<f64>,
    pub forensics: ForensicEvidence,
    /// `soulseek`, `usenet`, `plugin:<key>`, `upload` or `import_folder`.
    pub source: String,
    pub source_task_id: Option<String>,
    pub reason: Reason,
    pub reason_detail: Option<String>,
    /// An import-folder file's size and modification time (milliseconds)
    /// as it was listed: one that changed since is not this file any more.
    pub file_size: Option<i64>,
    pub file_modified_at: Option<i64>,
    pub created_at: i64,
}

impl HeldFile {
    pub(super) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            entry_id: row.get(1)?,
            root: row.get(2)?,
            path: row.get(3)?,
            original_name: row.get(4)?,
            pairing: Pairing {
                release_mbid: row.get(5)?,
                release_track_mbid: row.get(6)?,
                recording_mbid: row.get(7)?,
                disc_number: row.get(8)?,
                track_number: row.get(9)?,
                track_title: row.get(10)?,
                expected_duration_seconds: row.get(13)?,
            },
            file_format: row.get(11)?,
            duration_seconds: row.get(12)?,
            evidence_title: row.get(14)?,
            evidence_artist: row.get(15)?,
            evidence_score: row.get(16)?,
            source: row.get(17)?,
            source_task_id: row.get(18)?,
            reason: Reason::from_stored(&row.get::<_, String>(19)?),
            reason_detail: row.get(20)?,
            created_at: row.get(21)?,
            file_size: row.get(22)?,
            file_modified_at: row.get(23)?,
            sample_rate: row.get(24)?,
            bit_depth: row.get(25)?,
            bit_rate: row.get(26)?,
            forensics: ForensicEvidence {
                dr_score: row.get(27)?,
                existing_dr_score: row.get(28)?,
                cutoff_hz: row.get(29)?,
                confidence: row.get(30)?,
                md5_mismatch: row.get::<_, Option<i64>>(31)?.map(|v| v != 0),
                spectral_profile: row.get(32)?,
            },
        })
    }

    /// Paired to a release track, so it can be placed as it is.
    pub fn is_paired(&self) -> bool {
        self.pairing
            .release_track_mbid
            .as_deref()
            .is_some_and(|id| !id.is_empty())
            || self
                .pairing
                .recording_mbid
                .as_deref()
                .is_some_and(|id| !id.is_empty())
    }

    /// Clean filename for display: strips the `{index:03}_` upload staging prefix
    /// added only to top-level staged drop uploads (`HeldRoot::Drop` without `/`).
    #[must_use]
    pub fn display_name(&self) -> String {
        if self.root == HeldRoot::Drop && !self.original_name.contains('/') {
            let bytes = self.original_name.as_bytes();
            if bytes.len() > 4 && bytes[..3].iter().all(u8::is_ascii_digit) && bytes[3] == b'_' {
                return self.original_name[4..].to_owned();
            }
        }
        self.original_name.clone()
    }
}

/// One entry and its held files.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: i64,
    /// `None` for import-folder work, which only admins see.
    pub user_id: Option<String>,
    /// The owner's display name as other users see it; `None` for
    /// import-folder work.
    pub user_name: Option<String>,
    pub origin: EntryOrigin,
    pub group_key: String,
    pub release_group_mbid: Option<String>,
    pub recording_mbid: Option<String>,
    pub drop_item_id: Option<i64>,
    pub artist_name: Option<String>,
    pub album_title: Option<String>,
    pub state: EntryState,
    pub created_at: i64,
    /// `None` for files that never expire (the import folder's).
    pub expires_at: Option<i64>,
    /// When the held loop next retries its files our side could not take;
    /// `None` for at its next pass.
    pub retry_at: Option<i64>,
    /// True when at least one sibling file in this entry is already resolved.
    pub has_resolved_files: bool,
    /// True when this entry came from a drop upload's loose-tracks unit.
    pub is_loose_unit: bool,
    pub files: Vec<HeldFile>,
}

impl Entry {
    pub(super) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            user_id: row.get(1)?,
            origin: row.get(2)?,
            group_key: row.get(3)?,
            release_group_mbid: row.get(4)?,
            recording_mbid: row.get(5)?,
            drop_item_id: row.get(6)?,
            artist_name: row.get(7)?,
            album_title: row.get(8)?,
            state: row.get(9)?,
            created_at: row.get(10)?,
            expires_at: row.get(11)?,
            retry_at: row.get(12)?,
            has_resolved_files: row.get(13)?,
            is_loose_unit: row.get(14)?,
            user_name: row.get(15)?,
            files: Vec::new(),
        })
    }
}

/// The entry files join.
#[derive(Debug, Clone)]
pub struct NewEntry {
    /// `None` for import-folder work.
    pub user_id: Option<String>,
    pub origin: EntryOrigin,
    pub key: GroupKey,
    pub release_group_mbid: Option<String>,
    pub recording_mbid: Option<String>,
    pub drop_item_id: Option<i64>,
    pub artist_name: Option<String>,
    pub album_title: Option<String>,
}

/// A file to hold.
#[derive(Debug, Clone)]
pub struct NewFile {
    pub root: HeldRoot,
    /// Below its root folder.
    pub path: String,
    pub original_name: String,
    pub pairing: Pairing,
    pub file_format: Option<String>,
    pub duration_seconds: Option<f64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub bit_rate: Option<i64>,
    pub evidence_title: Option<String>,
    pub evidence_artist: Option<String>,
    pub evidence_score: Option<f64>,
    pub forensics: ForensicEvidence,
    pub source: String,
    pub source_task_id: Option<String>,
    pub reason: Reason,
    pub reason_detail: Option<String>,
    /// An import-folder file's size and modification time as listed.
    pub file_size: Option<i64>,
    pub file_modified_at: Option<i64>,
}

impl NewFile {
    /// A file at `path` below `root`, named after its last part, held for
    /// `reason`, with nothing else known about it yet.
    pub fn new(root: HeldRoot, path: &str, reason: Reason, source: &str) -> Self {
        Self {
            root,
            original_name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            path: path.to_owned(),
            pairing: Pairing::default(),
            file_format: path
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase()),
            duration_seconds: None,
            sample_rate: None,
            bit_depth: None,
            bit_rate: None,
            evidence_title: None,
            evidence_artist: None,
            evidence_score: None,
            forensics: ForensicEvidence::default(),
            source: source.to_owned(),
            source_task_id: None,
            reason,
            reason_detail: None,
            file_size: None,
            file_modified_at: None,
        }
    }

    /// An uploaded file at `path` below the drop folder, which starts with
    /// its job's folder. It is named by its path below that folder, so two
    /// discs' `01.flac` stay apart.
    pub fn upload(path: &str, reason: Reason) -> Self {
        Self {
            original_name: path
                .split_once('/')
                .map_or(path, |(_, below)| below)
                .to_owned(),
            ..Self::new(HeldRoot::Drop, path, reason, "upload")
        }
    }

    /// A file at `path` below the import folder, named by that path.
    pub fn import_folder(path: &str, reason: Reason) -> Self {
        Self::new(HeldRoot::Import, path, reason, "import_folder")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_named(root: HeldRoot, original_name: &str) -> HeldFile {
        HeldFile {
            id: 1,
            entry_id: 1,
            root,
            path: original_name.to_owned(),
            original_name: original_name.to_owned(),
            pairing: Pairing::default(),
            file_format: Some("flac".to_owned()),
            duration_seconds: None,
            sample_rate: None,
            bit_depth: None,
            bit_rate: None,
            evidence_title: None,
            evidence_artist: None,
            evidence_score: None,
            forensics: ForensicEvidence::default(),
            source: "upload".to_owned(),
            source_task_id: None,
            reason: Reason::NoAlbumMatch,
            reason_detail: None,
            file_size: None,
            file_modified_at: None,
            created_at: 1,
        }
    }

    #[test]
    fn display_name_strips_staging_prefix_only_on_top_level_drop_uploads() {
        assert_eq!(
            file_named(HeldRoot::Drop, "000_01 - Lantern Light.flac").display_name(),
            "01 - Lantern Light.flac"
        );
        // Nested drop zip folder: untouched.
        assert_eq!(
            file_named(HeldRoot::Drop, "Album/001_Intro.flac").display_name(),
            "Album/001_Intro.flac"
        );
        // Download and import-folder files legitimately named 001_Intro.flac: untouched.
        assert_eq!(
            file_named(HeldRoot::Held, "001_Intro.flac").display_name(),
            "001_Intro.flac"
        );
        assert_eq!(
            file_named(HeldRoot::Import, "001_Intro.flac").display_name(),
            "001_Intro.flac"
        );
        // Non-digit prefix or short name: untouched.
        assert_eq!(
            file_named(HeldRoot::Drop, "01_Intro.flac").display_name(),
            "01_Intro.flac"
        );
        assert_eq!(file_named(HeldRoot::Drop, "000_").display_name(), "000_");
    }

    #[test]
    fn entry_row_sql_matches_loose_unit_name_constant() {
        let expected = format!(
            "i.folder_name = '{}'",
            crate::drop_import::extract::LOOSE_UNIT_NAME
        );
        assert!(
            super::super::sql::ENTRY_ROW.contains(&expected),
            "ENTRY_ROW SQL must stay aligned with LOOSE_UNIT_NAME"
        );
    }
}

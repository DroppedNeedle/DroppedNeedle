//! Curated mood, vocal, texture and instrument sound tags derived from the
//! 50-tag `MSD_musicnn` sigmoid vector (`[u8; 50]`), plus style-aware labels
//! for the 2D Sound Map and Listening Clock summaries.
//!
//! Single source of truth: [`curated_for_raw`] feeds BOTH in-RAM
//! `SoundTrack::curated_mask` AND the SQLite `library_track_sound_tags` table
//! (smart playlists). Bump [`CURATED_TAG_VERSION`] to re-materialize existing
//! rows in zero-ONNX chunks via [`backfill_batch`].

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{TAG_COUNT, sql};

/// Materialization version stored in `library_sound_analyses.tags_indexed_version`.
/// Bump whenever thresholds or conflict rules change to trigger zero-ONNX backfill.
pub const CURATED_TAG_VERSION: i64 = 3;

/// Minimum raw `instrumental` score (`0..=255`) at which sub-strong vocal tags
/// are suppressed.
pub const INSTRUMENTAL_SUPPRESS_SCORE: u8 = 34;

/// Maximum curated tags kept per track after two-gate calibration.
pub const MAX_CURATED_PER_TRACK: usize = 4;

/// Default rows processed per zero-ONNX backfill transaction.
pub const BACKFILL_BATCH_LIMIT: usize = 500;

/// The 14 clean mood, vocal, texture and instrument tags exposed in Smart
/// Playlists (`library_track_sound_tags.tag_slug`) and the `/sound` Tags
/// explorer. Deliberately excludes broad genre labels to avoid duplicating
/// Smart Playlist Genre rules.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CuratedSoundTag {
    Mellow,
    Chill,
    Ambient,
    Sad,
    Happy,
    Party,
    Dance,
    Experimental,
    Acoustic,
    Instrumental,
    Guitar,
    Electronic,
    FemaleVocals,
    MaleVocals,
}

droppedneedle_kernel::spelled!(CuratedSoundTag {
    Mellow => "mellow",
    Chill => "chill",
    Ambient => "ambient",
    Sad => "sad",
    Happy => "happy",
    Party => "party",
    Dance => "dance",
    Experimental => "experimental",
    Acoustic => "acoustic",
    Instrumental => "instrumental",
    Guitar => "guitar",
    Electronic => "electronic",
    FemaleVocals => "female_vocals",
    MaleVocals => "male_vocals",
});

impl CuratedSoundTag {
    /// Stable bit position (`0..14`) for `curated_mask`.
    #[must_use]
    pub const fn bit_index(self) -> u8 {
        match self {
            Self::Mellow => 0,
            Self::Chill => 1,
            Self::Ambient => 2,
            Self::Sad => 3,
            Self::Happy => 4,
            Self::Party => 5,
            Self::Dance => 6,
            Self::Experimental => 7,
            Self::Acoustic => 8,
            Self::Instrumental => 9,
            Self::Guitar => 10,
            Self::Electronic => 11,
            Self::FemaleVocals => 12,
            Self::MaleVocals => 13,
        }
    }

    /// Single-bit mask (`1 << bit_index`) for O(1) bitset intersections.
    #[must_use]
    pub const fn bit(self) -> u16 {
        1u16 << self.bit_index()
    }

    /// Canonical wire/DB slug.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        self.as_str()
    }

    /// Parse from a wire/DB slug.
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::parse(slug)
    }

    /// Human-readable UI label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mellow => "Mellow",
            Self::Chill => "Chill",
            Self::Ambient => "Ambient",
            Self::Sad => "Sad",
            Self::Happy => "Happy",
            Self::Party => "Party",
            Self::Dance => "Dance",
            Self::Experimental => "Experimental",
            Self::Acoustic => "Acoustic",
            Self::Instrumental => "Instrumental",
            Self::Guitar => "Guitar",
            Self::Electronic => "Electronic",
            Self::FemaleVocals => "Female vocals",
            Self::MaleVocals => "Male vocals",
        }
    }

    /// Indices into [`super::TAGS`] whose maximum defines this tag's raw score.
    #[must_use]
    pub const fn raw_indices(self) -> &'static [usize] {
        match self {
            Self::Mellow => &[17],
            Self::Chill => &[12, 22],
            Self::Ambient => &[28],
            Self::Sad => &[47],
            Self::Happy => &[49],
            Self::Party => &[35],
            Self::Dance => &[6],
            Self::Experimental => &[30],
            Self::Acoustic => &[29],
            Self::Instrumental => &[23],
            Self::Guitar => &[32],
            Self::Electronic => &[4, 18, 41],
            Self::FemaleVocals => &[5, 31],
            Self::MaleVocals => &[13],
        }
    }

    /// Calibrated `(min_score, strong_score)` gate thresholds in `0..=255`.
    ///
    /// Enforces sensible probability minimums (`>= 12`, ~4.7%) across every tag
    /// so tiny low-prior noise readings (`2-6 / 255`) can never outrank strong
    /// genre or mood activations via inflated lift ratios.
    #[must_use]
    pub const fn thresholds(self) -> (u8, u8) {
        match self {
            Self::Mellow => (16, 28),
            Self::Chill => (22, 38),
            Self::Ambient => (22, 38),
            Self::Sad => (14, 24),
            Self::Happy => (12, 22),
            Self::Party => (14, 24),
            Self::Dance => (26, 50),
            Self::Experimental => (18, 30),
            Self::Acoustic => (20, 38),
            Self::Instrumental => (22, 38),
            Self::Guitar => (16, 28),
            Self::Electronic => (58, 92),
            Self::FemaleVocals => (56, 82),
            Self::MaleVocals => (16, 28),
        }
    }

    /// Raw score (`0..=255`) from a 50-tag `MSD_musicnn` byte slice.
    #[must_use]
    pub fn raw_score(self, raw: &[u8; TAG_COUNT]) -> u8 {
        self.raw_indices()
            .iter()
            .map(|&idx| raw[idx])
            .max()
            .unwrap_or(0)
    }
}

/// 26 clean sonic tags (the 14 curated mood/vocal/texture tags + 12 sonic style
/// tags, excluding decades and noisy subjective tags) used in-memory for 2D
/// Sound Map region labels and Listening Clock `shift_summary`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MapLabelTag {
    Mellow,
    Chill,
    Ambient,
    Sad,
    Happy,
    Party,
    Dance,
    Experimental,
    Acoustic,
    Instrumental,
    Guitar,
    Electronic,
    FemaleVocals,
    MaleVocals,
    Rock,
    Pop,
    Indie,
    Alternative,
    Folk,
    Jazz,
    Metal,
    Punk,
    HipHop,
    Soul,
    Blues,
    Country,
}

impl MapLabelTag {
    /// Every map label tag in stable index order (`0..26`).
    pub const ALL: [Self; 26] = [
        Self::Mellow,
        Self::Chill,
        Self::Ambient,
        Self::Sad,
        Self::Happy,
        Self::Party,
        Self::Dance,
        Self::Experimental,
        Self::Acoustic,
        Self::Instrumental,
        Self::Guitar,
        Self::Electronic,
        Self::FemaleVocals,
        Self::MaleVocals,
        Self::Rock,
        Self::Pop,
        Self::Indie,
        Self::Alternative,
        Self::Folk,
        Self::Jazz,
        Self::Metal,
        Self::Punk,
        Self::HipHop,
        Self::Soul,
        Self::Blues,
        Self::Country,
    ];

    /// Dense index (`0..26`) matching `SoundMapProjection::primary_tags`.
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::Mellow => 0,
            Self::Chill => 1,
            Self::Ambient => 2,
            Self::Sad => 3,
            Self::Happy => 4,
            Self::Party => 5,
            Self::Dance => 6,
            Self::Experimental => 7,
            Self::Acoustic => 8,
            Self::Instrumental => 9,
            Self::Guitar => 10,
            Self::Electronic => 11,
            Self::FemaleVocals => 12,
            Self::MaleVocals => 13,
            Self::Rock => 14,
            Self::Pop => 15,
            Self::Indie => 16,
            Self::Alternative => 17,
            Self::Folk => 18,
            Self::Jazz => 19,
            Self::Metal => 20,
            Self::Punk => 21,
            Self::HipHop => 22,
            Self::Soul => 23,
            Self::Blues => 24,
            Self::Country => 25,
        }
    }

    /// Human-readable UI label for 2D map regions and Listening Clock shifts.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mellow => "Mellow",
            Self::Chill => "Chill",
            Self::Ambient => "Ambient",
            Self::Sad => "Sad",
            Self::Happy => "Happy",
            Self::Party => "Party",
            Self::Dance => "Dance",
            Self::Experimental => "Experimental",
            Self::Acoustic => "Acoustic",
            Self::Instrumental => "Instrumental",
            Self::Guitar => "Guitar",
            Self::Electronic => "Electronic",
            Self::FemaleVocals => "Female vocals",
            Self::MaleVocals => "Male vocals",
            Self::Rock => "Rock",
            Self::Pop => "Pop",
            Self::Indie => "Indie",
            Self::Alternative => "Alternative",
            Self::Folk => "Folk",
            Self::Jazz => "Jazz",
            Self::Metal => "Metal",
            Self::Punk => "Punk",
            Self::HipHop => "Hip-Hop",
            Self::Soul => "Soul",
            Self::Blues => "Blues",
            Self::Country => "Country",
        }
    }

    /// Indices into [`super::TAGS`] whose maximum defines this label's raw score.
    #[must_use]
    pub const fn raw_indices(self) -> &'static [usize] {
        match self {
            Self::Mellow => CuratedSoundTag::Mellow.raw_indices(),
            Self::Chill => CuratedSoundTag::Chill.raw_indices(),
            Self::Ambient => CuratedSoundTag::Ambient.raw_indices(),
            Self::Sad => CuratedSoundTag::Sad.raw_indices(),
            Self::Happy => CuratedSoundTag::Happy.raw_indices(),
            Self::Party => CuratedSoundTag::Party.raw_indices(),
            Self::Dance => CuratedSoundTag::Dance.raw_indices(),
            Self::Experimental => CuratedSoundTag::Experimental.raw_indices(),
            Self::Acoustic => CuratedSoundTag::Acoustic.raw_indices(),
            Self::Instrumental => CuratedSoundTag::Instrumental.raw_indices(),
            Self::Guitar => CuratedSoundTag::Guitar.raw_indices(),
            Self::Electronic => CuratedSoundTag::Electronic.raw_indices(),
            Self::FemaleVocals => CuratedSoundTag::FemaleVocals.raw_indices(),
            Self::MaleVocals => CuratedSoundTag::MaleVocals.raw_indices(),
            Self::Rock => &[0, 14, 27, 43],
            Self::Pop => &[1, 46],
            Self::Indie => &[3, 16],
            Self::Alternative => &[2, 8],
            Self::Folk => &[20],
            Self::Jazz => &[9],
            Self::Metal => &[11, 42],
            Self::Punk => &[24],
            Self::HipHop => &[33],
            Self::Soul => &[15, 40, 45],
            Self::Blues => &[26],
            Self::Country => &[36],
        }
    }

    /// Raw score (`0..=255`) from a 50-tag `MSD_musicnn` byte slice.
    #[must_use]
    pub fn raw_score(self, raw: &[u8; TAG_COUNT]) -> u8 {
        self.raw_indices()
            .iter()
            .map(|&idx| raw[idx])
            .max()
            .unwrap_or(0)
    }

    /// Whether this tag is a vocal-gender attribute excluded from 2D Sound Map
    /// primary colors and geographic region labels so clusters label by music
    /// style, mood, or texture rather than singer gender.
    #[must_use]
    pub const fn is_vocal_gender(self) -> bool {
        matches!(self, Self::FemaleVocals | Self::MaleVocals)
    }

    /// Minimum mean raw score for a map cell to take this label.
    /// The 14 curated tags derive directly from [`CuratedSoundTag::thresholds`]
    /// so map lifts share the exact v2 calibration.
    #[must_use]
    pub const fn min_label_score(self) -> f32 {
        match self {
            Self::Mellow => CuratedSoundTag::Mellow.thresholds().0 as f32,
            Self::Chill => CuratedSoundTag::Chill.thresholds().0 as f32,
            Self::Ambient => CuratedSoundTag::Ambient.thresholds().0 as f32,
            Self::Sad => CuratedSoundTag::Sad.thresholds().0 as f32,
            Self::Happy => CuratedSoundTag::Happy.thresholds().0 as f32,
            Self::Party => CuratedSoundTag::Party.thresholds().0 as f32,
            Self::Dance => CuratedSoundTag::Dance.thresholds().0 as f32,
            Self::Experimental => CuratedSoundTag::Experimental.thresholds().0 as f32,
            Self::Acoustic => CuratedSoundTag::Acoustic.thresholds().0 as f32,
            Self::Instrumental => CuratedSoundTag::Instrumental.thresholds().0 as f32,
            Self::Guitar => CuratedSoundTag::Guitar.thresholds().0 as f32,
            Self::Electronic => CuratedSoundTag::Electronic.thresholds().0 as f32,
            Self::FemaleVocals => CuratedSoundTag::FemaleVocals.thresholds().0 as f32,
            Self::MaleVocals => CuratedSoundTag::MaleVocals.thresholds().0 as f32,
            Self::Rock | Self::Pop | Self::Indie | Self::Alternative => 36.0,
            Self::Folk | Self::Jazz | Self::Metal | Self::Punk => 24.0,
            Self::HipHop | Self::Soul | Self::Blues | Self::Country => 22.0,
        }
    }

    /// Strongest map label tag for an album's mean 50-tag vector (excluding
    /// vocal-gender tags), or `255` when no label clears a minimal floor.
    #[must_use]
    pub fn primary_for_raw(raw: &[u8; TAG_COUNT]) -> u8 {
        let mut best_idx = 255u8;
        let mut best_lift = 0.0f32;
        for tag in Self::ALL {
            if tag.is_vocal_gender() {
                continue;
            }
            let score = f32::from(tag.raw_score(raw));
            let lift = score / tag.min_label_score();
            if lift >= 0.75 && lift > best_lift {
                best_lift = lift;
                best_idx = tag.index();
            }
        }
        best_idx
    }

    /// Z-score standardized prominence for `score` against library-wide
    /// [`TagStats`] (falls back to prior-calibrated lift when uncalibrated).
    #[must_use]
    pub fn z_score(self, score: f32, stats: &TagStats) -> f32 {
        let idx = usize::from(self.index());
        if stats.calibrated {
            (score - stats.means[idx]) / stats.stds[idx].max(6.0)
        } else {
            score / self.min_label_score()
        }
    }

    /// Strongest non-vocal-gender map label tag for an album's mean 50-tag
    /// vector using library-calibrated z-scores when available.
    #[must_use]
    pub fn primary_for_raw_calibrated(raw: &[u8; TAG_COUNT], stats: &TagStats) -> u8 {
        if !stats.calibrated {
            return Self::primary_for_raw(raw);
        }
        let mut best_idx = 255u8;
        let mut best_score = 0.0f32;
        for tag in Self::ALL {
            if tag.is_vocal_gender() {
                continue;
            }
            let score = f32::from(tag.raw_score(raw));
            let floor = tag.min_label_score() * 0.75;
            if score < floor {
                continue;
            }
            let z = tag.z_score(score, stats);
            let combined = z + 0.35 * (score / tag.min_label_score());
            if combined > best_score {
                best_score = combined;
                best_idx = tag.index();
            }
        }
        if best_idx == 255 {
            Self::primary_for_raw(raw)
        } else {
            best_idx
        }
    }
}

/// Library-wide tag score statistics (`MapLabelTag` mean/std + `CuratedSoundTag`
/// 85th-percentile quantile floors) computed on [`super::SoundIndex`] build.
#[derive(Debug, Clone)]
pub struct TagStats {
    pub means: [f32; MapLabelTag::ALL.len()],
    pub stds: [f32; MapLabelTag::ALL.len()],
    pub curated_p85: [u8; CuratedSoundTag::ALL.len()],
    pub calibrated: bool,
}

impl Default for TagStats {
    fn default() -> Self {
        Self {
            means: [0.0; MapLabelTag::ALL.len()],
            stds: [16.0; MapLabelTag::ALL.len()],
            curated_p85: std::array::from_fn(|i| CuratedSoundTag::ALL[i].thresholds().0),
            calibrated: false,
        }
    }
}

impl TagStats {
    /// Compute library-wide tag means, standard deviations, and 85th-percentile
    /// quantile floors across `raw_slices` in a single O(N * 26) histogram pass.
    #[must_use]
    pub fn compute<'a>(raw_slices: impl Iterator<Item = &'a [u8; TAG_COUNT]>) -> Self {
        let mut count = 0u64;
        let mut sums = [0.0f64; MapLabelTag::ALL.len()];
        let mut sq_sums = [0.0f64; MapLabelTag::ALL.len()];
        let mut hist = [[0u32; 256]; CuratedSoundTag::ALL.len()];

        for raw in raw_slices {
            count += 1;
            for tag in MapLabelTag::ALL {
                let v = tag.raw_score(raw);
                let vf = f64::from(v);
                let idx = usize::from(tag.index());
                sums[idx] += vf;
                sq_sums[idx] += vf * vf;
            }
            for tag in CuratedSoundTag::ALL {
                let v = tag.raw_score(raw);
                hist[usize::from(tag.bit_index())][usize::from(v)] =
                    hist[usize::from(tag.bit_index())][usize::from(v)].saturating_add(1);
            }
        }

        if count < 16 {
            return Self::default();
        }
        let inv_n = 1.0 / count as f64;
        let means: [f32; MapLabelTag::ALL.len()] =
            std::array::from_fn(|i| (sums[i] * inv_n) as f32);
        let stds: [f32; MapLabelTag::ALL.len()] = std::array::from_fn(|i| {
            let m = sums[i] * inv_n;
            let var = (sq_sums[i] * inv_n - m * m).max(0.0);
            (var.sqrt() as f32).max(6.0)
        });
        let target = ((count as f64) * 0.85).ceil() as u64;
        let curated_p85: [u8; CuratedSoundTag::ALL.len()] = std::array::from_fn(|i| {
            let min_floor = CuratedSoundTag::ALL[i].thresholds().0;
            let mut acc = 0u64;
            let mut q = min_floor;
            for (bin, &c) in hist[i].iter().enumerate() {
                acc += u64::from(c);
                if acc >= target {
                    q = bin as u8;
                    break;
                }
            }
            q.max(min_floor)
        });

        Self {
            means,
            stds,
            curated_p85,
            calibrated: true,
        }
    }
}

/// Library-calibrated lift for `tag` on `raw`: uses `max(min_score, p85)` when
/// library quantile calibration is available so noisy low-prior tags never
/// outrank strong activations.
#[must_use]
pub fn curated_lift_calibrated(
    tag: CuratedSoundTag,
    raw: &[u8; TAG_COUNT],
    stats: &TagStats,
) -> f32 {
    let (min_score, _) = tag.thresholds();
    let floor = if stats.calibrated {
        min_score.max(stats.curated_p85[usize::from(tag.bit_index())])
    } else {
        min_score
    };
    f32::from(tag.raw_score(raw)) / f32::from(floor.max(1))
}

/// Prior-calibrated lift (`score / min_score`) for `tag` on a 50-tag vector.
#[must_use]
pub fn curated_lift(tag: CuratedSoundTag, raw: &[u8; TAG_COUNT]) -> f32 {
    let (min_score, _) = tag.thresholds();
    f32::from(tag.raw_score(raw)) / f32::from(min_score)
}

/// Two-gate calibrated curated tags for a track's 50-tag `MSD_musicnn` scores.
///
/// Gate 1 keeps every tag whose raw score clears its prior-calibrated
/// `min_score` (`lift = score / min_score >= 1.0`), applies vocal/instrumental
/// conflict guards, sorts by `(lift DESC, score DESC, tag ASC)`, and then Gate 2
/// drops tags with `lift < 0.45 * best_lift` unless they clear `strong_score`,
/// capping at [`MAX_CURATED_PER_TRACK`] (4).
#[must_use]
pub fn curated_for_raw(raw: &[u8; TAG_COUNT]) -> Vec<(CuratedSoundTag, u8)> {
    struct Cand {
        tag: CuratedSoundTag,
        score: u8,
        strong: u8,
        lift: f32,
    }

    let mut cands: Vec<Cand> = CuratedSoundTag::ALL
        .into_iter()
        .filter_map(|tag| {
            let (min_score, strong) = tag.thresholds();
            let score = tag.raw_score(raw);
            (score >= min_score).then(|| Cand {
                tag,
                score,
                strong,
                lift: f32::from(score) / f32::from(min_score),
            })
        })
        .collect();

    if cands.is_empty() {
        return Vec::new();
    }

    // Conflict guard 1: strong instrumental (>= INSTRUMENTAL_SUPPRESS_SCORE) suppresses sub-strong vocal tags.
    let strong_instrumental = cands
        .iter()
        .any(|c| c.tag == CuratedSoundTag::Instrumental && c.score >= INSTRUMENTAL_SUPPRESS_SCORE);
    if strong_instrumental {
        cands.retain(|c| {
            !matches!(
                c.tag,
                CuratedSoundTag::FemaleVocals | CuratedSoundTag::MaleVocals
            ) || c.score >= c.strong
        });
    }

    // Conflict guard 2: keep at most one vocal gender unless both clear `strong_score`.
    let fv = cands
        .iter()
        .find(|c| c.tag == CuratedSoundTag::FemaleVocals);
    let mv = cands.iter().find(|c| c.tag == CuratedSoundTag::MaleVocals);
    if let (Some(f), Some(m)) = (fv, mv)
        && !(f.score >= f.strong && m.score >= m.strong)
    {
        let drop_tag = match f
            .lift
            .total_cmp(&m.lift)
            .then_with(|| f.score.cmp(&m.score))
        {
            std::cmp::Ordering::Less => CuratedSoundTag::FemaleVocals,
            std::cmp::Ordering::Greater | std::cmp::Ordering::Equal => CuratedSoundTag::MaleVocals,
        };
        cands.retain(|c| c.tag != drop_tag);
    }

    if cands.is_empty() {
        return Vec::new();
    }

    cands.sort_by(|a, b| {
        b.lift
            .total_cmp(&a.lift)
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| a.tag.cmp(&b.tag))
    });

    let best_lift = cands[0].lift;
    let relative_floor = 0.45 * best_lift;
    cands
        .into_iter()
        .filter(|c| c.lift >= relative_floor || c.score >= c.strong)
        .take(MAX_CURATED_PER_TRACK)
        .map(|c| (c.tag, c.score))
        .collect()
}

/// 14-bit bitmask of [`CuratedSoundTag`]s matching [`curated_for_raw`].
#[must_use]
pub fn curated_mask(raw: &[u8; TAG_COUNT]) -> u16 {
    curated_for_raw(raw)
        .into_iter()
        .fold(0u16, |mask, (tag, _)| mask | tag.bit())
}

/// Replace `library_track_sound_tags` rows for `(track_id, analysis_version)`
/// inside the caller's write transaction. Clears all rows when `raw_tags` is
/// `None` (non-analysed outcome).
pub(crate) fn write_track_tags(
    tx: &Connection,
    track_id: &str,
    analysis_version: i64,
    stat_revision: &str,
    raw_tags: Option<&[u8]>,
) -> rusqlite::Result<()> {
    droppedneedle_kernel::db::notify_on_commit(droppedneedle_kernel::db::topics::SOUND);
    tx.prepare_cached(sql::DELETE_TRACK_TAGS.text())?
        .execute(params![track_id, analysis_version])?;
    let Some(bytes) = raw_tags else {
        return Ok(());
    };
    let Ok(raw) = <&[u8; TAG_COUNT]>::try_from(bytes) else {
        return Ok(());
    };
    let mut insert = tx.prepare_cached(sql::INSERT_TRACK_TAG.text())?;
    for (tag, score) in curated_for_raw(raw) {
        insert.execute(params![
            track_id,
            analysis_version,
            tag,
            i64::from(score),
            stat_revision
        ])?;
    }
    Ok(())
}

/// Backfill up to `limit` analysed rows at `analysis_version` whose
/// `tags_indexed_version < CURATED_TAG_VERSION` inside `tx`, with zero ONNX.
pub fn backfill_batch(
    tx: &Connection,
    analysis_version: i64,
    limit: usize,
) -> rusqlite::Result<usize> {
    if limit == 0 {
        return Ok(0);
    }
    let due: Vec<sql::BackfillRow> = tx
        .prepare_cached(sql::TAGS_BACKFILL_DUE.text())?
        .query_map(
            params![
                analysis_version,
                CURATED_TAG_VERSION,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            sql::BackfillRow::read,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if due.is_empty() {
        return Ok(0);
    }
    let mut mark = tx.prepare_cached(sql::MARK_TAGS_INDEXED.text())?;
    for row in &due {
        write_track_tags(
            tx,
            &row.local_track_id,
            analysis_version,
            &row.stat_revision,
            Some(&row.tags),
        )?;
        mark.execute(params![
            row.local_track_id,
            analysis_version,
            CURATED_TAG_VERSION,
            row.stat_revision,
        ])?;
    }
    Ok(due.len())
}

#[cfg(test)]
#[path = "tags_tests.rs"]
mod tests;

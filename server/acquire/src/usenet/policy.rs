//! Usenet policy: quality tiers, timeouts, retention.
//!
//! [`UsenetPolicy`] holds the subset of the download policy the Usenet
//! clients consume, with the shipped defaults; the acquisition clients fill it
//! from the download policy settings ([`UsenetPolicy::from_saved`]).

use std::collections::HashMap;
use std::time::Duration;

use crate::landing::quality::{RecipeFit, names_format, recipe_fit};
use crate::settings::{
    clamp_u32, clamp_u64, has_ignored_term, missing_required_term, normalise_terms,
};
use droppedneedle_kernel::runtime_config::sections::{DownloadPolicy, QualityRecipeEntry};

/// Words in a release title that name a format a recipe cannot list.
const OTHER_FORMAT_WORDS: [&str; 7] = ["ogg", "vorbis", "opus", "aac", "m4a", "alac", "wav"];

/// Sample-rate tokens recognized in Usenet release titles, highest first.
const SAMPLE_RATES: [(&str, &str, i32); 10] = [
    ("384", "384khz", 384_000),
    ("192", "192khz", 192_000),
    ("176.4", "176.4khz", 176_400),
    ("176", "176khz", 176_400),
    ("96", "96khz", 96_000),
    ("88.2", "88.2khz", 88_200),
    ("88", "88khz", 88_200),
    ("48", "48khz", 48_000),
    ("44.1", "44.1khz", 44_100),
    ("44", "44khz", 44_100),
];

/// CD-range sample rates accepted alongside a `16` bit-depth pair.
const CD_RATES: [(&str, &str, i32); 3] = [
    ("48", "48khz", 48_000),
    ("44.1", "44.1khz", 44_100),
    ("44", "44khz", 44_100),
];

/// Whether `chars[i]` is a decimal dot in an audio sample rate (`44.1`,
/// `88.2`, `176.4`, `352.8`, with or without `kHz`) rather than a dot
/// separating dotted scene release tokens (`1994.24-96`, `1994.24bit`,
/// `1994.96kHz`, `1994.128kbps`, `24.96`).
fn is_decimal_dot(current: &str, chars: &[char], i: usize) -> bool {
    chars[i] == '.'
        && (2..=3).contains(&current.len())
        && current.bytes().all(|b| b.is_ascii_digit())
        && chars.get(i + 1).is_some_and(char::is_ascii_digit)
        && chars.get(i + 2).is_none_or(|c| !c.is_ascii_digit())
}

/// Split `text` into lowercased tokens, keeping a decimal `.` in sample rates
/// intact (`44.1kHz` -> `44.1khz`, `88.2` -> `88.2`) while splitting dotted
/// scene names (`Artist.Album.1994.24-96.FLAC`).
fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_alphanumeric() || is_decimal_dot(&current, &chars, i) {
            current.extend(ch.to_lowercase());
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// The words a release title says: its own, with requested artist/album tokens
/// masked to `None` gaps outside brackets so an album called Opus or 24 does
/// not disguise or fabricate quality signals, while bracketed release tags
/// remain intact and adjacent pairs never bridge across a masked token or
/// bracket edge.
pub(crate) struct TitleWords(Vec<Option<String>>);

impl TitleWords {
    pub(crate) fn new(title: &str, names: &[&str]) -> Self {
        let mut asked: HashMap<String, usize> = HashMap::new();
        for name in names {
            for word in words(name) {
                *asked.entry(word).or_insert(0) += 1;
            }
        }

        let chars: Vec<char> = title.chars().collect();
        let mut out: Vec<Option<String>> = Vec::new();
        let mut current = String::new();
        let mut depth: usize = 0;

        let flush = |current: &mut String,
                     inside_brackets: bool,
                     asked: &mut HashMap<String, usize>,
                     out: &mut Vec<Option<String>>| {
            if current.is_empty() {
                return;
            }
            let word = std::mem::take(current);
            if !inside_brackets
                && let Some(count) = asked.get_mut(&word)
                && *count > 0
            {
                *count -= 1;
                out.push(None);
                return;
            }
            out.push(Some(word));
        };

        for (i, &ch) in chars.iter().enumerate() {
            if ch.is_alphanumeric() || is_decimal_dot(&current, &chars, i) {
                current.extend(ch.to_lowercase());
            } else {
                flush(&mut current, depth > 0, &mut asked, &mut out);
                match ch {
                    '(' | '[' | '{' => {
                        out.push(None);
                        depth += 1;
                    }
                    ')' | ']' | '}' => {
                        out.push(None);
                        depth = depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
        }
        flush(&mut current, depth > 0, &mut asked, &mut out);
        TitleWords(out)
    }

    /// Whether the title has this word.
    pub(crate) fn says(&self, word: &str) -> bool {
        self.0.iter().any(|known| known.as_deref() == Some(word))
    }

    /// Whether the title has these two words immediately adjacent with no gap.
    fn says_pair(&self, first: &str, second: &str) -> bool {
        self.0
            .windows(2)
            .any(|pair| pair[0].as_deref() == Some(first) && pair[1].as_deref() == Some(second))
    }
}

/// Quality facts inferred from a Usenet release's Newznab categories and
/// title words (excluding the requested artist and album names).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UsenetQuality {
    pub format: Option<&'static str>,
    pub other_format_only: bool,
    pub bitrate_kbps: Option<i32>,
    pub is_v0: bool,
    pub bit_depth: Option<i32>,
    pub sample_rate_hz: Option<i32>,
    pub hi_res_claimed: bool,
    pub tier: Option<QualityTier>,
    pub max_possible_tier: Option<QualityTier>,
}

impl UsenetQuality {
    /// Whether the title claims above-CD resolution (24-bit, hi-res, or > 48 kHz).
    pub(crate) fn is_above_cd(&self) -> bool {
        self.hi_res_claimed
            || self.bit_depth.is_some_and(|depth| depth > 16)
            || self.sample_rate_hz.is_some_and(|rate| rate > 48_000)
    }

    /// Whether the release carries lossless or hi-res/bit-depth/>48kHz claims
    /// that should be judged against FLAC entries in a quality recipe.
    pub(crate) fn is_flac_like(&self) -> bool {
        self.format == Some("flac")
            || self.hi_res_claimed
            || self.bit_depth.is_some()
            || self.sample_rate_hz.is_some_and(|rate| rate > 48_000)
    }
}

/// Audio quality tiers, best first.
///
/// A single linear axis,
/// lossless at the top, then codec-agnostic lossy bitrate bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QualityTier {
    /// Below 192kbps equivalent.
    Low,
    /// 192-255kbps band.
    Mp3_192,
    /// 256-319kbps band.
    Mp3_256,
    /// 320kbps+ band (V0 included).
    Mp3_320,
    /// FLAC/ALAC/WAV/APE/WavPack.
    Lossless,
}

impl QualityTier {
    /// Wire key (`quality_min`/`quality_max`/`quality_cutoff` values).
    pub fn key(self) -> &'static str {
        match self {
            QualityTier::Low => "low",
            QualityTier::Mp3_192 => "mp3_192",
            QualityTier::Mp3_256 => "mp3_256",
            QualityTier::Mp3_320 => "mp3_320",
            QualityTier::Lossless => "lossless",
        }
    }

    /// Parse a wire key. Unknown keys are the caller's bug; `None` lets
    /// the caller fall back to a default instead of panicking.
    pub fn parse(key: &str) -> Option<QualityTier> {
        match key.trim().to_ascii_lowercase().as_str() {
            "low" => Some(QualityTier::Low),
            "mp3_192" | "mp3-192" | "192" => Some(QualityTier::Mp3_192),
            "mp3_256" | "mp3-256" | "256" => Some(QualityTier::Mp3_256),
            "mp3_320" | "mp3-320" | "320" => Some(QualityTier::Mp3_320),
            "lossless" | "flac" => Some(QualityTier::Lossless),
            _ => None,
        }
    }

    /// Higher is better (low=0 .. lossless=4).
    pub fn rank(self) -> u8 {
        match self {
            QualityTier::Low => 0,
            QualityTier::Mp3_192 => 1,
            QualityTier::Mp3_256 => 2,
            QualityTier::Mp3_320 => 3,
            QualityTier::Lossless => 4,
        }
    }
}

/// Infer format, bitrate, bit depth, sample rate and tier bounds from a
/// Usenet release's Newznab categories and title (excluding requested names).
pub(crate) fn infer_usenet_quality(
    category_ids: &[i32],
    title: &str,
    names: &[&str],
) -> UsenetQuality {
    let said = TitleWords::new(title, names);
    infer_usenet_quality_from_words(category_ids, &said)
}

fn infer_usenet_quality_from_words(category_ids: &[i32], said: &TitleWords) -> UsenetQuality {
    let other_format_only = OTHER_FORMAT_WORDS.iter().any(|word| said.says(word))
        && !said.says("flac")
        && !said.says("mp3");
    let mut out = UsenetQuality {
        format: None,
        other_format_only,
        bitrate_kbps: None,
        is_v0: false,
        bit_depth: None,
        sample_rate_hz: None,
        hi_res_claimed: false,
        tier: None,
        max_possible_tier: None,
    };

    let lossless = category_ids.contains(&3040) || said.says("flac") || said.says("lossless");
    if lossless {
        out.format = Some("flac");
        out.tier = Some(QualityTier::Lossless);
        out.max_possible_tier = Some(QualityTier::Lossless);
    }

    out.hi_res_claimed = said.says("hires") || said.says_pair("hi", "res");

    if said.says("24bit")
        || said.says_pair("24", "bit")
        || said.says("24bits")
        || said.says_pair("24", "bits")
    {
        out.bit_depth = Some(24);
    } else if said.says("16bit")
        || said.says_pair("16", "bit")
        || said.says("16bits")
        || said.says_pair("16", "bits")
    {
        out.bit_depth = Some(16);
    }

    for &(rate, rate_khz, hz) in &SAMPLE_RATES {
        if said.says(rate_khz) || said.says_pair(rate, "khz") {
            out.sample_rate_hz = Some(hz);
            break;
        }
    }

    for &(rate, rate_khz, hz) in &SAMPLE_RATES {
        if said.says_pair("24", rate) || said.says_pair("24", rate_khz) {
            out.bit_depth = Some(24);
            out.sample_rate_hz = Some(out.sample_rate_hz.map_or(hz, |prev| prev.max(hz)));
            break;
        }
    }
    if out.bit_depth.is_none() {
        for &(rate, rate_khz, hz) in &CD_RATES {
            if said.says_pair("16", rate) || said.says_pair("16", rate_khz) {
                out.bit_depth = Some(16);
                out.sample_rate_hz.get_or_insert(hz);
                break;
            }
        }
    }

    if out.hi_res_claimed
        || out.bit_depth.is_some()
        || out.sample_rate_hz.is_some_and(|rate| rate > 48_000)
    {
        out.max_possible_tier = Some(QualityTier::Lossless);
    }

    if !lossless
        && !out.hi_res_claimed
        && out.bit_depth.is_none()
        && out.sample_rate_hz.is_none_or(|rate| rate <= 48_000)
    {
        let mp3_context = category_ids.contains(&3010)
            || said.says("mp3")
            || said.says("cbr")
            || said.says("vbr")
            || said.says("kbps");
        if said.says("320kbps")
            || said.says("cbr320")
            || said.says_pair("320", "kbps")
            || (mp3_context && said.says("320"))
        {
            out.format = Some("mp3");
            out.bitrate_kbps = Some(320);
            out.tier = Some(QualityTier::Mp3_320);
            out.max_possible_tier = Some(QualityTier::Mp3_320);
        } else if said.says("256kbps")
            || said.says("cbr256")
            || said.says_pair("256", "kbps")
            || (mp3_context && said.says("256"))
        {
            out.format = Some("mp3");
            out.bitrate_kbps = Some(256);
            out.tier = Some(QualityTier::Mp3_256);
            out.max_possible_tier = Some(QualityTier::Mp3_256);
        } else if said.says("v0") || said.says("vbr0") || said.says_pair("vbr", "0") {
            out.format = Some("mp3");
            out.bitrate_kbps = Some(245);
            out.is_v0 = true;
            out.tier = Some(QualityTier::Mp3_192);
            out.max_possible_tier = Some(QualityTier::Mp3_256);
        } else if said.says("192kbps")
            || said.says("cbr192")
            || said.says_pair("192", "kbps")
            || said.says("v2")
            || said.says("vbr2")
            || said.says_pair("vbr", "2")
            || (mp3_context && said.says("192"))
        {
            out.format = Some("mp3");
            out.bitrate_kbps = Some(192);
            out.tier = Some(QualityTier::Mp3_192);
            out.max_possible_tier = Some(QualityTier::Mp3_192);
        } else if said.says("128kbps")
            || said.says("cbr128")
            || said.says_pair("128", "kbps")
            || (mp3_context && said.says("128"))
        {
            out.format = Some("mp3");
            out.bitrate_kbps = Some(128);
            out.tier = Some(QualityTier::Low);
            out.max_possible_tier = Some(QualityTier::Low);
        } else if category_ids.contains(&3010) || said.says("mp3") {
            out.format = Some("mp3");
            out.max_possible_tier = Some(QualityTier::Mp3_320);
        }
    }

    if out.format.is_none()
        && out.max_possible_tier.is_none()
        && (said.says("ogg") || said.says("vorbis") || said.says("opus") || said.says("aac"))
    {
        out.max_possible_tier = Some(QualityTier::Mp3_320);
    }

    out
}

/// Highest quality tier a Usenet release could plausibly hold from its Newznab
/// categories and title words (excluding the requested artist and album names).
/// Returns `None` when neither categories nor title identify a format/tier.
pub(crate) fn max_possible_tier(
    category_ids: &[i32],
    title: &str,
    names: &[&str],
) -> Option<QualityTier> {
    infer_usenet_quality(category_ids, title, names).max_possible_tier
}

/// Accepted quality range plus the Usenet timeout/retention knobs.
///
/// Shipped defaults: `quality_min "mp3_320"`, `quality_max "lossless"`,
/// the default recipe, 30-minute stall / 2-hour queued watchdogs,
/// 30-minute minimum release age, unbounded retention/size.
#[derive(Debug, Clone)]
pub struct UsenetPolicy {
    /// Floor of the accepted contiguous tier band.
    pub quality_min: QualityTier,
    /// Ceiling of the accepted contiguous tier band.
    pub quality_max: QualityTier,
    /// The saved recipe: what automatic picks may take.
    pub quality_recipe: Vec<QualityRecipeEntry>,
    /// Stop upgrading once the worst held track reaches this tier.
    pub quality_cutoff: QualityTier,
    /// Per-indexer HTTP call budget.
    pub indexer_timeout: Duration,
    /// NZB fetch + SABnzbd add budget.
    pub enqueue_timeout: Duration,
    /// Queue/history poll budget.
    pub poll_timeout: Duration,
    /// Watchdog: an active transfer moving no bytes this long fails over.
    pub stall_timeout: Duration,
    /// Watchdog: a job queued (never active) this long fails over.
    pub queued_timeout: Duration,
    /// Reject a release older than this many days (0 = no limit). Past a
    /// provider's retention the articles are gone, so the grab would only
    /// partially download and fail.
    pub retention_days: u32,
    /// Hard upper bound on one album's total size in MB (0 = unbounded).
    pub max_size_mb: u64,
    /// Normalised terms whose appearance in a release title refuses it.
    pub ignored_terms: Vec<String>,
    /// Normalised terms that must all appear in a release title.
    pub required_terms: Vec<String>,
    /// Stored `DownloadPolicy` revision this policy was built from, when read
    /// from the live config store.
    pub policy_revision: Option<i64>,
}

impl Default for UsenetPolicy {
    fn default() -> Self {
        UsenetPolicy {
            quality_min: QualityTier::Mp3_320,
            quality_max: QualityTier::Mp3_320,
            quality_recipe: DownloadPolicy::default().quality_recipe,
            quality_cutoff: QualityTier::Lossless,
            indexer_timeout: Duration::from_secs(30),
            enqueue_timeout: Duration::from_secs(60),
            poll_timeout: Duration::from_secs(30),
            stall_timeout: Duration::from_secs(30 * 60),
            queued_timeout: Duration::from_secs(120 * 60),
            retention_days: 0,
            max_size_mb: 0,
            ignored_terms: Vec::new(),
            required_terms: Vec::new(),
            policy_revision: None,
        }
    }
}

impl UsenetPolicy {
    /// The shipped default band, `mp3_320..=lossless`. `Default` keeps
    /// min==max until real settings are bound, so the saved policy starts
    /// from this.
    pub fn v2_defaults() -> Self {
        UsenetPolicy {
            quality_max: QualityTier::Lossless,
            ..UsenetPolicy::default()
        }
    }

    /// Usenet policy bound from the download-policy section.
    pub(crate) fn from_saved(policy: &DownloadPolicy) -> Self {
        let mut out = UsenetPolicy::v2_defaults();
        if let Some(tier) = QualityTier::parse(&policy.quality_min) {
            out.quality_min = tier;
        }
        if let Some(tier) = QualityTier::parse(&policy.quality_max) {
            out.quality_max = tier;
        }
        if let Some(tier) = QualityTier::parse(&policy.quality_cutoff) {
            out.quality_cutoff = tier;
        }
        out.quality_recipe.clone_from(&policy.quality_recipe);
        out.retention_days = clamp_u32(policy.usenet_retention_days);
        out.max_size_mb = clamp_u64(policy.max_size_mb);
        out.ignored_terms = normalise_terms(&policy.ignored_terms);
        out.required_terms = normalise_terms(&policy.required_terms);
        out.stall_timeout =
            Duration::from_secs(clamp_u64(policy.download_stall_timeout_minutes).max(1) * 60);
        out.queued_timeout =
            Duration::from_secs(clamp_u64(policy.download_queued_timeout_minutes).max(1) * 60);
        out
    }

    /// Whether `tier` sits inside the accepted contiguous band.
    pub fn accepts_tier(&self, tier: QualityTier) -> bool {
        tier.rank() >= self.quality_min.rank() && tier.rank() <= self.quality_max.rank()
    }

    /// Whether a release's Newznab categories leave it inside the settings:
    /// lossless (3040) needs a band that reaches lossless and a FLAC entry,
    /// MP3 (3010) a band that reaches below it and an MP3 entry. Other
    /// categories, and none, say nothing.
    pub fn accepts_categories(&self, category_ids: &[i32]) -> bool {
        let lossless_out = category_ids.contains(&3040)
            && (self.quality_max != QualityTier::Lossless
                || !names_format(&self.quality_recipe, "flac"));
        let lossy_out = category_ids.contains(&3010)
            && (self.quality_min == QualityTier::Lossless
                || !names_format(&self.quality_recipe, "mp3"));
        !(lossless_out || lossy_out)
    }

    /// Whether a release's Newznab categories and title leave it inside the
    /// recipe and tier band. Refuses unsupported formats when neither FLAC nor
    /// MP3 is named, enforces FLAC depth/rate ceilings when lossless or hi-res
    /// is claimed, and checks MP3 bitrates against both the recipe and tier
    /// band. Words of `names` (the artist and title asked for) say nothing
    /// outside brackets.
    pub fn accepts_release(&self, category_ids: &[i32], title: &str, names: &[&str]) -> bool {
        if !self.accepts_categories(category_ids) {
            return false;
        }
        let said = TitleWords::new(title, names);
        let inferred = infer_usenet_quality_from_words(category_ids, &said);
        if inferred.other_format_only {
            return false;
        }
        if inferred.is_flac_like() {
            let depth = inferred.bit_depth.or(inferred.hi_res_claimed.then_some(24));
            return recipe_fit(
                &self.quality_recipe,
                "flac",
                None,
                depth,
                inferred.sample_rate_hz,
            ) != RecipeFit::Outside;
        }
        if inferred.format == Some("mp3") {
            if !names_format(&self.quality_recipe, "mp3") {
                return false;
            }
            if let Some(rate) = inferred.bitrate_kbps
                && recipe_fit(&self.quality_recipe, "mp3", Some(rate), None, None)
                    == RecipeFit::Outside
            {
                return false;
            }
            return inferred.tier.is_none_or(|tier| self.accepts_tier(tier));
        }
        true
    }

    /// Whether a release's title alone leaves it inside the recipe.
    pub fn accepts_title(&self, title: &str, names: &[&str]) -> bool {
        self.accepts_release(&[], title, names)
    }

    /// Position in `quality_recipe` that admits this release: `Step(step)` ->
    /// `step`, `Unshown` or unknown -> `quality_recipe.len()`, `Outside` ->
    /// `usize::MAX`.
    pub fn recipe_rank_for(&self, category_ids: &[i32], title: &str, names: &[&str]) -> usize {
        if !self.accepts_categories(category_ids) {
            return usize::MAX;
        }
        let said = TitleWords::new(title, names);
        let inferred = infer_usenet_quality_from_words(category_ids, &said);
        if inferred.other_format_only {
            return usize::MAX;
        }
        let fit = if inferred.is_flac_like() {
            let depth = inferred.bit_depth.or(inferred.hi_res_claimed.then_some(24));
            recipe_fit(
                &self.quality_recipe,
                "flac",
                None,
                depth,
                inferred.sample_rate_hz,
            )
        } else if inferred.format == Some("mp3") {
            if inferred.tier.is_some_and(|tier| !self.accepts_tier(tier)) {
                RecipeFit::Outside
            } else {
                recipe_fit(
                    &self.quality_recipe,
                    "mp3",
                    inferred.bitrate_kbps,
                    None,
                    None,
                )
            }
        } else {
            RecipeFit::Unshown
        };
        match fit {
            RecipeFit::Step(step) => step,
            RecipeFit::Unshown => self.quality_recipe.len(),
            RecipeFit::Outside => usize::MAX,
        }
    }

    /// Retention gate: `None` age is unknown, never rejected; otherwise the
    /// release must be younger than `retention_days` (0 disables the gate).
    pub fn within_retention(&self, usenet_date_unix: Option<f64>, now_unix: f64) -> bool {
        let Some(posted) = usenet_date_unix else {
            return true;
        };
        if self.retention_days == 0 {
            return true;
        }
        now_unix - posted <= f64::from(self.retention_days) * 86_400.0
    }

    /// Size gate: 0 disables; otherwise the album must fit `max_size_mb`.
    pub fn within_size_cap(&self, size_bytes: u64) -> bool {
        if self.max_size_mb == 0 {
            return true;
        }
        size_bytes <= self.max_size_mb.saturating_mul(1024 * 1024)
    }

    /// Whether `title` contains any configured ignored term (case-insensitive).
    pub fn has_ignored_term(&self, title: &str) -> bool {
        has_ignored_term(title, &self.ignored_terms)
    }

    /// Whether `title` is missing any configured required term (case-insensitive).
    pub fn missing_required_term(&self, title: &str) -> bool {
        missing_required_term(title, &self.required_terms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A word in a title is only evidence when it names a format, and never
    // when it is the album or artist asked for.
    #[test]
    fn a_title_refuses_only_what_it_says() {
        let default = UsenetPolicy::v2_defaults();
        let capped = UsenetPolicy {
            quality_recipe: serde_json::from_value(serde_json::json!([
                {"format": "flac", "quality": "cd"},
            ]))
            .expect("recipe"),
            ..UsenetPolicy::v2_defaults()
        };
        let album: &[&str] = &["Portishead", "Dummy"];
        let opus: &[&str] = &["Schiller", "Opus"];
        let rows: &[(&UsenetPolicy, &str, &[&str], bool)] = &[
            (&default, "Portishead - Dummy (1994) [OGG]", album, false),
            (&default, "Portishead-Dummy-WEB-2022-AAC", album, false),
            (&default, "Portishead - Dummy FLAC + OGG", album, true),
            (&default, "Portishead - Dummy (1994)", album, true),
            (&default, "Schiller - Opus (2013)", opus, true),
            (&default, "Schiller - Opus [OPUS]", album, false),
            (&default, "Enigma - Opus Dei Waves", album, false),
            (&default, "Artist - Wave of Mutilation", album, true),
            (&default, "Portishead - Dummy 24bit FLAC", album, true),
            (&capped, "Portishead - Dummy 24bit FLAC", album, false),
            (&capped, "Portishead - Dummy [24 bit]", album, false),
            (&capped, "Portishead - Dummy Hi-Res", album, false),
            (&capped, "Portishead - Dummy FLAC", album, true),
        ];
        for (policy, title, names, want) in rows {
            assert_eq!(policy.accepts_title(title, names), *want, "{title}");
        }
    }

    #[test]
    fn max_possible_tier_parses_lossless_mp3_and_unknown_releases() {
        let names: &[&str] = &["Portishead", "Dummy"];
        let rows: &[(&[i32], &str, Option<QualityTier>)] = &[
            (
                &[3040],
                "Portishead - Dummy (1994)",
                Some(QualityTier::Lossless),
            ),
            (
                &[3000],
                "Portishead - Dummy [FLAC 24-192]",
                Some(QualityTier::Lossless),
            ),
            (
                &[3000],
                "Portishead - Dummy [24 bit]",
                Some(QualityTier::Lossless),
            ),
            (
                &[3000],
                "Portishead - Dummy Lossless",
                Some(QualityTier::Lossless),
            ),
            (&[3010], "Portishead - Dummy", Some(QualityTier::Mp3_320)),
            (
                &[3000],
                "Portishead - Dummy [MP3]",
                Some(QualityTier::Mp3_320),
            ),
            (
                &[3000],
                "Portishead - Dummy [320kbps]",
                Some(QualityTier::Mp3_320),
            ),
            (
                &[3000],
                "Portishead - Dummy [CBR320]",
                Some(QualityTier::Mp3_320),
            ),
            (
                &[3010],
                "Portishead - Dummy (1994) 256",
                Some(QualityTier::Mp3_256),
            ),
            (
                &[3000],
                "Portishead - Dummy [V0]",
                Some(QualityTier::Mp3_256),
            ),
            (
                &[3000],
                "Portishead - Dummy [VBR0]",
                Some(QualityTier::Mp3_256),
            ),
            (
                &[3000],
                "Portishead - Dummy [V2]",
                Some(QualityTier::Mp3_192),
            ),
            (
                &[3010],
                "Portishead - Dummy 192",
                Some(QualityTier::Mp3_192),
            ),
            (
                &[3010],
                "Portishead - Dummy (1994) 128",
                Some(QualityTier::Low),
            ),
            (
                &[3000],
                "Portishead - Dummy [128kbps]",
                Some(QualityTier::Low),
            ),
            (
                &[3000],
                "Portishead - Dummy [OGG]",
                Some(QualityTier::Mp3_320),
            ),
            (
                &[3000],
                "Portishead - Dummy [OPUS]",
                Some(QualityTier::Mp3_320),
            ),
            (
                &[3000],
                "Portishead - Dummy [AAC]",
                Some(QualityTier::Mp3_320),
            ),
            (&[3000], "Portishead - Dummy (1994)", None),
        ];
        for (cats, title, want) in rows {
            assert_eq!(max_possible_tier(cats, title, names), *want, "{title}");
        }
        assert_eq!(
            max_possible_tier(&[3000], "Schiller - Opus (2013)", &["Schiller", "Opus"]),
            None
        );
    }

    #[test]
    fn usenet_policy_parses_decimal_khz_numeric_titles_v0_and_hires_ceilings() {
        let default = UsenetPolicy::v2_defaults();
        let album: &[&str] = &["Portishead", "Dummy"];

        // Decimal kHz parsing: 44.1kHz, 88.2kHz, 176.4kHz.
        assert_eq!(
            infer_usenet_quality(&[3000], "Portishead - Dummy [FLAC 44.1kHz]", album)
                .sample_rate_hz,
            Some(44_100)
        );
        assert_eq!(
            infer_usenet_quality(&[3000], "Portishead - Dummy [FLAC 88.2 kHz]", album)
                .sample_rate_hz,
            Some(88_200)
        );
        assert_eq!(
            infer_usenet_quality(&[3000], "Portishead - Dummy [FLAC 176.4kHz]", album)
                .sample_rate_hz,
            Some(176_400)
        );

        // 24/48 ceiling rejects 24-96 and 88.2kHz while accepting 24-48 and 44.1kHz.
        let cap_24_48 = UsenetPolicy {
            quality_recipe: serde_json::from_value(serde_json::json!([
                {"format": "flac", "quality": "24_48"},
            ]))
            .expect("recipe"),
            quality_min: QualityTier::Lossless,
            quality_max: QualityTier::Lossless,
            ..UsenetPolicy::v2_defaults()
        };
        assert!(!cap_24_48.accepts_release(&[3040], "Portishead - Dummy [FLAC 24-96]", album));
        assert!(!cap_24_48.accepts_release(&[3040], "Portishead - Dummy [FLAC 88.2kHz]", album));
        assert!(cap_24_48.accepts_release(&[3040], "Portishead - Dummy [FLAC 24-48]", album));
        assert!(cap_24_48.accepts_release(&[3040], "Portishead - Dummy [FLAC 44.1kHz]", album));

        // MP3 with CD sample rate parses as MP3, never FLAC.
        let mp3_320_44 =
            infer_usenet_quality(&[3000], "Portishead - Dummy [MP3 320kbps 44.1kHz]", album);
        assert_eq!(mp3_320_44.format, Some("mp3"));
        assert_eq!(mp3_320_44.bitrate_kbps, Some(320));
        assert_eq!(mp3_320_44.sample_rate_hz, Some(44_100));
        assert_eq!(mp3_320_44.max_possible_tier, Some(QualityTier::Mp3_320));

        let mp3_128_48 =
            infer_usenet_quality(&[3000], "Portishead - Dummy [MP3 128kbps 48kHz]", album);
        assert_eq!(mp3_128_48.format, Some("mp3"));
        assert_eq!(mp3_128_48.bitrate_kbps, Some(128));
        assert_eq!(mp3_128_48.max_possible_tier, Some(QualityTier::Low));

        let mp3_only = UsenetPolicy {
            quality_recipe: serde_json::from_value(serde_json::json!([
                {"format": "mp3", "quality": "custom", "min_bitrate_kbps": 320},
            ]))
            .expect("recipe"),
            quality_min: QualityTier::Mp3_320,
            quality_max: QualityTier::Mp3_320,
            ..UsenetPolicy::v2_defaults()
        };
        let flac_only_cd = UsenetPolicy {
            quality_recipe: serde_json::from_value(serde_json::json!([
                {"format": "flac", "quality": "cd"},
            ]))
            .expect("recipe"),
            quality_min: QualityTier::Lossless,
            quality_max: QualityTier::Lossless,
            ..UsenetPolicy::v2_defaults()
        };
        assert!(mp3_only.accepts_release(
            &[3000],
            "Portishead - Dummy [MP3 320kbps 44.1kHz]",
            album
        ));
        assert!(!flac_only_cd.accepts_release(
            &[3000],
            "Portishead - Dummy [MP3 320kbps 44.1kHz]",
            album
        ));
        assert!(!flac_only_cd.accepts_release(
            &[3000],
            "Portishead - Dummy [MP3 128kbps 44.1kHz]",
            album
        ));
        assert!(
            max_possible_tier(&[3000], "Portishead - Dummy [MP3 128kbps 44.1kHz]", album)
                .is_some_and(|tier| tier <= QualityTier::Mp3_320)
        );

        // Per-token outside-brackets masking & gap preservation.
        assert!(default.accepts_release(
            &[3000],
            "Schiller - Opus (2013)",
            &["Schiller", "Opus (Deluxe Edition)"],
        ));
        assert!(
            !default.accepts_release(&[3000], "Schiller - Opus [OPUS]", &["Schiller", "Opus"],)
        );
        let niki = infer_usenet_quality(&[3000], "NIKI - 24 [FLAC 24-96]", &["NIKI", "24"]);
        assert_eq!(niki.format, Some("flac"));
        assert_eq!(niki.bit_depth, Some(24));
        assert_eq!(niki.sample_rate_hz, Some(96_000));
        let niki_scene = infer_usenet_quality(&[3000], "NIKI - 24 - 24-96 FLAC", &["NIKI", "24"]);
        assert_eq!(niki_scene.bit_depth, Some(24));
        assert_eq!(niki_scene.sample_rate_hz, Some(96_000));
        let gap = infer_usenet_quality(&[3000], "24 Dummy 96", album);
        assert_eq!(gap.bit_depth, None);
        assert_eq!(gap.sample_rate_hz, None);

        // Category 3010 + bare bitrate caught by accepts_release.
        assert!(!default.accepts_release(&[3010], "Portishead - Dummy (1994) 128", album));

        // 24-bit and Hi-Res without the FLAC word still trigger FLAC recipe_fit.
        assert!(!flac_only_cd.accepts_release(&[3000], "Portishead - Dummy [24 bit]", album));
        assert!(!flac_only_cd.accepts_release(&[3000], "Portishead - Dummy Hi-Res", album));

        // V0/VBR0 maps to 245 kbps (rejected under default mp3_320..=lossless,
        // accepted when recipe allows MP3 192..=255).
        let v0 = infer_usenet_quality(&[3000], "Portishead - Dummy [MP3 V0]", album);
        assert_eq!(v0.format, Some("mp3"));
        assert_eq!(v0.bitrate_kbps, Some(245));
        assert!(v0.is_v0);
        assert_eq!(v0.tier, Some(QualityTier::Mp3_192));
        assert_eq!(v0.max_possible_tier, Some(QualityTier::Mp3_256));
        assert!(!default.accepts_release(&[3000], "Portishead - Dummy [MP3 V0]", album));
        assert!(!default.accepts_release(&[3000], "Portishead - Dummy [VBR0]", album));
        let allows_v0 = UsenetPolicy {
            quality_recipe: serde_json::from_value(serde_json::json!([
                {"format": "flac", "quality": "hi_res"},
                {"format": "mp3", "quality": "custom", "min_bitrate_kbps": 192, "max_bitrate_kbps": 255},
            ]))
            .expect("recipe"),
            quality_min: QualityTier::Mp3_192,
            quality_max: QualityTier::Lossless,
            ..UsenetPolicy::v2_defaults()
        };
        assert!(allows_v0.accepts_release(&[3000], "Portishead - Dummy [MP3 V0]", album));

        // [FLAC 24-192] is never misread as MP3 192.
        let flac_24_192 = infer_usenet_quality(&[3000], "Portishead - Dummy [FLAC 24-192]", album);
        assert_eq!(flac_24_192.format, Some("flac"));
        assert_eq!(flac_24_192.bitrate_kbps, None);
        assert_eq!(flac_24_192.bit_depth, Some(24));
        assert_eq!(flac_24_192.sample_rate_hz, Some(192_000));
        assert_eq!(flac_24_192.tier, Some(QualityTier::Lossless));

        // Dotted scene names keep year/bit-depth tokens separate from quality tags
        // while still preserving decimal sample rates.
        let dotted_24_96 = infer_usenet_quality(&[3040], "Portishead.Dummy.1994.24-96.FLAC", album);
        assert_eq!(dotted_24_96.bit_depth, Some(24));
        assert_eq!(dotted_24_96.sample_rate_hz, Some(96_000));
        assert!(!cap_24_48.accepts_release(&[3040], "Portishead.Dummy.1994.24-96.FLAC", album));
        assert!(!flac_only_cd.accepts_release(&[3040], "Portishead.Dummy.1994.24bit.FLAC", album));
        assert!(!cap_24_48.accepts_release(&[3040], "Portishead.Dummy.1994.96kHz.FLAC", album));
        assert!(!default.accepts_release(&[3010], "Portishead.Dummy.1994.128kbps.MP3", album));
        assert!(!default.accepts_release(&[3010], "Portishead.Dummy.1994.128.MP3", album));
        let dotted_pair = infer_usenet_quality(&[3040], "Portishead.Dummy.FLAC.24.96", album);
        assert_eq!(dotted_pair.bit_depth, Some(24));
        assert_eq!(dotted_pair.sample_rate_hz, Some(96_000));
        let dotted_dec = infer_usenet_quality(&[3040], "Portishead.Dummy.1994.44.1kHz.FLAC", album);
        assert_eq!(dotted_dec.sample_rate_hz, Some(44_100));

        // recipe_rank_for agrees with accepts_release on category and tier-band checks.
        assert_eq!(
            flac_only_cd.recipe_rank_for(&[3040, 3010], "Portishead - Dummy [FLAC]", album),
            usize::MAX
        );
    }

    #[test]
    fn usenet_policy_normalises_terms_and_guards_max_size_mb_overflow() {
        let saved = DownloadPolicy {
            max_size_mb: 500,
            ignored_terms: vec!["  Vinyl  ".to_owned(), " ".to_owned()],
            required_terms: vec!["  WEB ".to_owned(), String::new()],
            ..DownloadPolicy::default()
        };
        let policy = UsenetPolicy::from_saved(&saved);
        assert_eq!(policy.max_size_mb, 500);
        assert_eq!(policy.ignored_terms, vec!["vinyl"]);
        assert_eq!(policy.required_terms, vec!["web"]);
        assert!(policy.has_ignored_term("Artist - Album [VINYL] [WEB]"));
        assert!(!policy.has_ignored_term("Artist - Album [WEB]"));
        assert!(!policy.missing_required_term("Artist - Album [web]"));
        assert!(policy.missing_required_term("Artist - Album [CD]"));
        assert!(policy.within_size_cap(500 * 1024 * 1024));
        assert!(!policy.within_size_cap(500 * 1024 * 1024 + 1));

        // Huge max_size_mb values saturate instead of overflowing.
        let huge = UsenetPolicy {
            max_size_mb: u64::MAX,
            ..UsenetPolicy::v2_defaults()
        };
        assert!(huge.within_size_cap(u64::MAX));
        let half_huge = UsenetPolicy {
            max_size_mb: u64::MAX / 2,
            ..UsenetPolicy::v2_defaults()
        };
        assert!(half_huge.within_size_cap(1_000_000_000));
    }
}

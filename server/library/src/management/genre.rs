//! Genre projection for the managed genre field, with loose punctuation
//! folding, 1-to-many ordered mapping rules, opt-in MusicBrainz parent
//! hierarchy rollup, display casing, and preview evaluation.
//!
//! Candidates come from the profile's sources in order: MusicBrainz
//! (the release's, its release group's and its recordings' genres, as
//! the release document carries them), ListenBrainz (fetched
//! per album before planning, see `enrich`), and the file's own genres.
//! Each candidate is folded (NFC, trimmed, whitespace collapsed, case
//! folded), resolved through user rules (with loose punctuation/spacing
//! fallback and bounded chained expansion), optional vocabulary
//! canonicalization and parent-hierarchy rollup, filtered by the allow
//! and deny lists, given its display spelling, and deduplicated. A source
//! that could not be asked is *deferred*: when that leaves only local
//! answers (MusicBrainz or ExistingLocal) or nothing and the file has
//! genres, the file's genres are kept rather than replaced by a partial
//! answer.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization as _;
use utoipa::ToSchema;

use crate::matching::Release;
use droppedneedle_kernel::runtime_config::sections::{
    GenreCasing, GenreManagementSettings, GenreMode, GenreSource,
};

/// The MusicBrainz genre vocabulary: canonical spellings, orthographic
/// aliases, and an acyclic parent hierarchy for opt-in subgenre collapsing.
const VOCABULARY: &str = include_str!("assets/genres.json");

/// Hard bound on visited nodes per input genre during chained user alias
/// expansion (prevents exponential DAG blowup).
const MAX_ALIAS_EXPANSION_VISITS: usize = 64;

/// Hard bound on parent-hierarchy hops per genre.
const MAX_PARENT_HOPS: usize = 16;

/// A genre a source suggests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub count: Option<i64>,
    /// ListenBrainz marks curated genres; everything else is a free tag.
    pub curated: bool,
}

/// What one remote genre source answered for an album.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SourceGenres {
    /// It could not be asked now (an outage, a rate limit): deferred.
    #[default]
    Unanswered,
    /// The admin switched it off, or it has no usable key: not a source.
    Off,
    Answered(Vec<Candidate>),
}

/// What the remote sources answered for an album.
#[derive(Debug, Clone, Default)]
pub struct RemoteGenres {
    pub listenbrainz: SourceGenres,
}

/// The genres to write and how they were reached.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Projection {
    pub genres: Vec<String>,
    /// Sources that could not be asked.
    pub deferred: Vec<&'static str>,
    /// The file's own genres were kept.
    pub preserved_existing: bool,
}

/// Classification of one genre after evaluating a profile's genre rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenrePreviewStatus {
    /// Transformed or standardized by a rule, loose match, hierarchy, or vocabulary.
    Mapped,
    /// Kept as-is with no rule change.
    Unmapped,
    /// Dropped by denylist or allowlist.
    Blocked,
}

/// Which mechanism produced a genre's preview outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GenreMatchSource {
    /// Matched an explicit user alias rule.
    Rule,
    /// Matched via punctuation/spacing/diacritic-insensitive folding.
    LooseMatch,
    /// Rolled up via the built-in MusicBrainz parent hierarchy.
    BuiltInHierarchy,
    /// Matched the MusicBrainz canonical vocabulary or spelling.
    Canonical,
    /// Removed by the profile's denylist.
    Denylist,
    /// Excluded because it is not in the profile's non-empty allowlist.
    Allowlist,
    /// Passed through unchanged.
    Unchanged,
}

/// Evaluation result for a single input genre label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenrePreviewItem {
    pub input: String,
    pub outputs: Vec<String>,
    pub status: GenrePreviewStatus,
    pub source: GenreMatchSource,
}

/// Evaluation result for a list of genres under draft or saved rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreListPreview {
    pub items: Vec<GenrePreviewItem>,
    pub output_genres: Vec<String>,
    pub excluded_by_limit: Vec<String>,
    pub maximum_count: i64,
}

struct Vocabulary {
    display: HashMap<String, String>,
    aliases: HashMap<String, String>,
    parents: HashMap<String, String>,
    /// Unambiguous `fold_loose` key -> canonical folded key.
    loose_display: HashMap<String, String>,
    /// Unambiguous `fold_compact` key -> canonical folded key.
    compact_display: HashMap<String, String>,
}

fn insert_unambiguous(
    map: &mut HashMap<String, String>,
    ambiguous: &mut HashSet<String>,
    key: String,
    target: String,
) {
    if ambiguous.contains(&key) {
        return;
    }
    match map.get(&key) {
        Some(existing) if existing != &target => {
            map.remove(&key);
            ambiguous.insert(key);
        }
        Some(_) => {}
        None => {
            map.insert(key, target);
        }
    }
}

fn vocabulary() -> &'static Vocabulary {
    static VOCAB: OnceLock<Vocabulary> = OnceLock::new();
    VOCAB.get_or_init(|| {
        let parsed: serde_json::Value = serde_json::from_str(VOCABULARY).unwrap_or_default();
        let display: HashMap<String, String> = parsed["genres"]
            .as_array()
            .map(|genres| {
                genres
                    .iter()
                    .filter_map(|value| value.as_str())
                    .filter(|value| !fold(value).is_empty())
                    .map(|value| (fold(value), value.nfc().collect::<String>()))
                    .collect()
            })
            .unwrap_or_default();
        let pairs = |key: &str| -> HashMap<String, String> {
            parsed[key]
                .as_object()
                .map(|map| {
                    map.iter()
                        .filter_map(|(from, to)| {
                            let from = fold(from);
                            let to = fold(to.as_str()?);
                            (!from.is_empty() && !to.is_empty()).then_some((from, to))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let aliases = pairs("aliases");
        let parents = pairs("parents");

        let mut loose_display = HashMap::new();
        let mut loose_ambiguous = HashSet::new();
        let mut compact_display = HashMap::new();
        let mut compact_ambiguous = HashSet::new();

        for canonical_folded in display.keys() {
            if let Some(loose) = fold_loose(canonical_folded) {
                insert_unambiguous(
                    &mut loose_display,
                    &mut loose_ambiguous,
                    loose,
                    canonical_folded.clone(),
                );
            }
            if let Some(compact) = fold_compact(canonical_folded) {
                insert_unambiguous(
                    &mut compact_display,
                    &mut compact_ambiguous,
                    compact,
                    canonical_folded.clone(),
                );
            }
        }
        for (alias_folded, target_folded) in &aliases {
            if let Some(loose) = fold_loose(alias_folded)
                && !loose_display.contains_key(&loose)
            {
                insert_unambiguous(
                    &mut loose_display,
                    &mut loose_ambiguous,
                    loose,
                    target_folded.clone(),
                );
            }
            if let Some(compact) = fold_compact(alias_folded)
                && !compact_display.contains_key(&compact)
            {
                insert_unambiguous(
                    &mut compact_display,
                    &mut compact_ambiguous,
                    compact,
                    target_folded.clone(),
                );
            }
        }

        Vocabulary {
            display,
            aliases,
            parents,
            loose_display,
            compact_display,
        }
    })
}

/// Fold a genre for exact comparison: NFC, trimmed, whitespace collapsed,
/// case folded.
pub fn fold(value: &str) -> String {
    let normalized: String = value.nfc().collect();
    let collapsed = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    caseless::default_case_fold_str(&collapsed)
}

/// Loose fold: NFKD, strip combining marks, replace `-/_'.` with spaces,
/// collapse whitespace, and casefold. Returns `None` if empty.
pub fn fold_loose(value: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(value.len());
    for ch in value.nfkd() {
        if unicode_normalization::char::is_combining_mark(ch) {
            continue;
        }
        match ch {
            '-' | '/' | '_' | '\'' | '\u{2019}' | '.' => cleaned.push(' '),
            other => cleaned.push(other),
        }
    }
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let folded = caseless::default_case_fold_str(&collapsed);
    (!folded.is_empty()).then_some(folded)
}

/// Compact fold: [`fold_loose`] with spaces removed. Returns `None` if empty.
pub fn fold_compact(value: &str) -> Option<String> {
    let loose = fold_loose(value)?;
    let compact: String = loose.chars().filter(|ch| !ch.is_whitespace()).collect();
    (!compact.is_empty()).then_some(compact)
}

/// Collapse whitespace and normalize to NFC while preserving original casing.
fn clean_display(value: &str) -> String {
    value
        .nfc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Music-aware Title Case: preserves common acronyms (`R&B`, `EDM`, `IDM`,
/// `UK`, `US`, `AOR`, `EBM`, `MPB`, `ASMR`, `OST`, `DJ`, `MC`, etc.),
/// hyphenated segments (`Pop-Rock`, `Lo-Fi`, `K-Pop`, `Post-Punk`), and
/// lowercase connectors (`and`, `of`, `in`, `'n'`) in non-edge positions.
pub fn title_case(value: &str) -> String {
    let cleaned = clean_display(value);
    if cleaned.is_empty() {
        return cleaned;
    }
    let words: Vec<&str> = cleaned.split(' ').collect();
    let total = words.len();
    words
        .into_iter()
        .enumerate()
        .map(|(idx, word)| title_case_word(word, idx == 0, idx + 1 == total))
        .collect::<Vec<_>>()
        .join(" ")
}

fn known_acronym(lower: &str) -> Option<&'static str> {
    match lower {
        "r&b" => Some("R&B"),
        "edm" => Some("EDM"),
        "idm" => Some("IDM"),
        "uk" => Some("UK"),
        "us" => Some("US"),
        "usa" => Some("USA"),
        "aor" => Some("AOR"),
        "ebm" => Some("EBM"),
        "mpb" => Some("MPB"),
        "asmr" => Some("ASMR"),
        "ost" => Some("OST"),
        "dj" => Some("DJ"),
        "mc" => Some("MC"),
        "nwobhm" => Some("NWOBHM"),
        "hi-nrg" => Some("Hi-NRG"),
        "nrg" => Some("NRG"),
        "d&b" => Some("D&B"),
        "dnb" => Some("DnB"),
        "ukg" => Some("UKG"),
        "r'n'b" => Some("R'n'B"),
        "k-pop" => Some("K-Pop"),
        "j-pop" => Some("J-Pop"),
        "c-pop" => Some("C-Pop"),
        "j-rock" => Some("J-Rock"),
        "lo-fi" => Some("Lo-Fi"),
        "g-funk" => Some("G-Funk"),
        "p-funk" => Some("P-Funk"),
        "oi!" => Some("Oi!"),
        _ => None,
    }
}

fn is_minor_connector(lower: &str) -> bool {
    matches!(
        lower,
        "and" | "of" | "in" | "on" | "the" | "to" | "for" | "by" | "'n'" | "n'" | "'n"
    )
}

fn title_case_segment(segment: &str) -> String {
    let lower = segment.to_lowercase();
    if let Some(special) = known_acronym(&lower) {
        return special.to_owned();
    }
    let mut out = String::with_capacity(segment.len());
    let mut capitalized = false;
    for ch in lower.chars() {
        if !capitalized && ch.is_alphabetic() {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            capitalized = true;
        } else {
            out.push(ch);
        }
    }
    out
}

fn title_case_word(word: &str, is_first: bool, is_last: bool) -> String {
    let lower = word.to_lowercase();
    if let Some(special) = known_acronym(&lower) {
        return special.to_owned();
    }
    if !is_first && !is_last && is_minor_connector(&lower) {
        return lower;
    }
    if word.contains('-') || word.contains('/') {
        let mut out = String::with_capacity(word.len());
        let mut start = 0;
        for (idx, ch) in word.char_indices() {
            if ch == '-' || ch == '/' {
                if idx > start {
                    out.push_str(&title_case_segment(&word[start..idx]));
                }
                out.push(ch);
                start = idx + ch.len_utf8();
            }
        }
        if start < word.len() {
            out.push_str(&title_case_segment(&word[start..]));
        }
        return out;
    }
    title_case_segment(word)
}

/// Pre-indexed representation of a profile's genre rules for fast repeated
/// evaluation across tracks and catalog rows.
pub(crate) struct CompiledGenreRules {
    exact_aliases: HashMap<String, Vec<String>>,
    loose_aliases: HashMap<String, (String, Vec<String>)>,
    compact_aliases: HashMap<String, (String, Vec<String>)>,
    alias_target_spelling: HashMap<String, String>,
    allowlist: HashSet<String>,
    denylist: HashSet<String>,
    preferred_casing: HashMap<String, String>,
    canonicalize: bool,
    collapse_subgenres: bool,
    casing: GenreCasing,
    cap: usize,
}

/// Lazily computes loose and compact folds at most once per input string.
struct LazyFolds<'a> {
    raw: &'a str,
    loose: Option<Option<String>>,
    compact: Option<Option<String>>,
}

impl<'a> LazyFolds<'a> {
    fn new(raw: &'a str) -> Self {
        Self {
            raw,
            loose: None,
            compact: None,
        }
    }

    fn loose(&mut self) -> Option<&str> {
        self.loose
            .get_or_insert_with(|| fold_loose(self.raw))
            .as_deref()
    }

    fn compact(&mut self) -> Option<&str> {
        if self.compact.is_none() {
            let compact = self.loose().and_then(|loose| {
                let compact: String = loose.chars().filter(|ch| !ch.is_whitespace()).collect();
                (!compact.is_empty()).then_some(compact)
            });
            self.compact = Some(compact);
        }
        self.compact.as_ref().and_then(Option::as_deref)
    }
}

impl CompiledGenreRules {
    pub(crate) fn compile(settings: &GenreManagementSettings) -> Self {
        let mut exact_aliases: HashMap<String, Vec<String>> =
            HashMap::with_capacity(settings.aliases.len());
        let mut loose_aliases: HashMap<String, (String, Vec<String>)> = HashMap::new();
        let mut loose_ambiguous: HashSet<String> = HashSet::new();
        let mut compact_aliases: HashMap<String, (String, Vec<String>)> = HashMap::new();
        let mut compact_ambiguous: HashSet<String> = HashSet::new();
        let mut alias_target_spelling: HashMap<String, String> = HashMap::new();

        for alias in &settings.aliases {
            let source_folded = fold(&alias.source);
            let targets: Vec<String> = alias
                .resolved_targets()
                .into_iter()
                .map(clean_display)
                .filter(|value| !fold(value).is_empty())
                .collect();
            if source_folded.is_empty() || targets.is_empty() {
                continue;
            }
            if exact_aliases.contains_key(&source_folded) {
                continue;
            }
            for target in &targets {
                let target_folded = fold(target);
                alias_target_spelling
                    .entry(target_folded)
                    .or_insert_with(|| target.clone());
            }
            if let Some(loose) = fold_loose(&alias.source)
                && !loose_ambiguous.contains(&loose)
            {
                match loose_aliases.get(&loose) {
                    Some((existing_source, _)) if existing_source != &source_folded => {
                        loose_aliases.remove(&loose);
                        loose_ambiguous.insert(loose);
                    }
                    Some(_) => {}
                    None => {
                        loose_aliases.insert(loose, (source_folded.clone(), targets.clone()));
                    }
                }
            }
            if let Some(compact) = fold_compact(&alias.source)
                && !compact_ambiguous.contains(&compact)
            {
                match compact_aliases.get(&compact) {
                    Some((existing_source, _)) if existing_source != &source_folded => {
                        compact_aliases.remove(&compact);
                        compact_ambiguous.insert(compact);
                    }
                    Some(_) => {}
                    None => {
                        compact_aliases.insert(compact, (source_folded.clone(), targets.clone()));
                    }
                }
            }
            exact_aliases.insert(source_folded, targets);
        }

        let allowlist = settings
            .allowlist
            .iter()
            .map(|value| fold(value))
            .filter(|value| !value.is_empty())
            .collect();
        let denylist = settings
            .denylist
            .iter()
            .map(|value| fold(value))
            .filter(|value| !value.is_empty())
            .collect();
        let preferred_casing = settings
            .preferred_casing
            .iter()
            .filter_map(|value| {
                let cleaned = clean_display(value);
                let key = fold(&cleaned);
                (!key.is_empty()).then_some((key, cleaned))
            })
            .collect();

        Self {
            exact_aliases,
            loose_aliases,
            compact_aliases,
            alias_target_spelling,
            allowlist,
            denylist,
            preferred_casing,
            canonicalize: settings.canonicalize,
            collapse_subgenres: settings.collapse_subgenres,
            casing: settings.casing,
            cap: usize::try_from(settings.maximum_count.max(1)).unwrap_or(1),
        }
    }

    fn lookup_user_alias<'a>(
        &'a self,
        folded: &str,
        folds: &mut LazyFolds<'_>,
    ) -> Option<(String, &'a [String], bool)> {
        if let Some(targets) = self.exact_aliases.get(folded) {
            return Some((folded.to_owned(), targets.as_slice(), false));
        }
        if self.canonicalize || !self.exact_aliases.is_empty() {
            if let Some(loose) = folds.loose()
                && let Some((src, targets)) = self.loose_aliases.get(loose)
            {
                return Some((src.clone(), targets.as_slice(), true));
            }
            if let Some(compact) = folds.compact()
                && let Some((src, targets)) = self.compact_aliases.get(compact)
            {
                return Some((src.clone(), targets.as_slice(), true));
            }
        }
        None
    }

    fn format_display(
        &self,
        folded: &str,
        preferred_target_spelling: Option<&str>,
        original_input: &str,
        folded_input: &str,
        rolled_up: bool,
    ) -> String {
        let vocab = vocabulary();
        if let Some(cased) = self.preferred_casing.get(folded) {
            return cased.clone();
        }
        match self.casing {
            GenreCasing::Vocabulary => vocab
                .display
                .get(folded)
                .cloned()
                .or_else(|| preferred_target_spelling.map(str::to_owned))
                .or_else(|| self.alias_target_spelling.get(folded).cloned())
                .unwrap_or_else(|| clean_display(original_input)),
            GenreCasing::TitleCase => preferred_target_spelling
                .map(str::to_owned)
                .or_else(|| self.alias_target_spelling.get(folded).cloned())
                .unwrap_or_else(|| {
                    let base = vocab
                        .display
                        .get(folded)
                        .map(String::as_str)
                        .unwrap_or(original_input);
                    title_case(base)
                }),
            GenreCasing::PreserveInput => preferred_target_spelling
                .map(str::to_owned)
                .or_else(|| self.alias_target_spelling.get(folded).cloned())
                .unwrap_or_else(|| {
                    if rolled_up || folded != folded_input {
                        vocab
                            .display
                            .get(folded)
                            .cloned()
                            .unwrap_or_else(|| clean_display(original_input))
                    } else {
                        clean_display(original_input)
                    }
                }),
        }
    }
}

struct ResolvedCandidate {
    outputs: Vec<(String, String)>,
    source: GenreMatchSource,
    blocked_by_deny: bool,
    blocked_by_allow: bool,
    matched_user_alias: bool,
}

/// Resolve a single candidate genre through user aliases (including 1-to-many
/// ordered targets and cycle/cap-bounded chaining), vocabulary canonicalization,
/// opt-in hierarchy rollup, allow/deny filtering, and display casing.
fn resolve_candidate(
    name: &str,
    rules: &CompiledGenreRules,
    require_canonical: bool,
) -> ResolvedCandidate {
    let vocab = vocabulary();
    let folded_in = fold(name);
    if folded_in.is_empty() {
        return ResolvedCandidate {
            outputs: Vec::new(),
            source: GenreMatchSource::Unchanged,
            blocked_by_deny: false,
            blocked_by_allow: false,
            matched_user_alias: false,
        };
    }

    let mut raw_outputs: Vec<(String, Option<String>, bool)> = Vec::new();
    let mut source = GenreMatchSource::Unchanged;
    let mut matched_user_alias = false;
    let mut input_folds = LazyFolds::new(name);

    if let Some((root_source, root_targets, was_loose)) =
        rules.lookup_user_alias(&folded_in, &mut input_folds)
    {
        matched_user_alias = true;
        source = if was_loose {
            GenreMatchSource::LooseMatch
        } else {
            GenreMatchSource::Rule
        };

        // Depth-first expansion preserving declared target order, bounded to
        // MAX_ALIAS_EXPANSION_VISITS total visited nodes per input genre.
        let mut visits = 1usize;
        let mut active_chain: HashSet<String> = HashSet::new();
        active_chain.insert(root_source.clone());
        let mut emitted: HashSet<String> = HashSet::new();

        // Stack holds `(current_rule_source, target_index, targets_slice)` frames.
        struct Frame<'a> {
            rule_source: String,
            targets: &'a [String],
            index: usize,
        }

        let mut stack: Vec<Frame<'_>> = vec![Frame {
            rule_source: root_source,
            targets: root_targets,
            index: 0,
        }];

        while let Some(frame) = stack.last_mut() {
            if frame.index >= frame.targets.len() {
                if let Some(popped) = stack.pop() {
                    active_chain.remove(&popped.rule_source);
                }
                continue;
            }
            let target = &frame.targets[frame.index];
            frame.index += 1;

            let target_folded = fold(target);
            if target_folded.is_empty() {
                continue;
            }

            // Direct self-retention (e.g. `Pop Rock -> ["Rock", "Pop Rock"]`):
            // emit as a terminal leaf without re-expanding.
            if target_folded == frame.rule_source {
                if emitted.insert(target_folded.clone()) {
                    raw_outputs.push((target_folded, Some(target.clone()), false));
                }
                continue;
            }

            // Back-edge into an ancestor on the current chain: skip to break cycles.
            if active_chain.contains(&target_folded) {
                continue;
            }

            // Follow chained user alias if within visit budget.
            let mut target_folds = LazyFolds::new(target);
            if visits < MAX_ALIAS_EXPANSION_VISITS
                && let Some((next_source, next_targets, _)) =
                    rules.lookup_user_alias(&target_folded, &mut target_folds)
            {
                if next_source == frame.rule_source {
                    // Loose/compact self-retention (e.g. `Pop-Rock -> ["Rock", "Pop Rock"]`
                    // or `hip-hop -> Hip Hop`): fall through and emit as a terminal leaf.
                } else if active_chain.contains(&next_source) {
                    continue;
                } else {
                    visits += 1;
                    active_chain.insert(next_source.clone());
                    stack.push(Frame {
                        rule_source: next_source,
                        targets: next_targets,
                        index: 0,
                    });
                    continue;
                }
            }

            // Terminal leaf from user rule: optionally canonicalize via vocabulary
            // while keeping the user's explicit target spelling as fallback.
            let final_folded = if rules.canonicalize {
                vocab
                    .aliases
                    .get(&target_folded)
                    .cloned()
                    .unwrap_or(target_folded)
            } else {
                target_folded
            };
            if emitted.insert(final_folded.clone()) {
                raw_outputs.push((final_folded, Some(target.clone()), false));
            }
        }
    } else {
        // Not matched by a user alias: check vocabulary canonicalization.
        let mut current = folded_in.clone();
        if rules.canonicalize {
            if let Some(canonical) = vocab.aliases.get(&current) {
                current = canonical.clone();
                source = GenreMatchSource::Canonical;
            } else if vocab.display.contains_key(&current) {
                source = GenreMatchSource::Canonical;
            } else if let Some(loose) = input_folds.loose()
                && let Some(canonical) = vocab.loose_display.get(loose)
            {
                current = canonical.clone();
                source = GenreMatchSource::LooseMatch;
            } else if let Some(compact) = input_folds.compact()
                && let Some(canonical) = vocab.compact_display.get(compact)
            {
                current = canonical.clone();
                source = GenreMatchSource::LooseMatch;
            }
        }

        // Opt-in MusicBrainz parent hierarchy rollup.
        let mut rolled_up = false;
        if rules.collapse_subgenres {
            // Even when `canonicalize == false`, look up the vocabulary key
            // solely to walk `vocab.parents`.
            let lookup_key = if vocab.parents.contains_key(&current) {
                Some(current.clone())
            } else if let Some(alias_target) = vocab.aliases.get(&current) {
                Some(alias_target.clone())
            } else if let Some(loose) = input_folds.loose()
                && let Some(canon) = vocab.loose_display.get(loose)
            {
                Some(canon.clone())
            } else if let Some(compact) = input_folds.compact()
                && let Some(canon) = vocab.compact_display.get(compact)
            {
                Some(canon.clone())
            } else {
                None
            };

            if let Some(mut walker) = lookup_key {
                let mut seen_parents = HashSet::new();
                seen_parents.insert(walker.clone());
                let mut hops = 0usize;
                let has_allowlist = !rules.allowlist.is_empty();

                if !has_allowlist || !rules.allowlist.contains(&walker) {
                    let mut rolled_target = walker.clone();
                    while hops < MAX_PARENT_HOPS {
                        let Some(parent) = vocab.parents.get(&walker) else {
                            break;
                        };
                        if !seen_parents.insert(parent.clone()) {
                            break;
                        }
                        hops += 1;
                        walker = parent.clone();
                        rolled_target = walker.clone();
                        if has_allowlist && rules.allowlist.contains(&walker) {
                            break;
                        }
                    }
                    if hops > 0 {
                        current = rolled_target;
                        rolled_up = true;
                        source = GenreMatchSource::BuiltInHierarchy;
                    }
                }
            }
        }

        raw_outputs.push((current, None, rolled_up));
    }

    let mut outputs = Vec::with_capacity(raw_outputs.len());
    let mut blocked_by_deny = false;
    let mut blocked_by_allow = false;

    for (folded, target_spelling, rolled_up) in raw_outputs {
        if rules.denylist.contains(&folded) {
            blocked_by_deny = true;
            continue;
        }
        if !rules.allowlist.is_empty() && !rules.allowlist.contains(&folded) {
            blocked_by_allow = true;
            continue;
        }
        if require_canonical
            && !matched_user_alias
            && !vocab.display.contains_key(&folded)
            && !rules.allowlist.contains(&folded)
        {
            continue;
        }
        let display = rules.format_display(
            &folded,
            target_spelling.as_deref(),
            name,
            &folded_in,
            rolled_up,
        );
        outputs.push((folded, display));
    }

    ResolvedCandidate {
        outputs,
        source,
        blocked_by_deny,
        blocked_by_allow,
        matched_user_alias,
    }
}

/// Evaluate one input genre label against compiled rules, returning both the
/// API preview item and the already-folded output keys so callers avoid re-folding.
pub(crate) fn evaluate_single_with_folded(
    rules: &CompiledGenreRules,
    name: &str,
) -> (GenrePreviewItem, Vec<String>) {
    let resolved = resolve_candidate(name, rules, false);
    if resolved.outputs.is_empty() {
        let source = if resolved.blocked_by_deny {
            GenreMatchSource::Denylist
        } else if resolved.blocked_by_allow {
            GenreMatchSource::Allowlist
        } else {
            GenreMatchSource::Unchanged
        };
        let status = if resolved.blocked_by_deny || resolved.blocked_by_allow {
            GenrePreviewStatus::Blocked
        } else {
            GenrePreviewStatus::Unmapped
        };
        return (
            GenrePreviewItem {
                input: name.to_owned(),
                outputs: Vec::new(),
                status,
                source,
            },
            Vec::new(),
        );
    }

    let mut folded_outputs = Vec::with_capacity(resolved.outputs.len());
    let mut outputs = Vec::with_capacity(resolved.outputs.len());
    for (folded, display) in resolved.outputs {
        folded_outputs.push(folded);
        outputs.push(display);
    }
    let cleaned_input = clean_display(name);
    let unchanged = outputs.len() == 1
        && outputs[0] == cleaned_input
        && !resolved.matched_user_alias
        && matches!(
            resolved.source,
            GenreMatchSource::Unchanged | GenreMatchSource::Canonical
        );
    let (status, source) = if unchanged {
        (GenrePreviewStatus::Unmapped, GenreMatchSource::Unchanged)
    } else {
        let mapped_source = if resolved.source == GenreMatchSource::Unchanged {
            GenreMatchSource::Canonical
        } else {
            resolved.source
        };
        (GenrePreviewStatus::Mapped, mapped_source)
    };
    (
        GenrePreviewItem {
            input: name.to_owned(),
            outputs,
            status,
            source,
        },
        folded_outputs,
    )
}

/// Preview what `settings` produce for an ordered list of input genres,
/// including combined output tags and any genres dropped by `maximum_count`.
pub fn preview_list(settings: &GenreManagementSettings, inputs: &[String]) -> GenreListPreview {
    let rules = CompiledGenreRules::compile(settings);
    let mut items = Vec::with_capacity(inputs.len());
    let mut seen = HashSet::new();
    let mut output_genres = Vec::new();
    let mut excluded_by_limit = Vec::new();

    for input in inputs {
        if input.trim().is_empty() {
            continue;
        }
        let (item, folded_outputs) = evaluate_single_with_folded(&rules, input);
        for (out, folded) in item.outputs.iter().zip(folded_outputs) {
            if seen.insert(folded) {
                if output_genres.len() < rules.cap {
                    output_genres.push(out.clone());
                } else {
                    excluded_by_limit.push(out.clone());
                }
            }
        }
        items.push(item);
    }

    GenreListPreview {
        items,
        output_genres,
        excluded_by_limit,
        maximum_count: settings.maximum_count.max(1),
    }
}

/// The file's genres as normalized candidates, deduplicated, used when
/// `Replace` includes `ExistingLocal` in its source order.
fn existing_genres(values: &[String], rules: &CompiledGenreRules) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for value in values {
        let resolved = resolve_candidate(value, rules, false);
        for (folded, display) in resolved.outputs {
            if seen.insert(folded.clone()) {
                out.push((folded, display));
            }
        }
    }
    out
}

/// Every MusicBrainz genre of the release that clears the vote floor:
/// the release's and release group's, then each recording's.
fn musicbrainz_genres(release: &Release, settings: &GenreManagementSettings) -> Vec<Candidate> {
    let floor = settings.musicbrainz_minimum_count;
    release
        .genres
        .iter()
        .chain(release.tracks.iter().flat_map(|track| track.genres.iter()))
        .filter(|genre| genre.count.is_none_or(|count| i64::from(count) >= floor))
        .map(|genre| Candidate {
            name: genre.name.clone(),
            count: genre.count.map(i64::from),
            curated: true,
        })
        .collect()
}

enum SourceOutcome {
    Candidates(Vec<Candidate>),
    Off,
    Deferred(&'static str),
}

fn source_outcome(
    source: GenreSource,
    settings: &GenreManagementSettings,
    release: &Release,
    remote: &RemoteGenres,
) -> SourceOutcome {
    match source {
        GenreSource::Musicbrainz => {
            SourceOutcome::Candidates(musicbrainz_genres(release, settings))
        }
        GenreSource::Listenbrainz => match &remote.listenbrainz {
            SourceGenres::Answered(values) => SourceOutcome::Candidates(
                values
                    .iter()
                    .filter(|value| {
                        value
                            .count
                            .is_none_or(|count| count >= settings.listenbrainz_minimum_count)
                    })
                    .filter(|value| !settings.listenbrainz_curated_only || value.curated)
                    .cloned()
                    .collect(),
            ),
            SourceGenres::Off => SourceOutcome::Off,
            SourceGenres::Unanswered => SourceOutcome::Deferred("listenbrainz"),
        },
        GenreSource::ExistingLocal => SourceOutcome::Off,
    }
}

/// Project the genres one file of `release` should carry.
pub fn project(
    settings: &GenreManagementSettings,
    release: &Release,
    remote: &RemoteGenres,
    existing: &[String],
) -> Projection {
    let has_existing = existing.iter().any(|value| !value.trim().is_empty());
    if settings.mode == GenreMode::FillMissing && has_existing {
        return Projection {
            genres: existing.to_vec(),
            deferred: Vec::new(),
            preserved_existing: true,
        };
    }

    let rules = CompiledGenreRules::compile(settings);
    project_with_rules(settings, &rules, release, remote, existing)
}

/// Project the genres one file of `release` should carry using pre-compiled rules.
pub(crate) fn project_with_rules(
    settings: &GenreManagementSettings,
    rules: &CompiledGenreRules,
    release: &Release,
    remote: &RemoteGenres,
    existing: &[String],
) -> Projection {
    let has_existing = existing.iter().any(|value| !value.trim().is_empty());
    if settings.mode == GenreMode::FillMissing && has_existing {
        return Projection {
            genres: existing.to_vec(),
            deferred: Vec::new(),
            preserved_existing: true,
        };
    }

    let cap = usize::try_from(settings.maximum_count.max(1)).unwrap_or(1);
    let keep_current = |deferred: Vec<&'static str>| Projection {
        genres: existing.to_vec(),
        deferred,
        preserved_existing: true,
    };

    if settings.mode == GenreMode::Merge {
        let mut seen = HashSet::new();
        let mut genres: Vec<String> = Vec::new();
        for value in existing {
            let folded = fold(value);
            if folded.is_empty() {
                continue;
            }
            seen.insert(folded);
            for (resolved_key, _) in resolve_candidate(value, rules, false).outputs {
                seen.insert(resolved_key);
            }
            genres.push(value.clone());
        }
        let existing_count = genres.len();
        let mut deferred = Vec::new();
        'sources: for &source in &settings.sources {
            if source == GenreSource::ExistingLocal {
                continue;
            }
            if genres.len() >= cap {
                break;
            }
            let candidates = match source_outcome(source, settings, release, remote) {
                SourceOutcome::Candidates(candidates) => candidates,
                SourceOutcome::Off => continue,
                SourceOutcome::Deferred(name) => {
                    if !deferred.contains(&name) {
                        deferred.push(name);
                    }
                    continue;
                }
            };
            for candidate in candidates {
                let require_canonical = source == GenreSource::Listenbrainz && !candidate.curated;
                let resolved = resolve_candidate(&candidate.name, rules, require_canonical);
                for (folded, display) in resolved.outputs {
                    if seen.insert(folded) {
                        genres.push(display);
                        if genres.len() >= cap {
                            break 'sources;
                        }
                    }
                }
            }
        }
        if has_existing && genres.len() == existing_count {
            return keep_current(deferred);
        }
        return Projection {
            genres,
            deferred,
            preserved_existing: false,
        };
    }

    let mut deferred = Vec::new();
    let mut by_source: Vec<(GenreSource, Vec<Candidate>)> = Vec::new();
    for &source in &settings.sources {
        match source_outcome(source, settings, release, remote) {
            SourceOutcome::Candidates(candidates) => by_source.push((source, candidates)),
            SourceOutcome::Off => {}
            SourceOutcome::Deferred(name) => deferred.push(name),
        }
    }

    let current = existing_genres(existing, rules);
    let mut seen = HashSet::new();
    let mut selected: Vec<(String, String, GenreSource)> = Vec::new();
    'sources: for source in &settings.sources {
        if *source == GenreSource::ExistingLocal {
            for (folded, display) in &current {
                if seen.insert(folded.clone()) {
                    selected.push((folded.clone(), display.clone(), *source));
                    if selected.len() >= cap {
                        break 'sources;
                    }
                }
            }
            continue;
        }
        let Some((_, candidates)) = by_source.iter().find(|(known, _)| known == source) else {
            continue;
        };
        for candidate in candidates {
            let require_canonical = *source == GenreSource::Listenbrainz && !candidate.curated;
            let resolved = resolve_candidate(&candidate.name, &rules, require_canonical);
            for (folded, display) in resolved.outputs {
                if seen.insert(folded.clone()) {
                    selected.push((folded, display, *source));
                    if selected.len() >= cap {
                        break 'sources;
                    }
                }
            }
        }
    }
    let only_local_answer = selected.iter().all(|(_, _, source)| {
        matches!(
            source,
            GenreSource::Musicbrainz | GenreSource::ExistingLocal
        )
    });
    if has_existing
        && (selected.is_empty()
            || (settings.mode == GenreMode::Replace && !deferred.is_empty() && only_local_answer))
    {
        return keep_current(deferred);
    }
    Projection {
        genres: selected
            .into_iter()
            .map(|(_, display, _)| display)
            .collect(),
        deferred,
        preserved_existing: false,
    }
}

/// Rule-projected genres, overflow excluded by `maximum_count`, and unmapped
/// source genres computed in one pass over an album's current genre list.
pub(crate) struct GenreListProjection {
    pub(crate) proposed_genres: Vec<String>,
    pub(crate) excluded_by_limit: Vec<String>,
    pub(crate) unmapped_genres: Vec<String>,
}

/// Project an ordered genre list through pre-compiled rules in one pass.
pub(crate) fn project_list_with_rules(
    rules: &CompiledGenreRules,
    inputs: &[String],
) -> GenreListProjection {
    let mut seen = HashSet::new();
    let mut proposed_genres = Vec::new();
    let mut excluded_by_limit = Vec::new();
    let mut unmapped_genres = Vec::new();

    for input in inputs {
        if input.trim().is_empty() {
            continue;
        }
        let (item, folded_outputs) = evaluate_single_with_folded(rules, input);
        if item.status == GenrePreviewStatus::Unmapped {
            unmapped_genres.push(input.clone());
        }
        for (out, folded) in item.outputs.iter().zip(folded_outputs) {
            if seen.insert(folded) {
                if proposed_genres.len() < rules.cap {
                    proposed_genres.push(out.clone());
                } else {
                    excluded_by_limit.push(out.clone());
                }
            }
        }
    }

    GenreListProjection {
        proposed_genres,
        excluded_by_limit,
        unmapped_genres,
    }
}

/// Evaluate one genre label against pre-compiled rules.
pub(crate) fn evaluate_single_with_rules(
    rules: &CompiledGenreRules,
    name: &str,
) -> GenrePreviewItem {
    evaluate_single_with_folded(rules, name).0
}

/// Broad everyday genres shown first in the album genre editor quick-picks
/// when a profile has not defined custom allowlist or alias targets yet.
const BROAD_CANONICAL_GENRES: &[&str] = &[
    "Rock",
    "Pop",
    "Hip Hop",
    "Electronic",
    "Metal",
    "Alternative Rock",
    "Indie Rock",
    "Jazz",
    "R&B",
    "Soul",
    "Folk",
    "Country",
    "Classical",
    "Punk",
    "Ambient",
    "Soundtrack",
];

/// Canonical genre labels formatted according to `settings.casing` for
/// quick-picks and autocomplete in the album genre editor. Profile-configured
/// `allowlist` entries and alias targets come first, followed by curated broad
/// everyday genres, and then the rest of the canonical MusicBrainz vocabulary
/// for type-ahead filtering. Uses the existing `OnceLock` vocabulary without
/// introducing new global state.
pub(crate) fn canonical_genre_suggestions(
    settings: &GenreManagementSettings,
    rules: &CompiledGenreRules,
) -> Vec<String> {
    let vocab = vocabulary();
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    // 1. Profile-defined allowlist and alias targets first (sorted by fold).
    let mut configured: Vec<String> = Vec::new();
    for allowed in &settings.allowlist {
        let folded = fold(allowed);
        if folded.is_empty() {
            continue;
        }
        let formatted = rules.format_display(&folded, Some(allowed), allowed, &folded, false);
        let key = fold(&formatted);
        if !key.is_empty() && seen.insert(key) {
            configured.push(formatted);
        }
    }
    for alias in &settings.aliases {
        for target in alias.resolved_targets() {
            let folded = fold(target);
            if folded.is_empty() {
                continue;
            }
            let formatted = rules.format_display(&folded, Some(target), target, &folded, false);
            let key = fold(&formatted);
            if !key.is_empty() && seen.insert(key) {
                configured.push(formatted);
            }
        }
    }
    configured.sort_by_key(|name| fold(name));
    out.extend(configured);

    // 2. Curated broad everyday genres in priority order.
    for &broad in BROAD_CANONICAL_GENRES {
        let folded = fold(broad);
        if folded.is_empty() {
            continue;
        }
        let formatted = rules.format_display(&folded, None, broad, &folded, false);
        let key = fold(&formatted);
        if !key.is_empty() && seen.insert(key) {
            out.push(formatted);
        }
    }

    // 3. Remaining canonical vocabulary sorted alphabetically for type-ahead search.
    let mut rest: Vec<String> = Vec::new();
    for (folded, display) in &vocab.display {
        let formatted = rules.format_display(folded, None, display, folded, false);
        let key = fold(&formatted);
        if !key.is_empty() && seen.insert(key) {
            rest.push(formatted);
        }
    }
    rest.sort_by_key(|name| fold(name));
    out.extend(rest);
    out
}

/// MusicBrainz release + recording genre candidates from a stored [`Release`],
/// passing the profile's vote floor.
pub(crate) fn release_musicbrainz_candidates(
    release: &Release,
    settings: &GenreManagementSettings,
) -> Vec<Candidate> {
    musicbrainz_genres(release, settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::Genre;
    use droppedneedle_kernel::runtime_config::sections::GenreAlias;

    fn release(genres: &[(&str, u32)]) -> Release {
        Release {
            genres: genres
                .iter()
                .map(|(name, count)| Genre {
                    name: (*name).to_owned(),
                    count: Some(*count),
                })
                .collect(),
            ..Release::default()
        }
    }

    fn settings(mode: GenreMode, sources: Vec<GenreSource>) -> GenreManagementSettings {
        GenreManagementSettings {
            mode,
            sources,
            ..GenreManagementSettings::default()
        }
    }

    /// `project` per mode, source and list: MusicBrainz genres are
    /// canonicalized and capped, a source that did not answer keeps the
    /// file's genres verbatim, Fill missing leaves existing genres alone,
    /// Merge keeps existing genres as written and appends new provider
    /// genres, and the deny list filters provider candidates.
    #[test]
    fn genres_follow_mode_sources_and_lists() {
        let replace = || settings(GenreMode::Replace, vec![GenreSource::Musicbrainz]);
        let capped = GenreManagementSettings {
            maximum_count: 2,
            ..replace()
        };
        let deferring = settings(
            GenreMode::Replace,
            vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
        );
        let fill = settings(GenreMode::FillMissing, vec![GenreSource::Musicbrainz]);
        let merge = settings(GenreMode::Merge, vec![GenreSource::Musicbrainz]);
        let denying = GenreManagementSettings {
            denylist: vec!["Rock".to_owned()],
            ..replace()
        };
        let alias = |source: &str, target: &str| GenreAlias {
            source: source.to_owned(),
            target: target.to_owned(),
            targets: Vec::new(),
        };
        // "Rap" is not in the vocabulary; "metal" is.
        let collapsing = GenreManagementSettings {
            aliases: vec![
                alias("pop rap", "Rap"),
                alias("trap", "Rap"),
                alias("viking metal", "Metal"),
            ],
            allowlist: vec!["rap".to_owned(), "metal".to_owned()],
            ..replace()
        };
        #[allow(clippy::type_complexity)]
        let cases: [(
            &str,
            &GenreManagementSettings,
            &[(&str, u32)],
            &[&str],
            &[&str],
            Option<&[&str]>,
            Option<bool>,
        ); 7] = [
            (
                "canonicalized and capped",
                &capped,
                &[("alt rock", 3), ("Shoegaze", 2), ("jazz", 1)],
                &["Pop"],
                &["alternative rock", "shoegaze"],
                None,
                Some(false),
            ),
            (
                "a deferred source",
                &deferring,
                &[("rock", 3)],
                &["Pop"],
                &["Pop"],
                Some(&["listenbrainz"]),
                Some(true),
            ),
            (
                "fill missing, file has genres",
                &fill,
                &[("rock", 3)],
                &["Jazz"],
                &["Jazz"],
                None,
                Some(true),
            ),
            (
                "fill missing, file has none",
                &fill,
                &[("rock", 3)],
                &[],
                &["rock"],
                None,
                Some(false),
            ),
            (
                "merge",
                &merge,
                &[("rock", 3)],
                &["Jazz"],
                &["Jazz", "rock"],
                None,
                Some(false),
            ),
            (
                "deny list",
                &denying,
                &[("rock", 3), ("jazz", 2)],
                &[],
                &["jazz"],
                None,
                None,
            ),
            (
                "aliases collapse onto the target's own spelling",
                &collapsing,
                &[
                    ("pop rap", 4),
                    ("trap", 3),
                    ("viking metal", 2),
                    ("jazz", 1),
                ],
                &[],
                &["Rap", "metal"],
                None,
                None,
            ),
        ];
        for (label, settings, genres, existing, expected, deferred, preserved) in cases {
            let existing: Vec<String> = existing.iter().map(|name| (*name).to_owned()).collect();
            let projection = project(
                settings,
                &release(genres),
                &RemoteGenres::default(),
                &existing,
            );
            assert_eq!(projection.genres, expected, "{label}");
            if let Some(deferred) = deferred {
                assert_eq!(projection.deferred, deferred, "{label}");
            }
            if let Some(preserved) = preserved {
                assert_eq!(projection.preserved_existing, preserved, "{label}");
            }
        }
    }

    /// A source the admin switched off is not a source: it neither defers
    /// nor keeps the file's genres, and the others answer. One that could
    /// not be reached still defers, and the file keeps its genres verbatim.
    #[test]
    fn a_switched_off_source_is_left_out_but_an_unreachable_one_defers() {
        let sources = settings(
            GenreMode::Replace,
            vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
        );
        let existing = vec!["Pop".to_owned()];
        let answer = |listenbrainz| {
            project(
                &sources,
                &release(&[("rock", 3)]),
                &RemoteGenres { listenbrainz },
                &existing,
            )
        };
        let off = answer(SourceGenres::Off);
        assert_eq!(off.genres, ["rock"]);
        assert!(off.deferred.is_empty(), "switched off defers nothing");
        assert!(!off.preserved_existing);
        let unreachable = answer(SourceGenres::Unanswered);
        assert_eq!(unreachable.genres, ["Pop"]);
        assert_eq!(unreachable.deferred, ["listenbrainz"]);
        assert!(unreachable.preserved_existing);
    }

    /// Fill missing leaves any file with non-blank genres untouched:
    /// spelling, count, denylist/allowlist, and unreachable remote sources
    /// never rewrite, truncate, or defer it. Blank-only values count as
    /// missing and are filled from providers.
    #[test]
    fn fill_missing_keeps_existing_genres_untouched() {
        let base = GenreManagementSettings {
            mode: GenreMode::FillMissing,
            sources: vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
            canonicalize: false,
            maximum_count: 1,
            denylist: vec!["Progressive Rock".to_owned()],
            allowlist: vec!["jazz".to_owned()],
            ..GenreManagementSettings::default()
        };
        let existing = vec!["Progressive Rock".to_owned(), "Art Rock".to_owned()];
        let kept = project(
            &base,
            &release(&[("jazz", 3)]),
            &RemoteGenres::default(),
            &existing,
        );
        assert_eq!(kept.genres, existing);
        assert!(kept.deferred.is_empty());
        assert!(kept.preserved_existing);

        let blank_only = vec!["   ".to_owned()];
        let filled = project(
            &base,
            &release(&[("jazz", 3)]),
            &RemoteGenres {
                listenbrainz: SourceGenres::Off,
            },
            &blank_only,
        );
        assert_eq!(filled.genres, ["jazz"]);
        assert!(!filled.preserved_existing);
    }

    /// Replace keeps the file's spelling verbatim when no provider returns
    /// any matching candidate.
    #[test]
    fn replace_empty_provider_preserves_existing_verbatim() {
        let replace = settings(GenreMode::Replace, vec![GenreSource::Musicbrainz]);
        let existing = vec!["Pop".to_owned()];
        let projection = project(&replace, &release(&[]), &RemoteGenres::default(), &existing);
        assert_eq!(projection.genres, ["Pop"]);
        assert!(projection.preserved_existing);
    }

    /// Merge keeps the file's existing genres in their written spelling and
    /// order (never truncating past `maximum_count`), deduplicates provider
    /// tags against them through aliases and folding, and appends normalized
    /// new provider genres up to `maximum_count`.
    #[test]
    fn merge_keeps_existing_verbatim_and_appends_normalized_provider_genres() {
        let merge = settings(GenreMode::Merge, vec![GenreSource::Musicbrainz]);
        let overlap = project(
            &merge,
            &release(&[("progressive rock", 3), ("art rock", 2)]),
            &RemoteGenres::default(),
            &["Progressive Rock".to_owned()],
        );
        assert_eq!(overlap.genres, ["Progressive Rock", "art rock"]);
        assert!(!overlap.preserved_existing);

        let only_overlap = project(
            &merge,
            &release(&[("progressive rock", 3)]),
            &RemoteGenres::default(),
            &["Progressive Rock".to_owned()],
        );
        assert_eq!(only_overlap.genres, ["Progressive Rock"]);
        assert!(only_overlap.preserved_existing);

        let aliased = GenreManagementSettings {
            mode: GenreMode::Merge,
            sources: vec![GenreSource::Musicbrainz],
            canonicalize: true,
            aliases: vec![GenreAlias {
                source: "prog".to_owned(),
                target: "progressive rock".to_owned(),
                targets: Vec::new(),
            }],
            preferred_casing: vec!["PROG ROCK".to_owned(), "Alternative Rock".to_owned()],
            ..GenreManagementSettings::default()
        };
        let merged_alias = project(
            &aliased,
            &release(&[("prog", 4), ("alt rock", 3)]),
            &RemoteGenres::default(),
            &["Progressive Rock".to_owned()],
        );
        assert_eq!(
            merged_alias.genres,
            ["Progressive Rock", "Alternative Rock"]
        );
        assert!(!merged_alias.preserved_existing);

        let capped = GenreManagementSettings {
            mode: GenreMode::Merge,
            sources: vec![GenreSource::Musicbrainz],
            maximum_count: 1,
            ..GenreManagementSettings::default()
        };
        let kept_over_cap = project(
            &capped,
            &release(&[("jazz", 3)]),
            &RemoteGenres::default(),
            &["Rock".to_owned(), "Pop".to_owned()],
        );
        assert_eq!(kept_over_cap.genres, ["Rock", "Pop"]);
        assert!(kept_over_cap.preserved_existing);
    }

    /// Merge does not defer remote sources it never needs to consult because
    /// the file already met or reached `maximum_count`.
    #[test]
    fn merge_skips_deferring_unvisited_remote_sources_once_cap_is_reached() {
        let at_cap = GenreManagementSettings {
            mode: GenreMode::Merge,
            sources: vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
            maximum_count: 1,
            ..GenreManagementSettings::default()
        };
        let over_cap = project(
            &at_cap,
            &release(&[("jazz", 3)]),
            &RemoteGenres::default(),
            &["Rock".to_owned(), "Pop".to_owned()],
        );
        assert_eq!(over_cap.genres, ["Rock", "Pop"]);
        assert!(over_cap.deferred.is_empty());
        assert!(over_cap.preserved_existing);

        let filled_before_remote = GenreManagementSettings {
            mode: GenreMode::Merge,
            sources: vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
            maximum_count: 2,
            ..GenreManagementSettings::default()
        };
        let filled = project(
            &filled_before_remote,
            &release(&[("jazz", 3)]),
            &RemoteGenres::default(),
            &["Rock".to_owned()],
        );
        assert_eq!(filled.genres, ["Rock", "jazz"]);
        assert!(filled.deferred.is_empty());
        assert!(!filled.preserved_existing);
    }

    /// Multi-target aliases, loose punctuation folding, opt-in hierarchy
    /// rollup, smart TitleCase, DAG cycle/cap guard, `preview_list` limit
    /// overflow reporting, and `only_local_answer` with `ExistingLocal`.
    #[test]
    fn multi_target_loose_folding_and_hierarchy_rollup() {
        // 1. 1-to-many ordered alias + loose punctuation folding + TitleCase.
        let multi = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::ExistingLocal],
            casing: GenreCasing::TitleCase,
            maximum_count: 5,
            aliases: vec![GenreAlias {
                source: "Pop Rock".to_owned(),
                target: "Rock".to_owned(),
                targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
            }],
            ..GenreManagementSettings::default()
        };
        let proj = project(
            &multi,
            &release(&[]),
            &RemoteGenres::default(),
            &[
                "Pop/Rock".to_owned(),
                "hip-hop".to_owned(),
                "rnb".to_owned(),
            ],
        );
        assert_eq!(proj.genres, ["Rock", "Pop Rock", "Hip Hop", "R&B"]);

        // 1b. Loose/compact self-retention (`Pop-Rock -> ["Rock", "Pop Rock"]` and
        // `broad_canonical` pack on `hip-hop` / `Hip Hop` / `r & b` / `R&B`).
        let loose_self = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::ExistingLocal],
            casing: GenreCasing::TitleCase,
            aliases: vec![GenreAlias {
                source: "Pop-Rock".to_owned(),
                target: "Rock".to_owned(),
                targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
            }],
            ..GenreManagementSettings::default()
        };
        let loose_proj = project(
            &loose_self,
            &release(&[]),
            &RemoteGenres::default(),
            &["Pop-Rock".to_owned()],
        );
        assert_eq!(loose_proj.genres, ["Rock", "Pop Rock"]);

        let broad_pack = crate::management::genre_starters::starter_packs()
            .into_iter()
            .find(|p| p.id == "broad_canonical")
            .expect("broad_canonical starter");
        let broad_settings = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::ExistingLocal],
            collapse_subgenres: broad_pack.collapse_subgenres,
            casing: broad_pack.casing,
            maximum_count: broad_pack.maximum_count,
            aliases: broad_pack.aliases,
            denylist: broad_pack.denylist,
            allowlist: broad_pack.allowlist,
            preferred_casing: broad_pack.preferred_casing,
            ..GenreManagementSettings::default()
        };
        for (input, expected) in [
            ("hip-hop", "Hip Hop"),
            ("Hip Hop", "Hip Hop"),
            ("r & b", "R&B"),
            ("R&B", "R&B"),
        ] {
            let p = project(
                &broad_settings,
                &release(&[]),
                &RemoteGenres::default(),
                &[input.to_owned()],
            );
            assert_eq!(p.genres, [expected], "broad_canonical on {input}");
        }

        // 1c. PreserveInput keeps vocabulary canonicalization / loose matches while
        // preserving input casing when identity is unchanged.
        let preserve = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::ExistingLocal],
            casing: GenreCasing::PreserveInput,
            ..GenreManagementSettings::default()
        };
        let preserved = project(
            &preserve,
            &release(&[]),
            &RemoteGenres::default(),
            &[
                "alt rock".to_owned(),
                "Pop/Rock".to_owned(),
                "My Custom Tag".to_owned(),
            ],
        );
        assert_eq!(
            preserved.genres,
            ["alternative rock", "pop rock", "My Custom Tag"]
        );

        // 2. Opt-in hierarchy rollup (`collapse_subgenres: true`), stopping at allowlist.
        let rollup = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::Musicbrainz],
            collapse_subgenres: true,
            casing: GenreCasing::TitleCase,
            ..GenreManagementSettings::default()
        };
        let rolled = project(
            &rollup,
            &release(&[("atmospheric black metal", 3), ("dream pop", 2)]),
            &RemoteGenres::default(),
            &[],
        );
        assert_eq!(rolled.genres, ["Metal", "Pop"]);

        let rollup_allow = GenreManagementSettings {
            allowlist: vec!["black metal".to_owned(), "pop".to_owned()],
            ..rollup.clone()
        };
        let rolled_allow = project(
            &rollup_allow,
            &release(&[("atmospheric black metal", 3), ("dream pop", 2)]),
            &RemoteGenres::default(),
            &[],
        );
        assert_eq!(rolled_allow.genres, ["Black Metal", "Pop"]);

        // 3. Chained alias cycle / fanout terminates safely within 64-visit budget.
        let cyclic = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::Musicbrainz],
            aliases: vec![
                GenreAlias {
                    source: "a".to_owned(),
                    target: "b".to_owned(),
                    targets: vec!["b".to_owned(), "c".to_owned()],
                },
                GenreAlias {
                    source: "b".to_owned(),
                    target: "a".to_owned(),
                    targets: vec!["a".to_owned(), "d".to_owned()],
                },
            ],
            ..GenreManagementSettings::default()
        };
        let cyc_proj = project(
            &cyclic,
            &release(&[("a", 5)]),
            &RemoteGenres::default(),
            &[],
        );
        assert!(cyc_proj.genres.contains(&"c".to_owned()));
        assert!(cyc_proj.genres.contains(&"d".to_owned()));

        // Diamond DAG fanout (`d{i}a`/`d{i}b -> [d{i+1}a, d{i+1}b]` for 25 levels = 2^25 paths)
        // and a 70-node chain stay bounded by MAX_ALIAS_EXPANSION_VISITS (64), never reaching `c70`.
        let mut dag_aliases = Vec::new();
        for i in 0..25 {
            for side in ['a', 'b'] {
                dag_aliases.push(GenreAlias {
                    source: format!("d{i}{side}"),
                    target: format!("d{}a", i + 1),
                    targets: vec![format!("d{}a", i + 1), format!("d{}b", i + 1)],
                });
            }
        }
        let dag = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::Musicbrainz],
            maximum_count: 100,
            aliases: dag_aliases,
            ..GenreManagementSettings::default()
        };
        let dag_proj = project(&dag, &release(&[("d0a", 5)]), &RemoteGenres::default(), &[]);
        assert!(!dag_proj.genres.is_empty());

        let chain_aliases: Vec<GenreAlias> = (0..70)
            .map(|i| GenreAlias {
                source: format!("c{i}"),
                target: format!("c{}", i + 1),
                targets: Vec::new(),
            })
            .collect();
        let chain = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::Musicbrainz],
            maximum_count: 10,
            aliases: chain_aliases,
            ..GenreManagementSettings::default()
        };
        let chain_proj = project(
            &chain,
            &release(&[("c0", 5)]),
            &RemoteGenres::default(),
            &[],
        );
        assert_eq!(chain_proj.genres, ["c64"]);
        assert!(!chain_proj.genres.contains(&"c70".to_owned()));

        // 4. `ExistingLocal` + unanswered `Listenbrainz` still defers and keeps existing verbatim.
        let local_and_lb = GenreManagementSettings {
            mode: GenreMode::Replace,
            sources: vec![GenreSource::ExistingLocal, GenreSource::Listenbrainz],
            casing: GenreCasing::TitleCase,
            ..GenreManagementSettings::default()
        };
        let deferred = project(
            &local_and_lb,
            &release(&[]),
            &RemoteGenres {
                listenbrainz: SourceGenres::Unanswered,
            },
            &["shoegaze".to_owned()],
        );
        assert!(deferred.preserved_existing);
        assert_eq!(deferred.genres, ["shoegaze"]);
        assert_eq!(deferred.deferred, ["listenbrainz"]);

        // 5. `preview_list` reports outputs and `excluded_by_limit`.
        let preview_settings = GenreManagementSettings {
            maximum_count: 2,
            casing: GenreCasing::TitleCase,
            aliases: vec![GenreAlias {
                source: "Pop Rock".to_owned(),
                target: "Rock".to_owned(),
                targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
            }],
            ..GenreManagementSettings::default()
        };
        let preview = preview_list(
            &preview_settings,
            &["Pop/Rock".to_owned(), "Jazz".to_owned(), "---".to_owned()],
        );
        assert_eq!(preview.output_genres, ["Rock", "Pop Rock"]);
        assert_eq!(preview.excluded_by_limit, ["Jazz", "---"]);

        let default_title = GenreManagementSettings {
            casing: GenreCasing::TitleCase,
            ..GenreManagementSettings::default()
        };
        let default_rules = CompiledGenreRules::compile(&default_title);
        let default_picks = canonical_genre_suggestions(&default_title, &default_rules);
        assert_eq!(
            &default_picks[..4],
            ["Rock", "Pop", "Hip Hop", "Electronic"]
        );

        let custom = GenreManagementSettings {
            casing: GenreCasing::TitleCase,
            allowlist: vec!["Shoegaze".to_owned()],
            aliases: vec![GenreAlias {
                source: "alt-rock".to_owned(),
                target: "Alt Rock".to_owned(),
                targets: vec!["Alt Rock".to_owned()],
            }],
            ..GenreManagementSettings::default()
        };
        let custom_rules = CompiledGenreRules::compile(&custom);
        let custom_picks = canonical_genre_suggestions(&custom, &custom_rules);
        assert_eq!(&custom_picks[..3], ["Alt Rock", "Shoegaze", "Rock"]);
    }

    /// Static vocabulary invariant: all parent chains are acyclic and reach a
    /// canonical MusicBrainz root within `MAX_PARENT_HOPS`, empty punctuation
    /// folds return `None`, and ambiguous loose/compact keys stay exact-only.
    #[test]
    fn vocabulary_parents_are_acyclic_and_compact_keys_unambiguous() {
        let vocab = vocabulary();
        assert!(vocab.display.len() >= 2_177);
        assert!(vocab.parents.len() >= 1_000);
        for (child, parent) in &vocab.parents {
            assert!(vocab.display.contains_key(child), "missing child {child}");
            assert!(
                vocab.display.contains_key(parent),
                "missing parent {parent}"
            );
            let mut seen = HashSet::new();
            let mut cur = child.as_str();
            let mut hops = 0usize;
            while let Some(next) = vocab.parents.get(cur) {
                assert!(seen.insert(cur), "cycle detected at {cur}");
                cur = next.as_str();
                hops += 1;
                assert!(hops <= MAX_PARENT_HOPS, "parent chain too deep for {child}");
            }
        }
        assert_eq!(fold_loose("---///..."), None);
        assert_eq!(fold_compact("  '-/  "), None);
        // Distinct MB canonical genres sharing a loose/compact key must not collide.
        assert!(vocab.display.contains_key("hyper techno"));
        assert!(vocab.display.contains_key("hypertechno"));
        assert!(!vocab.compact_display.contains_key("hypertechno"));
        assert!(vocab.display.contains_key("kaseko"));
        assert!(vocab.display.contains_key("kasékò"));
        assert!(!vocab.loose_display.contains_key("kaseko"));
    }
}

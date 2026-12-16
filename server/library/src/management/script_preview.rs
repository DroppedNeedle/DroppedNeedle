//! A script shown against the built-in example albums while it is being
//! written: the path a naming script gives each example track, or the
//! tags a tagging script changes on it, and every value the script can
//! read there. Nothing is saved and no file is read; a script that does
//! not compile or fails on an example answers why, as data.

use std::collections::{BTreeMap, BTreeSet};

use droppedneedle_kernel::runtime_config::sections::{PathCompatibilitySettings, PathRule};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::profile::{
    self, NamingRuleCandidate, RuleConditionFault, fold_script_names, select_naming_template,
};
use super::script::{self, MAX_SOURCE_CHARACTERS, ScriptFault, Variables};
use super::settings::{
    LanguageFault, check_naming_language, check_tagging_language, compile_checked_naming,
    compile_checked_path_rule_condition, naming_variables, tagging_variables,
    validate_path_compatibility,
};
use crate::import::naming::{self, ExampleAlbum, ExampleTrack, example_track};
use crate::tags::picard::release_tags;

const MAX_PREVIEW_PATH_RULES: usize = 100;

/// Which script is being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScriptPreviewKind {
    /// The library's import naming script: the file name must end in the
    /// file's extension.
    ImportNaming,
    /// A Library Management naming script.
    Naming,
    /// A Library Management tagging script.
    Tagging,
}

/// A script to show against the example albums.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ScriptPreviewRequest {
    pub kind: ScriptPreviewKind,
    pub source: String,
}

/// Why a script fails, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ScriptPreviewFault {
    pub message: String,
    pub line: u32,
    pub column: u32,
    /// The known name closest to the one the script misspelt.
    pub suggestion: Option<ScriptNameSuggestion>,
}

/// A misspelt name and the known name it is closest to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ScriptNameSuggestion {
    /// The name as the script wrote it.
    pub found: String,
    pub name: String,
}

/// One tag a tagging script changes; `after` is empty when it removes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ScriptTagChange {
    pub name: String,
    pub before: Vec<String>,
    pub after: Vec<String>,
}

/// The script on one example album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ScriptPreviewSample {
    pub sample: ExampleAlbum,
    /// The path a naming script gives the example track.
    pub path: Option<String>,
    /// The path's names as written, when one of them came out empty
    /// (each empty one as `""`).
    pub empty_name_parts: Option<Vec<String>>,
    /// Why the script fails on this example.
    pub fault: Option<ScriptPreviewFault>,
    /// The tags a tagging script changes, by name.
    pub tags: Vec<ScriptTagChange>,
    /// Every value the script can read here, as text.
    pub values: BTreeMap<String, String>,
}

/// The script on every example album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ScriptPreviewResponse {
    /// Why the script does not compile or breaks a rule; the examples
    /// then carry their values only.
    pub fault: Option<ScriptPreviewFault>,
    pub samples: Vec<ScriptPreviewSample>,
}

/// Why a preview was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScriptPreviewError {
    #[error("A script can be at most {MAX_SOURCE_CHARACTERS} characters long.")]
    TooLong,
}

/// Candidate naming scripts and path rules to preview across release types.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct NamingRulesPreviewRequest {
    /// Fallback single-disc naming template source.
    pub naming_source: String,
    /// Optional fallback multi-disc naming template source.
    #[serde(default)]
    pub multi_disc_source: Option<String>,
    /// Ordered conditional path rules evaluated before the fallback scripts.
    #[serde(default)]
    pub path_rules: Vec<PathRule>,
    /// Optional path compatibility settings (defaults when omitted).
    #[serde(default)]
    pub compatibility: Option<PathCompatibilitySettings>,
}

/// Compile or validation faults for one rule, aligned 1:1 with `path_rules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NamingRulePreviewFault {
    pub id: String,
    pub condition_fault: Option<ScriptPreviewFault>,
    pub template_fault: Option<ScriptPreviewFault>,
    pub multi_disc_fault: Option<ScriptPreviewFault>,
}

/// Rendered preview for one example release type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NamingRulesPreviewSample {
    pub sample: ExampleAlbum,
    /// Zero-based index into `path_rules` when a rule matched.
    pub matched_rule_index: Option<u32>,
    /// Identifier of the matched rule, if any.
    pub matched_rule_id: Option<String>,
    /// Label (or fallback id) of the matched rule, if any.
    pub matched_rule_label: Option<String>,
    /// True when a multi-disc template (on the matched rule or fallback) was used.
    pub used_multi_disc: bool,
    /// Rendered destination path when evaluation succeeded.
    pub path: Option<String>,
    /// Path parts as written when any folder or file name came out empty.
    pub empty_name_parts: Option<Vec<String>>,
    /// Fault encountered while compiling or rendering the active template.
    pub fault: Option<ScriptPreviewFault>,
}

/// Preview of candidate naming scripts and path rules across release types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct NamingRulesPreviewResponse {
    pub naming_fault: Option<ScriptPreviewFault>,
    pub multi_disc_fault: Option<ScriptPreviewFault>,
    pub rule_faults: Vec<NamingRulePreviewFault>,
    pub samples: Vec<NamingRulesPreviewSample>,
}

/// Why a naming-rules preview request was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NamingRulesPreviewError {
    #[error("A profile can have at most {MAX_PREVIEW_PATH_RULES} path rules.")]
    TooManyRules,
    #[error("A script can be at most {MAX_SOURCE_CHARACTERS} characters long.")]
    TooLong,
    #[error("{0}")]
    InvalidCompatibility(String),
}

struct CompiledPreviewRule {
    id: String,
    label: String,
    condition: Result<script::Expr, ScriptPreviewFault>,
    template: Result<Vec<script::Segment>, ScriptPreviewFault>,
    multi_disc_template: Option<Result<Vec<script::Segment>, ScriptPreviewFault>>,
}

/// Evaluate candidate naming scripts and path rules across all 8 release-type
/// examples in memory with zero DB, disk, or network work.
pub fn preview_naming_rules(
    request: &NamingRulesPreviewRequest,
) -> Result<NamingRulesPreviewResponse, NamingRulesPreviewError> {
    if request.path_rules.len() > MAX_PREVIEW_PATH_RULES {
        return Err(NamingRulesPreviewError::TooManyRules);
    }
    let too_long = |source: &str| source.chars().count() > MAX_SOURCE_CHARACTERS;
    if too_long(&request.naming_source)
        || request.multi_disc_source.as_deref().is_some_and(too_long)
        || request.path_rules.iter().any(|rule| {
            too_long(&rule.condition)
                || too_long(&rule.template)
                || rule.multi_disc_template.as_deref().is_some_and(too_long)
        })
    {
        return Err(NamingRulesPreviewError::TooLong);
    }
    let compat = request.compatibility.clone().unwrap_or_default();
    validate_path_compatibility(&compat)
        .map_err(|error| NamingRulesPreviewError::InvalidCompatibility(error.to_string()))?;

    let known = naming_variables();
    let compile_tpl = |source: &str| {
        compile_checked_naming(source.trim_end(), &known)
            .map_err(|fault| language_fault(fault, &known))
    };
    let compiled_naming = compile_tpl(&request.naming_source);
    let compiled_multi_disc = request
        .multi_disc_source
        .as_deref()
        .filter(|source| !source.trim().is_empty())
        .map(compile_tpl);

    let mut rule_faults = Vec::with_capacity(request.path_rules.len());
    let mut compiled_rules = Vec::with_capacity(request.path_rules.len());
    for rule in &request.path_rules {
        let condition = compile_checked_path_rule_condition(rule.condition.trim_end(), &known)
            .map_err(|fault| language_fault(fault, &known));
        let template = compile_tpl(&rule.template);
        let multi_disc_template = rule
            .multi_disc_template
            .as_deref()
            .filter(|source| !source.trim().is_empty())
            .map(compile_tpl);
        rule_faults.push(NamingRulePreviewFault {
            id: rule.id.clone(),
            condition_fault: condition.as_ref().err().cloned(),
            template_fault: template.as_ref().err().cloned(),
            multi_disc_fault: multi_disc_template
                .as_ref()
                .and_then(|res| res.as_ref().err().cloned()),
        });
        let label = if rule.label.trim().is_empty() {
            rule.id.clone()
        } else {
            rule.label.trim().to_owned()
        };
        compiled_rules.push(CompiledPreviewRule {
            id: rule.id.clone(),
            label,
            condition,
            template,
            multi_disc_template,
        });
    }

    let candidates: Vec<NamingRuleCandidate<'_, ScriptPreviewFault>> = compiled_rules
        .iter()
        .enumerate()
        .map(|(index, rule)| NamingRuleCandidate {
            index,
            id: rule.id.as_str(),
            label: rule.label.as_str(),
            condition: rule.condition.as_ref(),
            template: rule.template.as_ref().map(Vec::as_slice),
            multi_disc_template: rule
                .multi_disc_template
                .as_ref()
                .map(|res| res.as_ref().map(Vec::as_slice)),
        })
        .collect();

    let samples = ExampleAlbum::NAMING_RULES
        .into_iter()
        .map(|album| {
            let example = example_track(album);
            let variables = example.variables_with_extension_case(compat.extension_case);
            let multi_disc = profile::is_multi_disc(&example.release);
            let mut budget = script::Budget::default();
            let selected = match select_naming_template(
                &candidates,
                "Default naming script",
                compiled_naming.as_ref().map(Vec::as_slice),
                Some("Multi-disc naming script"),
                compiled_multi_disc
                    .as_ref()
                    .map(|res| res.as_ref().map(Vec::as_slice)),
                &variables,
                multi_disc,
                true,
                &mut budget,
            ) {
                Ok(selected) => selected,
                Err(RuleConditionFault::Eval { fault, .. }) => {
                    return NamingRulesPreviewSample {
                        sample: album,
                        matched_rule_index: None,
                        matched_rule_id: None,
                        matched_rule_label: None,
                        used_multi_disc: false,
                        path: None,
                        empty_name_parts: None,
                        fault: Some(plain_fault(fault)),
                    };
                }
                Err(RuleConditionFault::Compile { fault, .. }) => {
                    return NamingRulesPreviewSample {
                        sample: album,
                        matched_rule_index: None,
                        matched_rule_id: None,
                        matched_rule_label: None,
                        used_multi_disc: false,
                        path: None,
                        empty_name_parts: None,
                        fault: Some(fault.clone()),
                    };
                }
            };
            let matched_rule_index = selected
                .matched_rule_index
                .and_then(|idx| u32::try_from(idx).ok());
            let matched_rule_id = selected.matched_rule_id.map(str::to_owned);
            let matched_rule_label = selected.matched_rule_label.map(str::to_owned);
            let used_multi_disc = selected.used_multi_disc;
            let segments = match selected.template {
                Ok(segments) => segments,
                Err(fault) => {
                    return NamingRulesPreviewSample {
                        sample: album,
                        matched_rule_index,
                        matched_rule_id,
                        matched_rule_label,
                        used_multi_disc,
                        path: None,
                        empty_name_parts: None,
                        fault: Some(fault.clone()),
                    };
                }
            };
            let text = match script::render_compiled_text_with_budget(
                segments,
                &variables,
                &compat,
                &mut budget,
            ) {
                Ok(text) => text,
                Err(fault) => {
                    return NamingRulesPreviewSample {
                        sample: album,
                        matched_rule_index,
                        matched_rule_id,
                        matched_rule_label,
                        used_multi_disc,
                        path: None,
                        empty_name_parts: None,
                        fault: Some(plain_fault(fault)),
                    };
                }
            };
            let parts: Vec<String> = text.split('/').map(str::to_owned).collect();
            if parts.iter().any(String::is_empty) {
                return NamingRulesPreviewSample {
                    sample: album,
                    matched_rule_index,
                    matched_rule_id,
                    matched_rule_label,
                    used_multi_disc,
                    path: None,
                    empty_name_parts: Some(parts),
                    fault: Some(plain_fault(ScriptFault {
                        message: "A folder or file name comes out empty.".to_owned(),
                        line: 1,
                        column: 1,
                        path_too_long: false,
                    })),
                };
            }
            match script::finish_path(&text, &compat, "/music") {
                Ok(path) => NamingRulesPreviewSample {
                    sample: album,
                    matched_rule_index,
                    matched_rule_id,
                    matched_rule_label,
                    used_multi_disc,
                    path: Some(path),
                    empty_name_parts: None,
                    fault: None,
                },
                Err(fault) => NamingRulesPreviewSample {
                    sample: album,
                    matched_rule_index,
                    matched_rule_id,
                    matched_rule_label,
                    used_multi_disc,
                    path: None,
                    empty_name_parts: None,
                    fault: Some(plain_fault(fault)),
                },
            }
        })
        .collect();

    Ok(NamingRulesPreviewResponse {
        naming_fault: compiled_naming.err(),
        multi_disc_fault: compiled_multi_disc.and_then(Result::err),
        rule_faults,
        samples,
    })
}

/// Show `request`'s script against every example album.
pub fn preview(
    request: &ScriptPreviewRequest,
) -> Result<ScriptPreviewResponse, ScriptPreviewError> {
    if request.source.chars().count() > MAX_SOURCE_CHARACTERS {
        return Err(ScriptPreviewError::TooLong);
    }
    let tagging = request.kind == ScriptPreviewKind::Tagging;
    let checked = if tagging {
        check_tagging_language(&request.source)
    } else {
        check_naming_language(&request.source)
    };
    let known = if tagging {
        tagging_variables()
    } else {
        naming_variables()
    };
    let fault = checked.err().map(|fault| language_fault(fault, &known));
    let samples = ExampleAlbum::ALL
        .into_iter()
        .map(|album| {
            let example = example_track(album);
            let mut sample = if tagging {
                tagging_sample(&example, &request.source, fault.is_none())
            } else {
                naming_sample(&example, request, fault.is_none())
            };
            sample.sample = album;
            sample
        })
        .collect();
    Ok(ScriptPreviewResponse { fault, samples })
}

fn texts(variables: &Variables) -> BTreeMap<String, String> {
    variables
        .iter()
        .map(|(name, value)| (name.clone(), value.text()))
        .collect()
}

fn empty_sample(values: BTreeMap<String, String>) -> ScriptPreviewSample {
    ScriptPreviewSample {
        sample: ExampleAlbum::OneDisc,
        path: None,
        empty_name_parts: None,
        fault: None,
        tags: Vec::new(),
        values,
    }
}

fn naming_sample(
    example: &ExampleTrack,
    request: &ScriptPreviewRequest,
    compiles: bool,
) -> ScriptPreviewSample {
    let variables = example.variables();
    let mut sample = empty_sample(texts(&variables));
    if !compiles {
        return sample;
    }
    let compat = PathCompatibilitySettings::default();
    let text = match script::render_text(&request.source, &variables, &compat) {
        Ok(text) => text,
        Err(fault) => {
            sample.fault = Some(plain_fault(fault));
            return sample;
        }
    };
    let parts: Vec<String> = text.split('/').map(str::to_owned).collect();
    if parts.iter().any(String::is_empty) {
        sample.fault = Some(plain_fault(ScriptFault {
            message: "A folder or file name comes out empty.".to_owned(),
            line: 1,
            column: 1,
            path_too_long: false,
        }));
        sample.empty_name_parts = Some(parts);
        return sample;
    }
    let rendered = match request.kind {
        ScriptPreviewKind::ImportNaming => naming::render(&request.source, &variables, "/music"),
        _ => script::render_path(&request.source, &variables, &compat, "/music"),
    };
    match rendered {
        Ok(path) => sample.path = Some(path),
        Err(fault) => sample.fault = Some(plain_fault(fault)),
    }
    sample
}

fn tagging_sample(example: &ExampleTrack, source: &str, compiles: bool) -> ScriptPreviewSample {
    let mut before = release_tags(&example.release, &example.track);
    if !example.comment.is_empty() {
        before.insert("comment".to_owned(), vec![example.comment.to_owned()]);
    }
    let mut sample = empty_sample(texts(&profile::tagging_variables(
        &before,
        &Variables::new(),
    )));
    if !compiles {
        return sample;
    }
    let program = match script::compile_tagging(source) {
        Ok(program) => program,
        Err(fault) => {
            sample.fault = Some(plain_fault(fault));
            return sample;
        }
    };
    let mut after = before.clone();
    let refresh = |fields: &BTreeMap<String, Vec<String>>| {
        profile::tagging_variables(fields, &Variables::new())
    };
    if let Err(fault) = script::run_tagging(
        &program,
        &mut after,
        &BTreeSet::new(),
        &refresh,
        &mut script::Budget::default(),
    ) {
        sample.fault = Some(plain_fault(fault));
        return sample;
    }
    fold_script_names(&mut after, "", &mut Vec::new());
    after.retain(|_, values| !values.is_empty());
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    sample.tags = names
        .into_iter()
        .filter_map(|name| {
            let was = before.get(name).cloned().unwrap_or_default();
            let now = after.get(name).cloned().unwrap_or_default();
            (was != now).then(|| ScriptTagChange {
                name: name.clone(),
                before: was,
                after: now,
            })
        })
        .collect();
    sample
}

fn position(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn plain_fault(fault: ScriptFault) -> ScriptPreviewFault {
    ScriptPreviewFault {
        message: fault.message,
        line: position(fault.line),
        column: position(fault.column),
        suggestion: None,
    }
}

fn language_fault(fault: LanguageFault, known: &BTreeSet<&'static str>) -> ScriptPreviewFault {
    let suggestion = fault.unknown_name.and_then(|found| {
        closest(&found, known).map(|name| ScriptNameSuggestion {
            found,
            name: name.to_owned(),
        })
    });
    ScriptPreviewFault {
        suggestion,
        ..plain_fault(fault.fault)
    }
}

/// The known name a misspelt one is closest to: at most two edits away,
/// and fewer than half its letters.
fn closest<'a>(found: &str, known: &BTreeSet<&'a str>) -> Option<&'a str> {
    let found = found.to_lowercase();
    let limit = (found.chars().count().saturating_sub(1) / 2).min(2);
    known
        .iter()
        .map(|name| (edit_distance(&found, name), *name))
        .filter(|(distance, _)| *distance <= limit)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, name)| name)
}

/// Levenshtein distance, counted in characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.chars().enumerate() {
        let mut current = Vec::with_capacity(b.len() + 1);
        current.push(i + 1);
        for (j, right) in b.iter().enumerate() {
            let replace = previous[j] + usize::from(left != *right);
            current.push(replace.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_kernel::runtime_config::sections::ExtensionCase;

    #[test]
    fn preview_naming_rules_evaluates_all_eight_examples_extension_case_and_faults() {
        // Existing `script-preview` keeps exactly 3 samples.
        let legacy = preview(&ScriptPreviewRequest {
            kind: ScriptPreviewKind::Naming,
            source: "{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
        })
        .expect("script preview succeeds");
        assert_eq!(legacy.samples.len(), 3);

        // Full 8-example release-type matrix.
        let request = NamingRulesPreviewRequest {
            naming_source: "{sortname(primary_album_artist)}/{sortname(album)}/{track:02d} - {title}.{ext}"
                .to_owned(),
            multi_disc_source: Some(
                "{sortname(primary_album_artist)}/{sortname(album)}/{default(medium_format, \"Disc\")} - {disc:02d}/{track:02d} - {title}.{ext}"
                    .to_owned(),
            ),
            path_rules: vec![
                PathRule {
                    id: "rule-single-ep".to_owned(),
                    label: "Single or EP".to_owned(),
                    condition: "or(equals(primary_release_type, \"Single\"), equals(primary_release_type, \"EP\"))".to_owned(),
                    template: "{display_release_type}s/{albumartist}/{album} ({year})/{track:02d} - {title}.{ext}".to_owned(),
                    multi_disc_template: Some("   ".to_owned()),
                },
                PathRule {
                    id: "rule-live".to_owned(),
                    label: "Live album".to_owned(),
                    condition: "contains(secondary_release_types, \"Live\")".to_owned(),
                    template: "Live/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
                    multi_disc_template: Some(
                        "Live/{albumartist}/{album}/{default(medium_format, \"Disc\")} - {disc:02d}/{track:02d} - {title}.{ext}"
                            .to_owned(),
                    ),
                },
                PathRule {
                    id: "rule-demo".to_owned(),
                    label: "Demo".to_owned(),
                    condition: "contains(secondary_release_types, \"Demo\")".to_owned(),
                    template: "Demos/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
                    multi_disc_template: None,
                },
                PathRule {
                    id: "rule-ost".to_owned(),
                    label: "Soundtrack".to_owned(),
                    condition: "contains(secondary_release_types, \"Soundtrack\")".to_owned(),
                    template: "Soundtracks/{album}/{track:02d} - {title}.{ext}".to_owned(),
                    multi_disc_template: None,
                },
                PathRule {
                    id: "rule-comp".to_owned(),
                    label: "Compilation".to_owned(),
                    condition: "or(contains(secondary_release_types, \"Compilation\"), equals(compilation, \"1\"))".to_owned(),
                    template: "Compilations/{album}/{track:02d} - {artist} - {title}.{ext}".to_owned(),
                    multi_disc_template: None,
                },
            ],
            compatibility: Some(PathCompatibilitySettings {
                extension_case: ExtensionCase::Upper,
                ..PathCompatibilitySettings::default()
            }),
        };

        let response = preview_naming_rules(&request).expect("preview succeeds");
        assert!(response.naming_fault.is_none());
        assert!(response.multi_disc_fault.is_none());
        assert_eq!(response.rule_faults.len(), 5);
        assert!(response.rule_faults.iter().all(|f| {
            f.condition_fault.is_none()
                && f.template_fault.is_none()
                && f.multi_disc_fault.is_none()
        }));
        assert_eq!(response.samples.len(), 8);

        let by_album = |album: ExampleAlbum| {
            response
                .samples
                .iter()
                .find(|s| s.sample == album)
                .expect("sample present")
        };

        let one = by_album(ExampleAlbum::OneDisc);
        assert_eq!(one.matched_rule_index, None);
        assert!(!one.used_multi_disc);
        assert_eq!(
            one.path.as_deref(),
            Some("Radiohead/OK Computer/02 - Paranoid Android.FLAC")
        );

        let two = by_album(ExampleAlbum::TwoDiscs);
        assert_eq!(two.matched_rule_index, None);
        assert!(two.used_multi_disc);
        assert_eq!(
            two.path.as_deref(),
            Some(
                "Smashing Pumpkins, The/Mellon Collie and the Infinite Sadness/CD - 02/02 - Bodies.FLAC"
            )
        );

        let single = by_album(ExampleAlbum::Single);
        assert_eq!(single.matched_rule_index, Some(0));
        assert_eq!(single.matched_rule_id.as_deref(), Some("rule-single-ep"));
        assert!(!single.used_multi_disc);
        assert_eq!(
            single.path.as_deref(),
            Some("Singles/Radiohead/Creep (1992)/01 - Creep.FLAC")
        );

        let ep = by_album(ExampleAlbum::Ep);
        assert_eq!(ep.matched_rule_index, Some(0));
        assert_eq!(
            ep.path.as_deref(),
            Some("EPs/Radiohead/My Iron Lung (1994)/01 - My Iron Lung.FLAC")
        );

        let live = by_album(ExampleAlbum::Live);
        assert_eq!(live.matched_rule_index, Some(1));
        assert!(live.used_multi_disc);
        assert_eq!(
            live.path.as_deref(),
            Some("Live/Johnny Cash/At Folsom Prison/CD - 02/01 - Folsom Prison Blues.FLAC")
        );

        let demo = by_album(ExampleAlbum::Demo);
        assert_eq!(demo.matched_rule_index, Some(2));
        assert_eq!(
            demo.path.as_deref(),
            Some("Demos/Metallica/No Life 'til Leather/01 - Hit the Lights.FLAC")
        );

        let ost = by_album(ExampleAlbum::Soundtrack);
        assert_eq!(ost.matched_rule_index, Some(3));
        assert_eq!(
            ost.path.as_deref(),
            Some("Soundtracks/Blade Runner/01 - Main Titles.FLAC")
        );

        let comp = by_album(ExampleAlbum::Compilation);
        assert_eq!(comp.matched_rule_index, Some(4));
        assert_eq!(
            comp.path.as_deref(),
            Some("Compilations/Pebbles, Volume 1/01 - The Litter - Action Woman.FLAC")
        );

        // Duplicate draft rule IDs stay aligned 1:1 in `rule_faults`, uncompiled conditions
        // are skipped, and a matched rule's template compile fault only fails that sample.
        let faulty = preview_naming_rules(&NamingRulesPreviewRequest {
            naming_source: "{albumartist}/{album}/{track:02d}.{ext}".to_owned(),
            multi_disc_source: None,
            path_rules: vec![
                PathRule {
                    id: "dup".to_owned(),
                    label: "Broken cond".to_owned(),
                    condition: "equals(bad_var, \"1\")".to_owned(),
                    template: "{album}/{title}.{ext}".to_owned(),
                    multi_disc_template: None,
                },
                PathRule {
                    id: "dup".to_owned(),
                    label: "Broken single template".to_owned(),
                    condition: "equals(primary_release_type, \"Single\")".to_owned(),
                    template: "Singles/{titel}.{ext}".to_owned(),
                    multi_disc_template: None,
                },
            ],
            compatibility: None,
        })
        .expect("faulty draft still returns 200 payload");
        assert_eq!(faulty.rule_faults.len(), 2);
        assert_eq!(faulty.rule_faults[0].id, "dup");
        assert!(faulty.rule_faults[0].condition_fault.is_some());
        assert_eq!(faulty.rule_faults[1].id, "dup");
        assert!(faulty.rule_faults[1].condition_fault.is_none());
        assert_eq!(
            faulty.rule_faults[1]
                .template_fault
                .as_ref()
                .and_then(|f| f.suggestion.as_ref())
                .map(|s| s.name.as_str()),
            Some("title")
        );
        let faulty_single = faulty
            .samples
            .iter()
            .find(|s| s.sample == ExampleAlbum::Single)
            .expect("single");
        assert_eq!(faulty_single.matched_rule_index, Some(1));
        assert!(faulty_single.path.is_none());
        assert!(faulty_single.fault.is_some());
        let faulty_album = faulty
            .samples
            .iter()
            .find(|s| s.sample == ExampleAlbum::OneDisc)
            .expect("one disc");
        assert!(faulty_album.fault.is_none());
        assert!(faulty_album.path.is_some());

        // Reject invalid compatibility and >100 rules.
        let bad_compat = preview_naming_rules(&NamingRulesPreviewRequest {
            naming_source: "{albumartist}/{title}.{ext}".to_owned(),
            multi_disc_source: None,
            path_rules: Vec::new(),
            compatibility: Some(PathCompatibilitySettings {
                separator_replacement: "/".to_owned(),
                ..PathCompatibilitySettings::default()
            }),
        })
        .expect_err("invalid separator replacement refused");
        assert!(matches!(
            bad_compat,
            NamingRulesPreviewError::InvalidCompatibility(_)
        ));

        let too_many = preview_naming_rules(&NamingRulesPreviewRequest {
            naming_source: "{albumartist}/{title}.{ext}".to_owned(),
            multi_disc_source: None,
            path_rules: vec![PathRule::default(); 101],
            compatibility: None,
        })
        .expect_err(">100 rules refused");
        assert_eq!(too_many, NamingRulesPreviewError::TooManyRules);
    }
}

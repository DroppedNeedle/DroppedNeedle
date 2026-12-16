//! Health's Fix button knows the page of every settings section.

use std::collections::BTreeSet;

use regex::Regex;

use crate::common::sources::{server_dir, workspace_sources};

const FIX_MAP_FILE: &str = "frontend/src/lib/features/health/components/problemText.ts";

/// A section the server reports as unreadable is named by its `KEY`, and
/// Health links it to the page in `SECTION_FIX`. Every section has an
/// entry and every entry is a section, so a new or renamed section cannot
/// send Fix to the wrong page.
#[test]
fn every_settings_section_has_a_fix_page() {
    let key = Regex::new(r#"const KEY: &'static str = "([^"]+)";"#).unwrap();
    let sections: BTreeSet<String> = workspace_sources()
        .iter()
        .filter(|source| source.path.starts_with("kernel/src/runtime_config/"))
        .flat_map(|source| {
            key.captures_iter(&source.text)
                .map(|found| found[1].to_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(sections.len() > 20, "the section keys are found");

    let repo = server_dir()
        .parent()
        .expect("the repository root")
        .to_owned();
    let text = std::fs::read_to_string(repo.join(FIX_MAP_FILE)).expect("the fix map reads");
    let start = text
        .find("const SECTION_FIX")
        .expect("problemText.ts declares SECTION_FIX");
    let end = start + text[start..].find("\n};").expect("SECTION_FIX ends");
    let entry = Regex::new(r"(?m)^\t(\w+):").unwrap();
    let pages: BTreeSet<String> = entry
        .captures_iter(&text[start..end])
        .map(|found| found[1].to_owned())
        .collect();

    let missing: Vec<_> = sections.difference(&pages).collect();
    let unknown: Vec<_> = pages.difference(&sections).collect();
    assert!(
        missing.is_empty() && unknown.is_empty(),
        "{FIX_MAP_FILE} SECTION_FIX is out of step with the settings sections.\n\
         Sections with no page: {missing:?}\nEntries with no section: {unknown:?}"
    );
}

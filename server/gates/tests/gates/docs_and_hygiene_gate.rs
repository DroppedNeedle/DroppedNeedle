//! Fast zero-compile checks for documentation integrity, module headers, and
//! production file sizes.
//!
//! 1. `no_new_monoliths_past_1200`: strict per-file production line ceiling
//!    ratchet preventing any new Rust or frontend production file from
//!    crossing 1,200 lines, blocking growth past any listed ceiling, and
//!    auto-retiring listed files once removed or shrunk to `<= 1,200` lines.
//! 2. `docs_links_urls_and_breadcrumbs_hold`: verifies relative markdown links
//!    and GitHub heading anchors, `docs/README.md` coverage, frontend
//!    `docsUrl(...)` targets, absence of `U+2014` em-dashes, and absence of
//!    retired `Settings > <moved>` or Library Management Scanning breadcrumbs.
//! 3. `every_rust_module_has_inner_doc`: zero-allowlist gate requiring every
//!    non-test shipping Rust file to carry a `//!` header within its first 15
//!    lines.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use regex::Regex;

use crate::common::sources::{Source, server_dir, workspace_sources};

const MONOLITH_LIMIT: usize = 1_200;
const INNER_DOC_SCAN_LINES: usize = 15;
const SETTINGS_PAGES_FILE: &str = "frontend/src/lib/features/settings/state/settingsPages.ts";
const DOCS_URL_DEF_FILE: &str = "frontend/src/lib/ui/docsUrl.ts";

/// Per-file production line ceiling for an existing monolith above
/// [`MONOLITH_LIMIT`]. Ceilings are locked to exact measured production line
/// counts and ratcheted down as files are split or retired.
struct MonolithCeiling {
    path: &'static str,
    max_prod_lines: usize,
    why: &'static str,
}

/// Strict per-file ceiling table for remaining Rust shipping files exceeding
/// 1,200 production lines (inline `#[cfg(test)] mod { ... }` blocks excluded).
/// Kept strictly sorted by `path` with zero headroom slack. Any file growing
/// past `max_prod_lines`, shrinking to `<= 1,200` lines, or disappearing fails.
const RUST_MONOLITH_CEILINGS: &[MonolithCeiling] = &[
    MonolithCeiling {
        path: "acquire/src/requests/service/intake.rs",
        max_prod_lines: 1_208,
        why: "cohesive request intake and duplicate-attachment engine",
    },
    MonolithCeiling {
        path: "catalog/src/local/sql/mod.rs",
        max_prod_lines: 1_283,
        why: "pure declarative sql! catalog for local library queries",
    },
    MonolithCeiling {
        path: "library/src/contrib/service.rs",
        max_prod_lines: 1_295,
        why: "cohesive MusicBrainz contribution draft and submission service",
    },
    MonolithCeiling {
        path: "library/src/identity/sql.rs",
        max_prod_lines: 1_766,
        why: "pure declarative sql! catalog for identity commands",
    },
    MonolithCeiling {
        path: "library/src/import/mod.rs",
        max_prod_lines: 3_304,
        why: "deferred for active library organization work",
    },
    MonolithCeiling {
        path: "library/src/loops.rs",
        max_prod_lines: 1_260,
        why: "cohesive library background loop wiring and tick scheduling",
    },
    MonolithCeiling {
        path: "library/src/management/automatic.rs",
        max_prod_lines: 1_356,
        why: "cohesive automatic album management policy engine",
    },
    MonolithCeiling {
        path: "library/src/management/genre.rs",
        max_prod_lines: 1_353,
        why: "cohesive genre projection and mapping rule engine",
    },
    MonolithCeiling {
        path: "library/src/management/models.rs",
        max_prod_lines: 1_303,
        why: "cohesive management job and preview data model definitions",
    },
    MonolithCeiling {
        path: "library/src/management/planner.rs",
        max_prod_lines: 4_072,
        why: "deferred for active library organization work",
    },
    MonolithCeiling {
        path: "library/src/management/settings/normalize.rs",
        max_prod_lines: 1_238,
        why: "cohesive management settings normalization and validation engine",
    },
    MonolithCeiling {
        path: "library/src/management/settings/presets.rs",
        max_prod_lines: 1_324,
        why: "cohesive built-in management preset catalog and migration rules",
    },
    MonolithCeiling {
        path: "library/src/management/sql.rs",
        max_prod_lines: 2_042,
        why: "pure declarative sql! catalog for management jobs and undo",
    },
    MonolithCeiling {
        path: "library/src/policy.rs",
        max_prod_lines: 1_240,
        why: "cohesive library policy normalization and impact analysis engine",
    },
    MonolithCeiling {
        path: "library/src/removal/mod.rs",
        max_prod_lines: 1_550,
        why: "deferred for active library scan/removal work",
    },
    MonolithCeiling {
        path: "library/src/repairs/store.rs",
        max_prod_lines: 1_214,
        why: "cohesive repair job SQL store and snapshot queries",
    },
    MonolithCeiling {
        path: "library/src/scan/coordinator.rs",
        max_prod_lines: 2_231,
        why: "deferred for active library scan/removal work",
    },
    MonolithCeiling {
        path: "library/src/scan/sql.rs",
        max_prod_lines: 1_713,
        why: "pure declarative sql! catalog for scan runs and clean-up",
    },
    MonolithCeiling {
        path: "library/src/scan/sqlite_store/runs.rs",
        max_prod_lines: 1_498,
        why: "deferred for active library scan/removal work",
    },
    MonolithCeiling {
        path: "library/src/scan/walk.rs",
        max_prod_lines: 1_981,
        why: "deferred for active library scan/removal work",
    },
    MonolithCeiling {
        path: "library/src/wiring.rs",
        max_prod_lines: 1_694,
        why: "cohesive library setup wiring bundle",
    },
    MonolithCeiling {
        path: "plugins/src/process.rs",
        max_prod_lines: 1_283,
        why: "cohesive plugin subprocess supervisor and JSON-RPC loop",
    },
    MonolithCeiling {
        path: "src/layouts/validate.rs",
        max_prod_lines: 1_212,
        why: "cohesive page layout document validator and decoder",
    },
    MonolithCeiling {
        path: "tool/src/import/validate.rs",
        max_prod_lines: 1_359,
        why: "cohesive standalone export validator and taxonomy",
    },
];

/// Strict per-file ceiling table for frontend production files exceeding 1,200
/// lines. Empty: zero frontend files may exceed 1,200 lines.
const FRONTEND_MONOLITH_CEILINGS: &[MonolithCeiling] = &[];

/// `docsUrl(...)` slugs that live on the website (`DroppedNeedle-Landing`)
/// rather than in this repository's `docs/` directory. Entries fail as stale
/// if a matching `docs/<slug>.md` is added locally or if no caller references
/// the slug anymore.
const WEBSITE_ONLY_DOCS_SLUGS: &[(&str, &str)] = &[(
    "choose-a-musicbrainz-source",
    "website-only guide in DroppedNeedle-Landing linked by musicBrainzSourceCopy.ts",
)];

/// Explicit third-party-app UI sentences that mention a `Settings > <name>`
/// path colliding with a retired DroppedNeedle tab name. Stale entries fail.
const THIRD_PARTY_SETTINGS_CONTEXTS: &[(&str, &str)] = &[(
    "docs/download-clients.md",
    "NZBGet takes its URL and the control username and password from Settings > Security",
)];

fn repo_root() -> PathBuf {
    server_dir()
        .parent()
        .expect("repository root above server/")
        .to_path_buf()
}

fn rel_slash(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .expect("path under base")
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Production line count of a Rust source file: total lines minus inline
/// `#[cfg(test)] mod ... { ... }` blocks stripped by `Source::shipping_code()`.
fn prod_line_count(source: &Source) -> usize {
    let raw = source.text.lines().count();
    if raw == 0 || !source.text.contains("#[cfg(test)]") {
        return raw;
    }
    let code = source.code();
    let ship = source.shipping_code();
    let code_lines: Vec<&str> = code.split('\n').collect();
    let ship_lines: Vec<&str> = ship.split('\n').collect();
    let mut inline_test_lines = 0usize;
    let mut i = 0usize;
    while i < ship_lines.len() {
        if code_lines[i].trim() == "#[cfg(test)]" && ship_lines[i].is_empty() {
            let mut last_diff = i;
            let mut j = i + 1;
            while j < ship_lines.len() && ship_lines[j].is_empty() {
                if code_lines[j].trim() == "#[cfg(test)]" {
                    break;
                }
                if !code_lines[j].is_empty() {
                    last_diff = j;
                }
                j += 1;
            }
            inline_test_lines += last_diff - i + 1;
            i = last_diff + 1;
        } else {
            i += 1;
        }
    }
    raw.saturating_sub(inline_test_lines)
}

fn frontend_prod_files(repo: &Path) -> Vec<(String, String)> {
    let mut pending = vec![repo.join("frontend/src")];
    let mut files = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("frontend/src lists") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("ts" | "js" | "svelte")
            ) {
                continue;
            }
            let rel = rel_slash(repo, &path);
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if rel.starts_with("frontend/src/lib/test/")
                || name == "openapi.d.ts"
                || name.contains(".spec.")
                || name.contains(".test.")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("frontend source reads");
            files.push((rel, text));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn check_monolith_ceilings(
    label: &str,
    files: &[(String, usize)],
    ceilings: &[MonolithCeiling],
    limit: usize,
) -> Vec<String> {
    let mut wrong = Vec::new();
    for pair in ceilings.windows(2) {
        if pair[0].path >= pair[1].path {
            wrong.push(format!(
                "{label} ceilings are not strictly sorted/unique around '{}' and '{}'",
                pair[0].path, pair[1].path
            ));
        }
    }

    let mut ceiling_map: BTreeMap<&str, &MonolithCeiling> = BTreeMap::new();
    for entry in ceilings {
        if entry.max_prod_lines <= limit {
            wrong.push(format!(
                "{}: listed in {label} with max_prod_lines {} (must be > {limit})",
                entry.path, entry.max_prod_lines
            ));
        }
        if entry.why.trim().is_empty() {
            wrong.push(format!(
                "{}: listed in {label} with an empty why reason",
                entry.path
            ));
        }
        if ceiling_map.insert(entry.path, entry).is_some()
            && !ceilings
                .windows(2)
                .any(|pair| pair[0].path == entry.path && pair[1].path == entry.path)
        {
            wrong.push(format!(
                "{label} ceilings contain duplicate path '{}'",
                entry.path
            ));
        }
    }

    let mut file_map: BTreeMap<&str, usize> = BTreeMap::new();
    for (path, lines) in files {
        file_map.insert(path.as_str(), *lines);
        if *lines > limit {
            match ceiling_map.get(path.as_str()) {
                Some(ceiling) => {
                    if *lines > ceiling.max_prod_lines {
                        wrong.push(format!(
                            "{path}: {lines} prod lines exceeds ceiling {} ({}); split the module rather than raising its ceiling",
                            ceiling.max_prod_lines, ceiling.why
                        ));
                    }
                }
                None => {
                    wrong.push(format!(
                        "{path}: {lines} prod lines exceeds {limit}-line limit; split the file instead of adding a new monolith"
                    ));
                }
            }
        }
    }

    for entry in ceilings {
        match file_map.get(entry.path) {
            None => wrong.push(format!(
                "{}: listed in {label}, but no longer exists; remove the stale entry ({})",
                entry.path, entry.why
            )),
            Some(&lines) if lines <= limit => wrong.push(format!(
                "{}: listed in {label}, but is now {lines} prod lines (<= {limit}); remove the stale entry ({})",
                entry.path, entry.why
            )),
            Some(_) => {}
        }
    }
    wrong
}

/// No new Rust or frontend production file may cross 1,200 lines, no listed
/// monolith may exceed its locked production line ceiling, and any listed file
/// that disappears or shrinks to `<= 1,200` lines must be retired immediately.
#[test]
fn no_new_monoliths_past_1200() {
    let rust_files: Vec<(String, usize)> = workspace_sources()
        .into_iter()
        .filter(|source| !source.is_unit_test_file() && !source.is_test_support_file())
        .map(|source| {
            let lines = prod_line_count(&source);
            (source.path, lines)
        })
        .collect();
    assert!(
        rust_files.len() > 500,
        "workspace walk found too few shipping Rust files: {}",
        rust_files.len()
    );

    let repo = repo_root();
    let fe_files: Vec<(String, usize)> = frontend_prod_files(&repo)
        .into_iter()
        .map(|(path, text)| {
            let lines = text.lines().count();
            (path, lines)
        })
        .collect();
    assert!(
        fe_files.len() > 100,
        "frontend walk found too few production files: {}",
        fe_files.len()
    );

    let mut wrong = check_monolith_ceilings(
        "RUST_MONOLITH_CEILINGS",
        &rust_files,
        RUST_MONOLITH_CEILINGS,
        MONOLITH_LIMIT,
    );
    wrong.extend(check_monolith_ceilings(
        "FRONTEND_MONOLITH_CEILINGS",
        &fe_files,
        FRONTEND_MONOLITH_CEILINGS,
        MONOLITH_LIMIT,
    ));
    assert!(
        wrong.is_empty(),
        "monolith gate failed:\n{}",
        wrong.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Documentation links, `docsUrl(...)`, em-dashes, and retired breadcrumbs
// ---------------------------------------------------------------------------

fn doc_paths(repo: &Path) -> Vec<PathBuf> {
    let mut paths = vec![
        repo.join("README.md"),
        repo.join("PLUGINS.md"),
        repo.join("CONTRIBUTING.md"),
    ];
    let mut docs_md: Vec<PathBuf> = std::fs::read_dir(repo.join("docs"))
        .expect("docs/ lists")
        .filter_map(|entry| {
            let path = entry.expect("docs entry").path();
            (path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md"))
                .then_some(path)
        })
        .collect();
    docs_md.sort();
    paths.extend(docs_md);
    paths
}

fn fence_toggle(line: &str, fence: &mut Option<(char, usize)>) -> bool {
    let trimmed = line.trim_start();
    if let Some((fch, flen)) = *fence {
        let run = trimmed.chars().take_while(|&c| c == fch).count();
        if run >= flen && trimmed[run..].trim().is_empty() {
            *fence = None;
        }
        return true;
    }
    let Some(ch) = trimmed.chars().next().filter(|&c| c == '`' || c == '~') else {
        return false;
    };
    let run = trimmed.chars().take_while(|&c| c == ch).count();
    if run >= 3 && (ch == '~' || !trimmed[run..].contains('`')) {
        *fence = Some((ch, run));
        return true;
    }
    false
}

/// Replace inline `[label](url)` spans in a heading with `label` without regex.
fn strip_heading_links(heading: &str) -> String {
    let mut out = String::with_capacity(heading.len());
    let mut rest = heading.trim();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find("](")
            && let Some(end_paren) = after_open[close + 2..].find(')')
        {
            out.push_str(&after_open[..close]);
            rest = &after_open[close + 2 + end_paren + 1..];
            continue;
        }
        out.push('[');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn github_slug(heading: &str) -> String {
    let plain = strip_heading_links(heading);
    let mut slug = String::new();
    for c in plain.to_lowercase().chars() {
        if c.is_alphanumeric() || c == '-' || c == '_' {
            slug.push(c);
        } else if c == ' ' {
            slug.push('-');
        }
    }
    slug
}

fn parse_markdown_headings(text: &str) -> BTreeSet<String> {
    let mut slugs = BTreeSet::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut fence = None;
    for line in text.lines() {
        if fence_toggle(line, &mut fence) {
            continue;
        }
        let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 3 {
            continue;
        }
        let rest = &line[leading_spaces..];
        let hashes = rest.bytes().take_while(|&b| b == b'#').count();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        let after = &rest[hashes..];
        if !after.is_empty() && !after.starts_with(' ') && !after.starts_with('\t') {
            continue;
        }
        let mut title = after.trim();
        let trimmed_hashes = title.trim_end_matches('#');
        if trimmed_hashes.len() < title.len()
            && (trimmed_hashes.is_empty()
                || trimmed_hashes.ends_with(' ')
                || trimmed_hashes.ends_with('\t'))
        {
            title = trimmed_hashes.trim_end();
        }
        let base = github_slug(title);
        if base.is_empty() {
            continue;
        }
        if !counts.contains_key(&base) && !slugs.contains(&base) {
            slugs.insert(base.clone());
            counts.insert(base, 1);
        } else {
            let next = counts.entry(base.clone()).or_insert(1);
            loop {
                let candidate = format!("{base}-{}", *next);
                *next += 1;
                if slugs.insert(candidate) {
                    break;
                }
            }
        }
    }
    slugs
}

fn strip_inline_code(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut j = i;
            while j < bytes.len() && bytes[j] == b'`' {
                j += 1;
            }
            let tick_len = j - i;
            let mut search = j;
            let mut found = None;
            while search < bytes.len() {
                if bytes[search] == b'`' {
                    let mut end = search;
                    while end < bytes.len() && bytes[end] == b'`' {
                        end += 1;
                    }
                    if end - search == tick_len {
                        found = Some(end);
                        break;
                    }
                    search = end;
                } else {
                    search += 1;
                }
            }
            if let Some(end) = found {
                i = end;
                continue;
            }
            out.push_str(&line[i..j]);
            i = j;
        } else {
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn has_url_scheme(target: &str) -> bool {
    let Some((scheme, _)) = target.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn extract_relative_markdown_links(text: &str) -> Vec<(usize, bool, String)> {
    let mut links = Vec::new();
    let mut fence = None;
    for (idx, line) in text.lines().enumerate() {
        if fence_toggle(line, &mut fence) {
            continue;
        }
        let cleaned = strip_inline_code(line);
        let bytes = cleaned.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            let is_image = bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[');
            let open_bracket = if is_image {
                i + 1
            } else if bytes[i] == b'[' {
                i
            } else {
                i += 1;
                continue;
            };
            let mut j = open_bracket + 1;
            let mut bracket_depth = 1usize;
            while j < bytes.len() && bracket_depth > 0 {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'[' {
                    bracket_depth += 1;
                } else if bytes[j] == b']' {
                    bracket_depth -= 1;
                }
                j += 1;
            }
            if bracket_depth != 0 || bytes.get(j) != Some(&b'(') {
                i = open_bracket + 1;
                continue;
            }
            let dest_start = j + 1;
            let mut k = dest_start;
            let mut paren_depth = 1usize;
            while k < bytes.len() && paren_depth > 0 {
                if bytes[k] == b'\\' && k + 1 < bytes.len() {
                    k += 2;
                    continue;
                }
                if bytes[k] == b'(' {
                    paren_depth += 1;
                } else if bytes[k] == b')' {
                    paren_depth -= 1;
                }
                k += 1;
            }
            if paren_depth != 0 {
                i = open_bracket + 1;
                continue;
            }
            let raw = cleaned[dest_start..k - 1].trim();
            let target = if let Some(rest) = raw.strip_prefix('<') {
                rest.split_once('>').map_or(raw, |(inner, _)| inner.trim())
            } else {
                raw.split_whitespace().next().unwrap_or("")
            };
            if !target.is_empty() && !has_url_scheme(target) {
                links.push((idx + 1, is_image, target.to_owned()));
            }
            i = k;
        }
    }
    links
}

fn check_markdown_anchor(
    source_rel: &str,
    lineno: usize,
    target: &str,
    target_rel: &str,
    anchor: &str,
    headings: &BTreeSet<String>,
    wrong: &mut Vec<String>,
) {
    if !headings.contains(anchor) {
        wrong.push(format!(
            "{source_rel}:{lineno}: broken anchor '{target}' (heading '#{anchor}' not found in {target_rel})"
        ));
    }
}

fn normalize_path(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    Some(out)
}

/// Advance past a `'...'`, `"..."`, or `` `...` `` string starting at `chars[i]`.
fn skip_js_string(chars: &[char], mut i: usize) -> usize {
    let quote = chars[i];
    i += 1;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            i += 2;
            continue;
        }
        if chars[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    i
}

fn strip_js_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            out.push_str("  ");
            i += 2;
            while i < chars.len() {
                if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    out.push_str("  ");
                    i += 2;
                    break;
                }
                out.push(if chars[i] == '\n' { '\n' } else { ' ' });
                i += 1;
            }
            continue;
        }
        if c == '\'' || c == '"' {
            let quote = c;
            out.push(c);
            i += 1;
            while i < chars.len() && chars[i] != '\n' {
                let ch = chars[i];
                out.push(ch);
                i += 1;
                if ch == '\\' && i < chars.len() && chars[i] != '\n' {
                    out.push(chars[i]);
                    i += 1;
                } else if ch == quote {
                    break;
                }
            }
            continue;
        }
        if c == '`' {
            let end = skip_js_string(&chars, i);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Strip comments from a `.ts`, `.js`, or `.svelte` file while keeping line
/// numbers intact. For `.svelte`, JS comment stripping runs inside `<script>`
/// blocks and HTML `<!-- ... -->` comments are stripped outside `<script>`,
/// avoiding false string matches on apostrophes in markup prose.
fn strip_frontend_comments(text: &str, is_svelte: bool) -> String {
    if !is_svelte {
        return strip_js_comments(text);
    }
    let script_re = Regex::new(r"(?is)(<script\b[^>]*>)(.*?)(</script>)").unwrap();
    let html_comment_re = Regex::new(r"(?s)<!--.*?-->").unwrap();
    let blank_html = |chunk: &str| -> String {
        html_comment_re
            .replace_all(chunk, |m: &regex::Captures<'_>| {
                m[0].chars()
                    .map(|c| if c == '\n' { '\n' } else { ' ' })
                    .collect::<String>()
            })
            .into_owned()
    };

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for cap in script_re.captures_iter(text) {
        let whole = cap.get(0).unwrap();
        out.push_str(&blank_html(&text[cursor..whole.start()]));
        out.push_str(&cap[1]);
        out.push_str(&strip_js_comments(&cap[2]));
        out.push_str(&cap[3]);
        cursor = whole.end();
    }
    out.push_str(&blank_html(&text[cursor..]));
    out
}

#[derive(Debug, PartialEq, Eq)]
struct DocsUrlCall {
    line: usize,
    slug_expr: String,
    slugs: Option<Vec<String>>,
    anchors: Option<Vec<String>>,
}

fn is_js_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn split_top_level_args(args: &str) -> Vec<String> {
    let chars: Vec<char> = args.chars().collect();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if matches!(c, '\'' | '"' | '`') {
            i = skip_js_string(&chars, i);
            continue;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(chars[start..i].iter().collect::<String>().trim().to_owned());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail: String = chars[start..].iter().collect();
    if !tail.trim().is_empty() {
        parts.push(tail.trim().to_owned());
    }
    parts
}

fn unwrap_outer_parens(mut s: &str) -> &str {
    loop {
        s = s.trim();
        if !s.starts_with('(') || !s.ends_with(')') {
            return s;
        }
        let chars: Vec<char> = s.chars().collect();
        let mut depth = 0usize;
        let mut i = 0usize;
        let mut wraps_whole = true;
        while i < chars.len() {
            let c = chars[i];
            if matches!(c, '\'' | '"' | '`') {
                i = skip_js_string(&chars, i);
                continue;
            }
            if c == '(' {
                depth += 1;
            } else if c == ')' {
                depth = depth.saturating_sub(1);
                if depth == 0 && i + 1 < chars.len() {
                    wraps_whole = false;
                    break;
                }
            }
            i += 1;
        }
        if wraps_whole && depth == 0 {
            s = &s[1..s.len() - 1];
        } else {
            return s;
        }
    }
}

fn parse_js_string_literal(expr: &str) -> Option<String> {
    let s = expr.trim();
    let quote = s.chars().next()?;
    if !matches!(quote, '\'' | '"' | '`') {
        return None;
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() < 2 || *chars.last()? != quote {
        return None;
    }
    let mut out = String::new();
    let mut i = 1;
    while i + 1 < chars.len() {
        let c = chars[i];
        if c == '\\' {
            if i + 2 >= chars.len() {
                return None;
            }
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == quote || (quote == '`' && c == '$' && chars.get(i + 1) == Some(&'{')) {
            return None;
        }
        out.push(c);
        i += 1;
    }
    Some(out)
}

/// Split a top-level `cond ? then_expr : else_expr`, returning
/// `Some((then_expr, else_expr))` while ignoring `cond` (so literals inside
/// `mode === 'mirror'` are never mistaken for docs slugs).
fn split_top_level_ternary(expr: &str) -> Option<(String, String)> {
    let chars: Vec<char> = expr.chars().collect();
    let mut depth = 0usize;
    let mut q_idx = None;
    let mut ternary_depth = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if matches!(c, '\'' | '"' | '`') {
            i = skip_js_string(&chars, i);
            continue;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '?' if depth == 0 => {
                if matches!(chars.get(i + 1), Some('.' | '?')) {
                    i += 2;
                    continue;
                }
                if q_idx.is_none() {
                    q_idx = Some(i);
                } else {
                    ternary_depth += 1;
                }
            }
            ':' if depth == 0 && q_idx.is_some() => {
                if ternary_depth == 0 {
                    let q = q_idx.unwrap();
                    return Some((
                        chars[q + 1..i].iter().collect(),
                        chars[i + 1..].iter().collect(),
                    ));
                }
                ternary_depth -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Extract every string literal value an expression can evaluate to, resolving
/// parenthesized expressions and nested ternaries while ignoring ternary
/// conditions. Returns `None` if any branch is dynamic.
fn extract_expression_literals(expr: &str) -> Option<Vec<String>> {
    let s = unwrap_outer_parens(expr);
    if s == "undefined" || s == "null" {
        return Some(Vec::new());
    }
    if let Some(lit) = parse_js_string_literal(s) {
        return Some(vec![lit]);
    }
    if let Some((then_expr, else_expr)) = split_top_level_ternary(s) {
        let mut values = extract_expression_literals(&then_expr)?;
        values.extend(extract_expression_literals(&else_expr)?);
        return Some(values);
    }
    None
}

fn preceded_by_keyword(chars: &[char], pos: usize, kw: &[char]) -> bool {
    let mut end = pos;
    while end > 0 && chars[end - 1].is_whitespace() {
        end -= 1;
    }
    end >= kw.len()
        && chars[end - kw.len()..end] == *kw
        && (end == kw.len() || !is_js_ident(chars[end - kw.len() - 1]))
}

fn extract_docs_url_calls(text: &str, is_svelte: bool) -> Vec<DocsUrlCall> {
    if !text.contains("docsUrl") {
        return Vec::new();
    }
    let cleaned = strip_frontend_comments(text, is_svelte);
    let chars: Vec<char> = cleaned.chars().collect();
    let needle: Vec<char> = "docsUrl".chars().collect();
    let fn_kw: Vec<char> = "function".chars().collect();
    let mut calls = Vec::new();
    let mut line = 1usize;
    let mut i = 0usize;

    while i < chars.len() {
        if chars[i] == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if i + needle.len() <= chars.len() && chars[i..i + needle.len()] == needle[..] {
            let boundary_before = !i
                .checked_sub(1)
                .map(|p| chars[p])
                .is_some_and(|c| is_js_ident(c) || c == '.');
            let is_decl = preceded_by_keyword(&chars, i, &fn_kw);
            let mut j = i + needle.len();
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if boundary_before && !is_decl && chars.get(j) == Some(&'(') {
                let call_line = line;
                let arg_start = j + 1;
                let mut k = arg_start;
                let mut depth = 1usize;
                while k < chars.len() && depth > 0 {
                    let c = chars[k];
                    if matches!(c, '\'' | '"' | '`') {
                        k = skip_js_string(&chars, k);
                        continue;
                    }
                    match c {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                if depth == 0 {
                    let raw_args: String = chars[arg_start..k - 1].iter().collect();
                    let args = split_top_level_args(&raw_args);
                    let slug_expr = args.first().cloned().unwrap_or_default();
                    let slugs = if slug_expr.is_empty() {
                        None
                    } else {
                        extract_expression_literals(&slug_expr).filter(|v| !v.is_empty())
                    };
                    let anchors = args
                        .get(1)
                        .and_then(|expr| extract_expression_literals(expr))
                        .filter(|v| !v.is_empty());
                    calls.push(DocsUrlCall {
                        line: call_line,
                        slug_expr,
                        slugs,
                        anchors,
                    });
                }
            }
        }
        i += 1;
    }
    calls
}

fn validate_docs_url_call(
    rel: &str,
    call: &DocsUrlCall,
    docs_by_slug: &BTreeMap<String, BTreeSet<String>>,
    website_only: &BTreeMap<&str, usize>,
    website_only_used: &mut [bool],
    wrong: &mut Vec<String>,
) {
    let Some(slugs) = &call.slugs else {
        wrong.push(format!(
            "{rel}:{}: docsUrl slug '{}' must be a string literal or ternary of literals",
            call.line, call.slug_expr
        ));
        return;
    };
    for slug in slugs {
        if let Some(headings) = docs_by_slug.get(slug.as_str()) {
            if let Some(anchors) = &call.anchors {
                for anchor in anchors {
                    if !headings.contains(anchor) {
                        wrong.push(format!(
                            "{rel}:{}: docsUrl('{slug}', '{anchor}') heading '#{anchor}' not found in docs/{slug}.md",
                            call.line
                        ));
                    }
                }
            }
        } else if let Some(&idx) = website_only.get(slug.as_str()) {
            website_only_used[idx] = true;
        } else {
            wrong.push(format!(
                "{rel}:{}: docsUrl slug '{slug}' has no docs/{slug}.md",
                call.line
            ));
        }
    }
}

fn parse_retired_settings_keys(settings_pages_ts: &str) -> Vec<String> {
    let key_re = Regex::new(r"(?m)^\s*(?:'([^']+)'|([A-Za-z0-9_]+)):").unwrap();
    let extract_block = |decl: &str| -> Vec<String> {
        let start = settings_pages_ts
            .find(decl)
            .unwrap_or_else(|| panic!("{SETTINGS_PAGES_FILE} declares {decl}"));
        let end = start
            + settings_pages_ts[start..]
                .find("\n};")
                .unwrap_or_else(|| panic!("{decl} ends in {SETTINGS_PAGES_FILE}"));
        key_re
            .captures_iter(&settings_pages_ts[start..end])
            .map(|cap| {
                cap.get(1)
                    .or_else(|| cap.get(2))
                    .expect("key group")
                    .as_str()
                    .to_owned()
            })
            .collect()
    };

    let mut keys = extract_block("const MOVED");
    assert!(
        keys.len() >= 20,
        "expected >= 20 MOVED keys in {SETTINGS_PAGES_FILE}, got {}",
        keys.len()
    );
    let on_profile = extract_block("const ON_PROFILE");
    assert!(
        !on_profile.is_empty(),
        "expected ON_PROFILE keys in {SETTINGS_PAGES_FILE}"
    );
    keys.extend(on_profile);
    keys
}

fn build_retired_settings_regex(keys: &[String]) -> Regex {
    let alts: Vec<String> = keys
        .iter()
        .map(|key| {
            if key == "lastfm" {
                r"last\.?fm".to_owned()
            } else {
                regex::escape(key).replace(r"\-", r"[\s-]+")
            }
        })
        .collect();
    Regex::new(&format!(
        r"(?i)\bSettings\s*>\s*(?:\*\*)?(?:{})(?:\*\*)?(?:\b|$)",
        alts.join("|")
    ))
    .unwrap()
}

fn retired_scanning_regex() -> Regex {
    Regex::new(
        r"(?i)(?:Scanning\s+tab\s+of\s+Library\s+Management|Library\s+Management\s*>\s*Scanning)\b",
    )
    .unwrap()
}

fn third_party_prefix_regex() -> Regex {
    Regex::new(
        r"(?i)(?:\bin\s+(?:Lidarr|NZBGet|SABnzbd|Prowlarr|Android|iOS)\s+under|\b(?:Lidarr|NZBGet|SABnzbd|Prowlarr|Android|iOS)(?:'s|:\*\*?\s+open))\s+Settings\s*>",
    )
    .unwrap()
}

fn ends_with_settings_gt(line: &str) -> bool {
    let trimmed = line.trim_end();
    let Some(before_gt) = trimmed.strip_suffix('>') else {
        return false;
    };
    let bytes = before_gt.trim_end().as_bytes();
    bytes.len() >= "settings".len()
        && bytes[bytes.len() - "settings".len()..].eq_ignore_ascii_case(b"settings")
        && (bytes.len() == "settings".len()
            || !bytes[bytes.len() - "settings".len() - 1].is_ascii_alphanumeric())
}

fn check_doc_hygiene_lines(
    rel: &str,
    text: &str,
    retired_settings_re: &Regex,
    retired_scanning_re: &Regex,
    third_party_prefix_re: &Regex,
    third_party_used: &mut [bool],
    wrong: &mut Vec<String>,
) {
    let lines: Vec<&str> = text.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let lineno = idx + 1;
        if line.contains('\u{2014}') {
            wrong.push(format!(
                "{rel}:{lineno}: contains U+2014 em-dash; use a plain hyphen '-' instead"
            ));
        }
        if rel == "docs/v3-changes.md" {
            continue;
        }

        let joined;
        let check_line: &str = if ends_with_settings_gt(line) && idx + 1 < lines.len() {
            joined = format!("{line} {}", lines[idx + 1].trim_start());
            &joined
        } else {
            line
        };

        for found in retired_scanning_re.find_iter(line) {
            wrong.push(format!(
                "{rel}:{lineno}: retired Library Management Scanning breadcrumb: '{}'",
                found.as_str()
            ));
        }
        for found in retired_settings_re.find_iter(check_line) {
            if found.start() > line.len() {
                continue;
            }
            let prefix_slice = &check_line[..found.end()];
            if third_party_prefix_re
                .find_iter(prefix_slice)
                .any(|m| m.end() >= found.start() && m.start() <= found.start())
            {
                continue;
            }
            let mut matched_ctx = false;
            for (ctx_idx, &(ctx_file, ctx_phrase)) in
                THIRD_PARTY_SETTINGS_CONTEXTS.iter().enumerate()
            {
                if ctx_file == rel
                    && let Some(pos) = check_line.find(ctx_phrase)
                    && found.start() >= pos
                    && found.end() <= pos + ctx_phrase.len()
                {
                    third_party_used[ctx_idx] = true;
                    matched_ctx = true;
                    break;
                }
            }
            if matched_ctx {
                continue;
            }
            wrong.push(format!(
                "{rel}:{lineno}: retired Settings breadcrumb: '{}'",
                found.as_str()
            ));
        }
    }
}

/// Verifies relative links and GitHub heading anchors across user docs,
/// `docs/README.md` index coverage, frontend `docsUrl(...)` targets, absence
/// of `U+2014` em-dashes, and absence of retired Settings / Scanning
/// breadcrumbs.
#[test]
fn docs_links_urls_and_breadcrumbs_hold() {
    let repo = repo_root();
    let docs = doc_paths(&repo);
    assert!(
        docs.len() > 20,
        "expected > 20 user docs, got {}",
        docs.len()
    );

    let docs_dir = normalize_path(&repo.join("docs")).expect("docs dir normalizes");
    let mut headings_by_path: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    let mut docs_by_slug: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut doc_texts: Vec<(PathBuf, String, String)> = Vec::new();

    for path in docs {
        let norm = normalize_path(&path).expect("doc path normalizes");
        let rel = rel_slash(&repo, &norm);
        let text = std::fs::read_to_string(&norm).expect("doc reads");
        let headings = parse_markdown_headings(&text);
        if norm.parent() == Some(docs_dir.as_path())
            && let Some(stem) = norm.file_stem().and_then(|s| s.to_str())
        {
            docs_by_slug.insert(stem.to_owned(), headings.clone());
        }
        headings_by_path.insert(norm.clone(), headings);
        doc_texts.push((norm, rel, text));
    }

    let mut wrong = Vec::new();
    let mut docs_readme_linked: BTreeSet<String> = BTreeSet::new();
    let mut total_relative_links = 0usize;

    // 1. Relative markdown links, heading anchors, and docs/README.md coverage.
    for (path, rel, text) in &doc_texts {
        let parent = path.parent().expect("doc parent dir");
        for (lineno, is_image, target) in extract_relative_markdown_links(text) {
            total_relative_links += 1;
            let (raw_path, anchor) = match target.split_once('#') {
                Some((p, a)) => (p, Some(a)),
                None => (target.as_str(), None),
            };
            let path_part = raw_path.split('?').next().unwrap_or("");
            let resolved = if path_part.is_empty() {
                path.clone()
            } else {
                let Some(norm) = normalize_path(&parent.join(path_part)) else {
                    wrong.push(format!(
                        "{rel}:{lineno}: relative link escapes repo: {target}"
                    ));
                    continue;
                };
                if !norm.starts_with(&repo) {
                    wrong.push(format!(
                        "{rel}:{lineno}: relative link escapes repo: {target}"
                    ));
                    continue;
                }
                norm
            };

            if !resolved.exists() {
                wrong.push(format!("{rel}:{lineno}: broken relative link '{target}'"));
                continue;
            }
            if rel == "docs/README.md"
                && resolved.parent() == Some(docs_dir.as_path())
                && resolved.extension().and_then(|e| e.to_str()) == Some("md")
                && let Some(name) = resolved.file_name().and_then(|n| n.to_str())
            {
                docs_readme_linked.insert(name.to_owned());
            }
            if let Some(anchor) = anchor
                && !is_image
            {
                if resolved.extension().and_then(|e| e.to_str()) != Some("md") {
                    wrong.push(format!(
                        "{rel}:{lineno}: anchor '#{anchor}' targets non-markdown file '{target}'"
                    ));
                    continue;
                }
                let headings = headings_by_path.entry(resolved.clone()).or_insert_with(|| {
                    let target_text =
                        std::fs::read_to_string(&resolved).expect("linked markdown reads");
                    parse_markdown_headings(&target_text)
                });
                let target_rel = rel_slash(&repo, &resolved);
                check_markdown_anchor(
                    rel,
                    lineno,
                    &target,
                    &target_rel,
                    anchor,
                    headings,
                    &mut wrong,
                );
            }
        }
    }
    assert!(
        total_relative_links > 100,
        "expected > 100 relative doc links, got {total_relative_links}"
    );

    for (path, rel, _) in &doc_texts {
        if path.parent() == Some(docs_dir.as_path()) {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name != "README.md" && !docs_readme_linked.contains(name) {
                wrong.push(format!("{rel}: not linked from docs/README.md"));
            }
        }
    }

    // 2. Frontend `docsUrl(...)` calls.
    let website_only: BTreeMap<&str, usize> = WEBSITE_ONLY_DOCS_SLUGS
        .iter()
        .enumerate()
        .map(|(idx, &(slug, _))| (slug, idx))
        .collect();
    let mut website_only_used = vec![false; WEBSITE_ONLY_DOCS_SLUGS.len()];
    let mut docs_url_call_count = 0usize;

    for (rel, text) in frontend_prod_files(&repo) {
        if rel == DOCS_URL_DEF_FILE {
            continue;
        }
        let is_svelte = rel.ends_with(".svelte");
        for call in extract_docs_url_calls(&text, is_svelte) {
            docs_url_call_count += 1;
            validate_docs_url_call(
                &rel,
                &call,
                &docs_by_slug,
                &website_only,
                &mut website_only_used,
                &mut wrong,
            );
        }
    }
    assert!(
        docs_url_call_count >= 5,
        "expected >= 5 frontend docsUrl(...) calls, got {docs_url_call_count}"
    );
    for (&(slug, why), &used) in WEBSITE_ONLY_DOCS_SLUGS.iter().zip(&website_only_used) {
        if docs_by_slug.contains_key(slug) {
            wrong.push(format!(
                "WEBSITE_ONLY_DOCS_SLUGS: '{slug}' now exists at docs/{slug}.md; remove the stale entry ({why})"
            ));
        } else if !used {
            wrong.push(format!(
                "WEBSITE_ONLY_DOCS_SLUGS: '{slug}' is no longer called by frontend/src/; remove the stale entry ({why})"
            ));
        }
    }

    // 3. Em-dashes and retired breadcrumbs.
    let settings_pages_text =
        std::fs::read_to_string(repo.join(SETTINGS_PAGES_FILE)).expect("settingsPages.ts reads");
    let retired_keys = parse_retired_settings_keys(&settings_pages_text);
    let retired_settings_re = build_retired_settings_regex(&retired_keys);
    let retired_scanning_re = retired_scanning_regex();
    let third_party_prefix_re = third_party_prefix_regex();
    let mut third_party_used = vec![false; THIRD_PARTY_SETTINGS_CONTEXTS.len()];

    for (_, rel, text) in &doc_texts {
        check_doc_hygiene_lines(
            rel,
            text,
            &retired_settings_re,
            &retired_scanning_re,
            &third_party_prefix_re,
            &mut third_party_used,
            &mut wrong,
        );
    }
    for (&(file, phrase), &used) in THIRD_PARTY_SETTINGS_CONTEXTS.iter().zip(&third_party_used) {
        if !used {
            wrong.push(format!(
                "THIRD_PARTY_SETTINGS_CONTEXTS: '{phrase}' in {file} no longer matches; remove the stale entry"
            ));
        }
    }

    assert!(
        wrong.is_empty(),
        "docs / docsUrl / hygiene gate failed:\n{}",
        wrong.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 100% Rust module `//!` inner-doc coverage
// ---------------------------------------------------------------------------

fn has_inner_doc_header(text: &str) -> bool {
    text.lines()
        .take(INNER_DOC_SCAN_LINES)
        .any(|line| line.trim_start().starts_with("//!"))
}

/// Zero-allowlist gate: every non-test shipping Rust source file must carry a
/// `//!` module header within its first 15 lines.
#[test]
fn every_rust_module_has_inner_doc() {
    let mut checked = 0usize;
    let mut missing = Vec::new();
    for source in workspace_sources() {
        if source.is_unit_test_file() || source.is_test_support_file() {
            continue;
        }
        checked += 1;
        if !has_inner_doc_header(&source.text) {
            missing.push(source.path);
        }
    }
    assert!(
        checked > 1_000,
        "expected > 1,000 shipping Rust files, checked {checked}"
    );
    assert!(
        missing.is_empty(),
        "shipping Rust files missing a `//!` header in their first {INNER_DOC_SCAN_LINES} lines:\n{}",
        missing.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Focused self-tests (bait cases) for the parsers and validators above
// ---------------------------------------------------------------------------

#[test]
fn monolith_helpers_count_prod_lines_and_enforce_ceilings() {
    let with_inline_tests = Source {
        path: "demo/src/a.rs".to_owned(),
        text: "\
//! Header.

fn prod() {
    let s = \"}\";
}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        let brace = \"{\";
    }
}
"
        .to_owned(),
    };
    assert_eq!(prod_line_count(&with_inline_tests), 6);

    let with_out_of_line_mod = Source {
        path: "demo/src/b.rs".to_owned(),
        text: "//! Header.\nfn prod() {}\n#[cfg(test)]\n#[path = \"b_tests.rs\"]\nmod tests;\n"
            .to_owned(),
    };
    assert_eq!(prod_line_count(&with_out_of_line_mod), 5);

    // Exact ceiling passes cleanly.
    let exact_files = vec![
        ("exact.rs".to_owned(), 1_350),
        ("small.rs".to_owned(), 1_200),
    ];
    let exact_ceilings = [MonolithCeiling {
        path: "exact.rs",
        max_prod_lines: 1_350,
        why: "cohesive engine",
    }];
    let exact_errs = check_monolith_ceilings("DEMO", &exact_files, &exact_ceilings, 1_200);
    assert!(
        exact_errs.is_empty(),
        "exact ceiling should pass, got: {exact_errs:?}"
    );

    // All three ratchet failure modes: unlisted > 1,200, listed growing +1 past
    // ceiling, listed shrinking to <= 1,200, and missing listed file.
    let files = vec![
        ("a.rs".to_owned(), 1_201),
        ("b.rs".to_owned(), 1_250),
        ("c.rs".to_owned(), 1_200),
        ("grew.rs".to_owned(), 1_301),
    ];
    let ceilings = [
        MonolithCeiling {
            path: "b.rs",
            max_prod_lines: 1_250,
            why: "exact match passes",
        },
        MonolithCeiling {
            path: "c.rs",
            max_prod_lines: 1_210,
            why: "shrunk below limit",
        },
        MonolithCeiling {
            path: "gone.rs",
            max_prod_lines: 1_250,
            why: "deleted file",
        },
        MonolithCeiling {
            path: "grew.rs",
            max_prod_lines: 1_300,
            why: "grew by one line",
        },
    ];
    let errs = check_monolith_ceilings("DEMO", &files, &ceilings, 1_200);
    assert_eq!(errs.len(), 4, "unexpected errors: {errs:?}");
    assert!(
        errs.iter().any(|e| {
            e.contains("a.rs: 1201 prod lines")
                && e.contains("split the file instead of adding a new monolith")
        }),
        "expected unlisted over-limit error: {errs:?}"
    );
    assert!(
        errs.iter().any(|e| {
            e.contains("grew.rs: 1301 prod lines exceeds ceiling 1300")
                && e.contains("split the module rather than raising its ceiling")
        }),
        "expected ceiling-exceeded error: {errs:?}"
    );
    assert!(
        errs.iter().any(|e| {
            e.contains("c.rs: listed")
                && e.contains("<= 1200")
                && e.contains("remove the stale entry")
        }),
        "expected shrunk stale error: {errs:?}"
    );
    assert!(
        errs.iter().any(|e| {
            e.contains("gone.rs: listed")
                && e.contains("no longer exists")
                && e.contains("remove the stale entry")
        }),
        "expected missing stale error: {errs:?}"
    );

    // Table hygiene: unsorted/duplicate paths, max_prod_lines <= 1,200, and empty why.
    let invalid_files = vec![
        ("a.rs".to_owned(), 1_250),
        ("b.rs".to_owned(), 1_250),
        ("c.rs".to_owned(), 1_250),
    ];
    let invalid_ceilings = [
        MonolithCeiling {
            path: "b.rs",
            max_prod_lines: 1_200,
            why: "ceiling at limit is invalid",
        },
        MonolithCeiling {
            path: "a.rs",
            max_prod_lines: 1_250,
            why: "   ",
        },
        MonolithCeiling {
            path: "c.rs",
            max_prod_lines: 1_250,
            why: "ok",
        },
        MonolithCeiling {
            path: "c.rs",
            max_prod_lines: 1_250,
            why: "duplicate",
        },
    ];
    let invalid_errs = check_monolith_ceilings("DEMO", &invalid_files, &invalid_ceilings, 1_200);
    assert!(
        invalid_errs
            .iter()
            .any(|e| e.contains("not strictly sorted/unique around 'b.rs' and 'a.rs'")),
        "expected unsorted error: {invalid_errs:?}"
    );
    assert!(
        invalid_errs
            .iter()
            .any(|e| e.contains("not strictly sorted/unique around 'c.rs' and 'c.rs'")),
        "expected duplicate error: {invalid_errs:?}"
    );
    assert!(
        invalid_errs
            .iter()
            .any(|e| e.contains("b.rs: listed") && e.contains("must be > 1200")),
        "expected <= 1200 ceiling error: {invalid_errs:?}"
    );
    assert!(
        invalid_errs
            .iter()
            .any(|e| e.contains("a.rs: listed") && e.contains("empty why reason")),
        "expected empty why error: {invalid_errs:?}"
    );
}

#[test]
fn markdown_heading_and_link_validators_catch_broken_anchors_and_ignore_fences() {
    let md = "\
# Playing your year: Needle Drop

## `window.dn`

```bash
# not a heading
[not-a-link](missing.md#broken)
```

~~~toml
# also not a heading
~~~

## Setup

See `[inline](nope.md#missing)` and [real](other.md#anchor) and [dup](#setup-1).

## Setup
## 4. Validate
## purchase_links
";
    let slugs = parse_markdown_headings(md);
    assert!(slugs.contains("playing-your-year-needle-drop"));
    assert!(slugs.contains("windowdn"));
    assert!(slugs.contains("setup"));
    assert!(slugs.contains("setup-1"));
    assert!(slugs.contains("4-validate"));
    assert!(slugs.contains("purchase_links"));
    assert!(!slugs.contains("not-a-heading"));
    assert!(!slugs.contains("also-not-a-heading"));

    let links = extract_relative_markdown_links(md);
    assert_eq!(
        links,
        vec![
            (16, false, "other.md#anchor".to_owned()),
            (16, false, "#setup-1".to_owned()),
        ]
    );

    let mut wrong = Vec::new();
    check_markdown_anchor(
        "docs/a.md",
        10,
        "#setup-1",
        "docs/a.md",
        "setup-1",
        &slugs,
        &mut wrong,
    );
    check_markdown_anchor(
        "docs/a.md",
        11,
        "#missing-anchor",
        "docs/a.md",
        "missing-anchor",
        &slugs,
        &mut wrong,
    );
    assert_eq!(wrong.len(), 1, "expected 1 broken anchor, got {wrong:?}");
    assert!(wrong[0].contains("broken anchor '#missing-anchor'"));
}

#[test]
fn docs_url_parser_and_validator_catch_missing_slugs_and_anchors() {
    let ts = "\
// docsUrl('commented-out')
/* docsUrl('block-commented') */
export function guide(mode: string) {
    return docsUrl(
        mode === 'mirror' ? 'musicbrainz-mirror-selfhosting' : 'choose-a-musicbrainz-source'
    );
}
const dynamic = docsUrl(slugVar);
const badSlug = docsUrl('no-such-guide');
const badAnchor = docsUrl('configuration', 'missing-heading');
";
    let calls = extract_docs_url_calls(ts, false);
    assert_eq!(calls.len(), 4);
    assert_eq!(
        calls[0].slugs.as_deref(),
        Some(
            [
                "musicbrainz-mirror-selfhosting".to_owned(),
                "choose-a-musicbrainz-source".to_owned(),
            ]
            .as_slice()
        )
    );
    assert_eq!(calls[1].slugs, None);

    let mut docs_by_slug = BTreeMap::new();
    docs_by_slug.insert("musicbrainz-mirror-selfhosting".to_owned(), BTreeSet::new());
    docs_by_slug.insert(
        "configuration".to_owned(),
        BTreeSet::from(["storage-and-permissions".to_owned()]),
    );
    let website_only = BTreeMap::from([("choose-a-musicbrainz-source", 0usize)]);
    let mut used = [false];
    let mut wrong = Vec::new();
    for call in &calls {
        validate_docs_url_call(
            "a.ts",
            call,
            &docs_by_slug,
            &website_only,
            &mut used,
            &mut wrong,
        );
    }
    assert!(used[0], "website-only slug should be marked used");
    assert_eq!(wrong.len(), 3, "expected 3 docsUrl errors, got {wrong:?}");
    assert!(wrong[0].contains("must be a string literal or ternary"));
    assert!(wrong[1].contains("has no docs/no-such-guide.md"));
    assert!(wrong[2].contains("heading '#missing-heading' not found"));

    let svelte = "\
<script lang=\"ts\">
    // docsUrl('ignored-in-script')
    const anchor = 'tagging-scripts';
</script>
<!-- <a href={docsUrl('ignored-in-html')}>nope</a> -->
<p>It's ready.</p>
<a href={outsideLink(docsUrl('library-management', anchor))}>Reference</a>
";
    let svelte_calls = extract_docs_url_calls(svelte, true);
    assert_eq!(
        svelte_calls,
        vec![DocsUrlCall {
            line: 7,
            slug_expr: "'library-management'".to_owned(),
            slugs: Some(vec!["library-management".to_owned()]),
            anchors: None,
        }]
    );
}

#[test]
fn hygiene_validators_catch_em_dashes_and_retired_breadcrumbs() {
    let keys = vec![
        "download-client".to_owned(),
        "lastfm".to_owned(),
        "security".to_owned(),
        "advanced".to_owned(),
        "cache".to_owned(),
    ];
    let retired_settings_re = build_retired_settings_regex(&keys);
    let retired_scanning_re = retired_scanning_regex();
    let third_party_prefix_re = third_party_prefix_regex();

    let bait_doc = "\
Avoid em\u{2014}dashes.
Non-ASCII closing tag must not panic: <b>\u{201c}a\u{201d}</b>
Old path: Settings > Download Client and Settings > Last.fm.
Wrapped: Settings >
Cache and Settings > Advanced.
Retired scan: open the Scanning tab of Library Management or Library Management > Scanning.
Valid current: Settings > Services > Last.fm and Settings > Library > Scanning.
Third-party ok: in Lidarr under Settings > Security.
Word boundary required: login Lidarr under Settings > Security.
Still caught even when naming NZBGet: configure NZBGet under Settings > Download Client.
";
    let mut wrong = Vec::new();
    let mut used = vec![false; THIRD_PARTY_SETTINGS_CONTEXTS.len()];
    check_doc_hygiene_lines(
        "docs/sample.md",
        bait_doc,
        &retired_settings_re,
        &retired_scanning_re,
        &third_party_prefix_re,
        &mut used,
        &mut wrong,
    );
    assert_eq!(wrong.len(), 9, "expected 9 hygiene hits, got: {wrong:?}");
    assert!(wrong[0].contains("em-dash"));
    assert!(
        wrong
            .iter()
            .any(|w| w.contains("Settings > Download Client"))
    );
    assert!(wrong.iter().any(|w| w.contains("Settings > Last.fm")));
    assert!(wrong.iter().any(|w| w.contains("Settings > Cache")));
    assert_eq!(
        wrong
            .iter()
            .filter(|w| w.contains("Settings > Advanced"))
            .count(),
        1,
        "next-line hit after wrapped Settings > must not be reported twice: {wrong:?}"
    );
    assert_eq!(
        wrong
            .iter()
            .filter(|w| w.contains("Settings > Security"))
            .count(),
        1,
        "word-boundary check must allow 'in Lidarr under' and catch 'login Lidarr under': {wrong:?}"
    );
    assert!(
        wrong
            .iter()
            .any(|w| w.contains("Scanning tab of Library Management"))
    );
    assert!(
        wrong
            .iter()
            .any(|w| w.contains("Library Management > Scanning"))
    );

    let mut v3_wrong = Vec::new();
    check_doc_hygiene_lines(
        "docs/v3-changes.md",
        "v2's Settings > Advanced was removed.\n",
        &retired_settings_re,
        &retired_scanning_re,
        &third_party_prefix_re,
        &mut used,
        &mut v3_wrong,
    );
    assert!(
        v3_wrong.is_empty(),
        "v3-changes should be exempt: {v3_wrong:?}"
    );
}

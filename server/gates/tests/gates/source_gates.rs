//! One way to the database. Areas are given a `Db`, and the code that opens
//! SQLite, runs transactions by hand or reaches past the writer lane lives
//! in `kernel/src/db/` and the few other places listed here. This gate
//! reads the shipping source of every workspace crate as text, comment
//! lines aside, and fails the day one of those comes back somewhere else.
//!
//! Each allowed place names its reason. A temporary one names the work
//! that empties it, and every place must still match its rule, so that work
//! deletes the entry as it goes.

use std::collections::BTreeSet;
use std::path::Path;

use regex::Regex;

use crate::common::sources::{Source, server_dir, split_literals, workspace_sources};

/// A place under `server/`, a file or a folder ending in `/`.
struct Place {
    path: &'static str,
    why: &'static str,
    /// Kept although nothing in it matches yet.
    reserved: bool,
}

const fn place(path: &'static str, why: &'static str) -> Place {
    Place {
        path,
        why,
        reserved: false,
    }
}

struct Rule {
    what: &'static str,
    patterns: &'static [&'static str],
    allowed: &'static [Place],
}

const DB: Place = place(
    "kernel/src/db/",
    "the database runtime: the factory, the lane, the read pools, backup and their briefs",
);
/// The database runtime, for a rule nothing in it breaks today.
const DB_RESERVED: Place = Place {
    reserved: true,
    ..DB
};
const TOOL: Place = place(
    "tool/src/",
    "the offline tool, which runs with the server stopped and owns the file",
);

const OPENS: &[Place] = &[
    DB,
    place(
        "tool/src/tooling/",
        "the offline tool's upgrade and recovery steps",
    ),
    place(
        "tool/src/test_support/fixture.rs",
        "the v2 data folder the tool's tests build and upgrade",
    ),
    place(
        "tool/src/export/",
        "the offline export reads the v2 database and writes its bundle",
    ),
    place(
        "tool/src/import/apply.rs",
        "the offline import runs on a connection of its own, with its bundle attached",
    ),
    place(
        "kernel/src/data_dirs.rs",
        "the read-only stamp probe of an existing database before the runtime opens it and upgrade mode's read of the v2 admins' passwords",
    ),
];

const TRANSACTIONS: &[Place] = &[
    DB,
    TOOL,
    place(
        "library/src/tags/lyrics/ttml.rs",
        "reads the `begin` timing attribute of a TTML lyrics file, not SQL; it holds no database handle",
    ),
];

const RULES: &[Rule] = &[
    Rule {
        what: "opens a SQLite connection",
        patterns: &[r"Connection::open", r"\bopen_connection\b"],
        allowed: OPENS,
    },
    Rule {
        what: "controls a transaction by hand",
        patterns: &[
            // Upper case anywhere in a literal's first words, or lower case
            // standing alone, after spaces or an escaped line break.
            r#"(?:r#*)?"(?:\s|\\[nrt])*(?:(?:BEGIN|COMMIT|END|ROLLBACK|SAVEPOINT|RELEASE)(?:[\s;"]|$)|(?i:begin|commit|rollback|savepoint)(?:\s*[;"]|\s+(?i:transaction|immediate|exclusive|deferred|to)\b))"#,
            r"\btransaction_with_behavior\b",
            r"\.transaction\(\)",
            r"\bunchecked_transaction\b",
            r"\.savepoint\(",
        ],
        allowed: TRANSACTIONS,
    },
    Rule {
        what: "sets a pragma, which would stay on the lane's connection for later writes",
        patterns: &[
            r"\bpragma_update\w*\b",
            r"\.pragma\(",
            r"PRAGMA\s+[\w.]+\s*(?:=|\()",
        ],
        allowed: &[DB, TOOL],
    },
    Rule {
        what: "installs a connection hook, which only the lane may set",
        patterns: &[r"\b(?:commit_hook|rollback_hook|progress_handler)\("],
        allowed: &[DB],
    },
    Rule {
        what: "attaches another database or vacuums",
        patterns: &[r#"\b(?:ATTACH|VACUUM)(?:[\s;"]|$)"#],
        allowed: &[DB_RESERVED, TOOL],
    },
    Rule {
        what: "keeps a SQLite connection, where a store or service holds the `Db` instead",
        patterns: &[
            // A named field, bare or inside any wrapper (`Arc<Mutex<..>>`,
            // `Option<..>`, `RefCell<..>`).
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?\w+\s*:\s*(?:[\w:]+<\s*)*(?:rusqlite::)?Connection\s*[>,]",
            // A tuple struct holding one.
            r"\bstruct\s+\w+[^{;]*?\([^;]*?\bConnection\b",
        ],
        allowed: &[DB],
    },
    Rule {
        what: "leaks a value, which can pin the WAL with a read left open",
        patterns: &[r"\bmem::forget\(", r"\bBox::leak\("],
        allowed: &[DB_RESERVED],
    },
    Rule {
        what: "names the bulk class, which waits while the WAL is held",
        patterns: &[r"\bLane::Bulk\b"],
        allowed: &[
            DB,
            place(
                "library/src/scan/",
                "the scan's window commits, inventory pages and failure rows",
            ),
        ],
    },
];

#[test]
fn the_database_is_reached_one_way() {
    let sources = workspace_sources();
    assert!(
        sources
            .iter()
            .any(|source| source.path.starts_with("acquire/src/target/")),
        "the walk reaches every module, `target` included"
    );
    let mut wrong = Vec::new();
    for rule in RULES {
        let patterns: Vec<Regex> = rule
            .patterns
            .iter()
            .map(|pattern| Regex::new(&format!("(?ms){pattern}")).unwrap())
            .collect();
        let mut used = vec![false; rule.allowed.len()];
        for source in &sources {
            let code = source.shipping_code();
            for pattern in &patterns {
                for found in pattern.find_iter(&code) {
                    let place = rule
                        .allowed
                        .iter()
                        .position(|place| source.path.starts_with(place.path));
                    match place {
                        Some(at) => used[at] = true,
                        None => {
                            let line = code[..found.start()].matches('\n').count() + 1;
                            wrong.push(format!(
                                "{}:{line}: {} ({})",
                                source.path,
                                rule.what,
                                found.as_str().trim()
                            ));
                        }
                    }
                }
            }
        }
        for (place, used) in rule.allowed.iter().zip(used) {
            if !sources
                .iter()
                .any(|source| source.path.starts_with(place.path))
            {
                wrong.push(format!("{}: allowed, but it no longer exists", place.path));
            } else if !used && !place.reserved {
                wrong.push(format!(
                    "{}: allowed where code {}, but none there does; remove the entry ({})",
                    place.path, rule.what, place.why
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "outside the one way to the database:\n{}",
        wrong.join("\n")
    );
}

/// The workspace reaches SQLite through rusqlite alone, so no package of
/// the SQLx family is in the lock. Its MySQL driver is what brought in
/// `rsa` and the advisory against it, which CI no longer ignores.
#[test]
fn the_lock_holds_one_sqlite_library() {
    let lock = std::fs::read_to_string(server_dir().join("Cargo.lock")).expect("the lock reads");
    let lock: toml::Table = lock.parse().expect("the lock parses");
    // The one line under `server/` that names the crate: the check that it
    // is gone reads the tree with this line left out.
    let family = "sqlx";
    let found: Vec<&str> = lock["package"]
        .as_array()
        .expect("the lock lists packages")
        .iter()
        .filter_map(|package| package["name"].as_str())
        .filter(|name| name.starts_with(family))
        .collect();
    assert!(found.is_empty(), "back in the lock: {found:?}");
}

/// Synchronous library code waits on a future only through
/// `droppedneedle_kernel::db::block_on`, which refuses inside a read or
/// write closure, so no closure holds the database across a network wait.
#[test]
fn the_library_waits_through_the_database_runtime() {
    let pattern = Regex::new(r"\.block_on\(").unwrap();
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if !source.path.starts_with("library/src/") {
            continue;
        }
        let code = source.code();
        for found in pattern.find_iter(&code) {
            let line = code[..found.start()].matches('\n').count() + 1;
            wrong.push(format!("{}:{line}", source.path));
        }
    }
    assert!(
        wrong.is_empty(),
        "library code waits on a future without droppedneedle_kernel::db::block_on:\n{}",
        wrong.join("\n")
    );
}

/// The tables the identity module (`library/src/identity/`) owns: an
/// album's match and its files' matches, its match state and its two undo
/// rows, and what only means something with a match: the queued placement
/// of its files, the active custom edition and its manifests, and the
/// records of files matched by hand.
const IDENTITY_TABLES: &[&str] = &[
    "local_album_external_identities",
    "local_track_external_identities",
    "library_album_match_state",
    "library_automatic_edition_undo",
    "library_edition_choice_undo",
    "library_edition_remap_queue",
    "library_custom_edition_active",
    "library_custom_edition_manifests",
    "library_custom_edition_tracks",
    "library_track_hand_matches",
];

const IDENTITY: Place = place(
    "library/src/identity/",
    "the identity module, which owns the tables",
);
const IDENTITY_TOOL: Place = place(
    "tool/src/",
    "the offline tool carries v2's matches and exports and imports whole tables, with the server stopped",
);

const IDENTITY_RULES: &[Rule] = &[
    Rule {
        what: "writes an identity table",
        patterns: &[],
        allowed: &[
            IDENTITY,
            IDENTITY_TOOL,
            place(
                "library/src/identify/sqlite/tests.rs",
                "a unit test seeds two chosen matches that disagree, which the module refuses to write",
            ),
        ],
    },
    Rule {
        what: "names an identity table alone, as a table loop does",
        patterns: &[],
        allowed: &[
            Place {
                reserved: true,
                ..IDENTITY
            },
            IDENTITY_TOOL,
        ],
    },
];

/// Album and track identities, match state, their undo rows and their
/// satellites are written only through `library/src/identity/`. Shipping
/// code outside it never names one of the tables right after `INSERT
/// INTO`, `UPDATE`, `DELETE FROM` or `REPLACE INTO`, in any case and
/// quoted or not, nor as a string of its own (the table loop a `format!`
/// statement runs over). Migrations are SQL files and not read here.
#[test]
fn only_the_identity_module_writes_identity_rows() {
    let tables = IDENTITY_TABLES.join("|");
    let patterns = [
        writes_to(&tables),
        Regex::new(&format!(r#""(?:{tables})""#)).unwrap(),
    ];
    let sources = workspace_sources();
    let mut wrong = Vec::new();
    for (rule, pattern) in IDENTITY_RULES.iter().zip(&patterns) {
        let mut used = vec![false; rule.allowed.len()];
        for source in &sources {
            let code = source.shipping_code();
            for found in pattern.find_iter(&code) {
                match rule
                    .allowed
                    .iter()
                    .position(|place| source.path.starts_with(place.path))
                {
                    Some(at) => used[at] = true,
                    None => {
                        let line = code[..found.start()].matches('\n').count() + 1;
                        wrong.push(format!(
                            "{}:{line}: {} ({})",
                            source.path,
                            rule.what,
                            found
                                .as_str()
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                        ));
                    }
                }
            }
        }
        for (place, used) in rule.allowed.iter().zip(used) {
            if !used && !place.reserved {
                wrong.push(format!(
                    "{}: allowed where code {}, but none there does; remove the entry ({})",
                    place.path, rule.what, place.why
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "write identity rows through library/src/identity/:\n{}",
        wrong.join("\n")
    );
}

/// A statement that writes one of `tables` (a regex alternation). An
/// identifier may be quoted as SQLite allows: "x", `x` or [x], with the
/// double quote escaped inside a Rust string.
fn writes_to(tables: &str) -> Regex {
    let quote = r#"(?:\\?["`\[])?"#;
    let unquote = r#"(?:\\?["`\]])?"#;
    Regex::new(&format!(
        r#"(?is)\b(?:INSERT(?:\s+OR\s+\w+)?\s+INTO|UPDATE(?:\s+OR\s+\w+)?|DELETE\s+FROM|REPLACE\s+INTO)[\s\\]+(?:{quote}main{unquote}\s*\.\s*)?{quote}(?:{tables})\b"#
    ))
    .unwrap()
}

/// `library_track_recordings` is kept by its migration's triggers alone:
/// no code writes it, not even the identity module or the offline tool,
/// so it can never disagree with the rule the triggers apply.
#[test]
fn no_code_writes_verified_recordings() {
    let pattern = writes_to("library_track_recordings");
    let wrong: Vec<String> = workspace_sources()
        .iter()
        .flat_map(|source| {
            let code = source.shipping_code();
            pattern
                .find_iter(&code)
                .map(|found| {
                    let line = code[..found.start()].matches('\n').count() + 1;
                    format!("{}:{line}: {}", source.path, found.as_str())
                })
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "library_track_recordings is kept by triggers only:\n{}",
        wrong.join("\n")
    );
}

/// Every file allowed to write the rating tables, each with why it keeps
/// `catalog_user_ratings.shared = 1` only on a verified copy
/// (`library_track_recordings`) of a person with a `catalog_rating_sharing`
/// row. The 0223 triggers keep the rest.
const RATING_WRITERS: &[Place] = &[
    place(
        "catalog/src/collections/sql.rs",
        "direct track, album and artist ratings and apply-to-copies, run only while sharing is off or the track is unverified, so they never meet a shared row",
    ),
    place(
        "catalog/src/collections/rating_sharing/sql.rs",
        "turning sharing on and off and rating while sharing: RATE_RECORDING feeds the share triggers, MARK_DIRECT and UNSHARE_USER turn shared rows direct, CLEAR_COPIES and CLEAR_RECORDING delete rows, and the sharing row goes with every shared row in one write",
    ),
    place(
        "library/src/identify/sql.rs",
        "COPY_RATINGS_TO_ITEM lands carried stars as direct ratings (shared defaults to 0); DROP_ITEM_RATINGS deletes rows",
    ),
    place(
        "library/src/removal/sql.rs",
        "DELETE_RATINGS deletes the rows of removed items",
    ),
    place(
        "library/src/corrections/sql.rs",
        "RESTORE_RATING and DROP_RATING work on artist ratings, never a shared track row",
    ),
];

/// Rating sharing is the one derived model code also writes, so every
/// writer of `catalog_user_ratings`, `catalog_recording_ratings`,
/// `catalog_rating_sharing` and their trigger views
/// (`catalog_user_ratings_share`, `catalog_user_ratings_unshare`,
/// `catalog_recording_ratings_converge`) is listed in [`RATING_WRITERS`].
/// A new writer fails until it is reviewed against the invariant, and an
/// entry nothing matches any more fails until it is removed.
#[test]
fn only_reviewed_code_writes_ratings() {
    let pattern = writes_to(
        "catalog_user_ratings(?:_share|_unshare)?\
         |catalog_recording_ratings(?:_converge)?\
         |catalog_rating_sharing",
    );
    let mut used = vec![false; RATING_WRITERS.len()];
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        let code = source.shipping_code();
        for found in pattern.find_iter(&code) {
            match RATING_WRITERS
                .iter()
                .position(|place| source.path == place.path)
            {
                Some(at) => used[at] = true,
                None => {
                    let line = code[..found.start()].matches('\n').count() + 1;
                    wrong.push(format!(
                        "{}:{line}: {}",
                        source.path,
                        found
                            .as_str()
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                }
            }
        }
    }
    for (place, used) in RATING_WRITERS.iter().zip(used) {
        if !used {
            wrong.push(format!(
                "{}: allowed to write ratings, but nothing there does; remove the entry ({})",
                place.path, place.why
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "a rating writer must keep shared = 1 only on a sharing person's verified copies; \
         review it and list it in RATING_WRITERS:\n{}",
        wrong.join("\n")
    );
}

/// Every file allowed to call the writers of each person's library
/// (`library/src/holdings/`), each with the write it makes. The holdings
/// module decides whether an album lands as a person's own or waits
/// (`state_for`) and never brings back a removal on its own, so a new
/// caller is reviewed against those rules first.
const HOLDINGS_CALLERS: &[Place] = &[
    place(
        "library/src/identify/sqlite/queue.rs",
        "retarget_marks: an album gives way to another, and its holders follow (follow_album)",
    ),
    place(
        "library/src/corrections/continuation.rs",
        "a missing track continues into a new one, and whoever had it has that one (follow_track)",
    ),
    place(
        "library/src/corrections/membership.rs",
        "manual split or move leaves the source album live, and its holders follow onto the destination (follow_moved_albums)",
    ),
    place(
        "library/src/corrections/reset.rs",
        "resetting track grouping moves tracks onto other albums, and their holders follow (follow_moved_albums)",
    ),
    place(
        "library/src/identity/fold.rs",
        "undoing a legacy fold moves tracks back to their original album, and the survivor's holders follow (follow_moved_albums)",
    ),
    place(
        "library/src/identity/copies.rs",
        "undoing a same-edition copy join moves tracks back to the copy, and the survivor's holders follow (follow_moved_albums)",
    ),
    place(
        "library/src/scan/sqlite_store/commit/window.rs",
        "scan regrouping moves tracks between albums, and their old albums' holders follow once per pair (follow_moved_albums)",
    ),
    place(
        "library/src/scan/sqlite_store/commit/track.rs",
        "adopting a file onto an existing track row that changes album carries its old album's holders (follow_moved_albums)",
    ),
    place(
        "library/src/removal/mod.rs",
        "a duplicate resolution recycles one of two copies, and whoever had it has the one that stays (follow_track)",
    ),
    place(
        "library/src/publish/publisher/commit.rs",
        "the adopt step gives whoever had a replaced file the one that took its place, and lands an upload's or a held import's holders on what the bundle's files joined (follow_track, land)",
    ),
    place(
        "acquire/src/requests/settle.rs",
        "a download settles, or an asked-for album reaches the library, for the people it was for (land)",
    ),
    place(
        "catalog/src/collections/store/listed.rs",
        "songs go into a person's own playlist, and their albums join the owner's library (from_playlist)",
    ),
    place(
        "acquire/src/requests/service/held_add.rs",
        "a person adds or removes albums and songs the server holds, an ask the server holds joins their library, and an admin decides their asks (add, add_songs, remove, remove_songs, decide)",
    ),
    place(
        "acquire/src/requests/service/edition.rs",
        "a person with a part of an album presses for all of it, and nothing is left to fetch (add)",
    ),
    place(
        "catalog/src/local/admin_library/mod.rs",
        "an admin adds albums to people's libraries or switches one to an own library, and a person bulk-adds matching albums from the server view (add, admin_add, seed_on_switch)",
    ),
];

/// Only the holdings module writes `library_user_albums` and the tables that
/// say which of an album's songs a person has, and only the files in [`HOLDINGS_CALLERS`] call its writers, by path or by import.
/// Unit test files seed rows as they need, as `raw_sql.rs` lets them. A
/// new caller fails until it is listed, and an entry nothing matches any
/// more fails until it is removed. A glob import, a module alias or a
/// re-export of the writers would slip past it.
#[test]
fn only_listed_code_writes_libraries() {
    let tables = [
        "library_user_albums",
        "library_user_partial_albums",
        "library_user_track_marks",
        "library_track_moves",
    ];
    let call = Regex::new(
        r"holdings::(?:songs::)?(?:\{[^}]*\b)?(?:land|from_playlist|follow_album|follow_moved_albums|follow_track|add|add_songs|remove|remove_songs|decide|admin_add|seed_on_switch)\b",
    )
    .unwrap();
    let mut used = vec![false; HOLDINGS_CALLERS.len()];
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if source.is_unit_test_file() {
            continue;
        }
        let code = source.shipping_code();
        let line_of = |at: usize| code[..at].matches('\n').count() + 1;
        if source.path != "library/src/holdings/sql.rs" {
            for table in tables {
                for found in writes_to(table).find_iter(&code) {
                    wrong.push(format!(
                        "{}:{}: writes {table} outside holdings/sql.rs",
                        source.path,
                        line_of(found.start())
                    ));
                }
            }
        }
        if source.path.starts_with("library/src/holdings/") {
            continue;
        }
        for found in call.find_iter(&code) {
            match HOLDINGS_CALLERS
                .iter()
                .position(|place| source.path == place.path)
            {
                Some(at) => used[at] = true,
                None => wrong.push(format!(
                    "{}:{}: {}",
                    source.path,
                    line_of(found.start()),
                    found.as_str()
                )),
            }
        }
    }
    for (place, used) in HOLDINGS_CALLERS.iter().zip(used) {
        if !used {
            wrong.push(format!(
                "{}: allowed to call the holdings writers, but nothing there does; remove the entry ({})",
                place.path, place.why
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "each person's library is written only through library/src/holdings/; \
         review the caller and list it in HOLDINGS_CALLERS:\n{}",
        wrong.join("\n")
    );
}

/// Every file allowed to hold SQL that updates `local_tracks.local_album_id`
/// on existing rows, each with how it carries each person's `added` albums
/// along. Paired with `every_track_album_move_is_listed` in
/// `persist_schema.rs`, which checks every registered statement by name.
const TRACK_ALBUM_MOVE_FILES: &[Place] = &[
    place(
        "library/src/scan/sql.rs",
        "WRITE_TRACK_ROW (follow_moved_albums in window.rs and track.rs) and MOVE_ALBUM_TRACKS (follow_album via retarget_references in follow.rs)",
    ),
    place(
        "library/src/corrections/sql.rs",
        "LOCK_TRACKS_TO_ALBUM (membership.rs), SET_TRACK_ALBUM (reset.rs), and MOVE_ALBUM_TRACKS (follow_album via retire in retag_merge.rs)",
    ),
    place(
        "library/src/identity/sql.rs",
        "MOVE_TRACK_TO (fold.rs) and RESTORE_MEMBERSHIP (copies.rs), both calling follow_moved_albums",
    ),
    place(
        "library/src/repairs/sql.rs",
        "MOVE_TRACKS_TO_ALBUM (follow_album via retire in hygiene.rs)",
    ),
];

/// Every registered statement (and family builder) that updates
/// `local_tracks.local_album_id`, paired with the one `sql.rs` file that
/// defines it and the one caller file allowed to invoke it (at most once).
/// `scope` limits the search where an unrelated crate defines a symbol with
/// the same name on another table (for example `acquire`'s `SET_TRACK_ALBUM`
/// on `download_tasks`).
struct TrackAlbumMover {
    scope: &'static str,
    symbol: &'static str,
    defined_in: &'static str,
    caller: Option<&'static str>,
}

const TRACK_ALBUM_MOVERS: &[TrackAlbumMover] = &[
    TrackAlbumMover {
        scope: "",
        symbol: "WRITE_TRACK_ROW",
        defined_in: "library/src/scan/sql.rs",
        caller: Some("library/src/scan/sqlite_store/commit/track.rs"),
    },
    TrackAlbumMover {
        scope: "library/src/scan/",
        symbol: "MOVE_ALBUM_TRACKS",
        defined_in: "library/src/scan/sql.rs",
        caller: Some("library/src/scan/sqlite_store/commit/follow.rs"),
    },
    TrackAlbumMover {
        scope: "library/src/corrections/",
        symbol: "MOVE_ALBUM_TRACKS",
        defined_in: "library/src/corrections/sql.rs",
        caller: Some("library/src/corrections/retag_merge.rs"),
    },
    TrackAlbumMover {
        scope: "",
        symbol: "LOCK_TRACKS_TO_ALBUM",
        defined_in: "library/src/corrections/sql.rs",
        caller: None,
    },
    TrackAlbumMover {
        scope: "",
        symbol: "lock_tracks_to_album",
        defined_in: "library/src/corrections/sql.rs",
        caller: Some("library/src/corrections/membership.rs"),
    },
    TrackAlbumMover {
        scope: "library/",
        symbol: "SET_TRACK_ALBUM",
        defined_in: "library/src/corrections/sql.rs",
        caller: Some("library/src/corrections/reset.rs"),
    },
    TrackAlbumMover {
        scope: "",
        symbol: "MOVE_TRACK_TO",
        defined_in: "library/src/identity/sql.rs",
        caller: Some("library/src/identity/fold.rs"),
    },
    TrackAlbumMover {
        scope: "",
        symbol: "RESTORE_MEMBERSHIP",
        defined_in: "library/src/identity/sql.rs",
        caller: Some("library/src/identity/copies.rs"),
    },
    TrackAlbumMover {
        scope: "",
        symbol: "MOVE_TRACKS_TO_ALBUM",
        defined_in: "library/src/repairs/sql.rs",
        caller: None,
    },
    TrackAlbumMover {
        scope: "",
        symbol: "move_tracks_to_album",
        defined_in: "library/src/repairs/sql.rs",
        caller: Some("library/src/repairs/hygiene.rs"),
    },
];

/// Strip `--` line comments and `/* ... */` block comments from SQL text.
fn strip_sql_comments(sql: &str) -> String {
    let block = Regex::new(r"(?s)/\*.*?\*/").unwrap();
    let line = Regex::new(r"(?m)--[^\n]*").unwrap();
    let without_block = block.replace_all(sql, " ");
    line.replace_all(&without_block, " ").into_owned()
}

/// Only the files in [`TRACK_ALBUM_MOVE_FILES`] update
/// `local_tracks.local_album_id` on existing rows, each listed mover symbol
/// (and family builder) is invoked only in its one listed caller file, and
/// no migration other than `0229_per_user_libraries.sql` moves tracks or
/// recreates a `library_user_albums` trigger on `local_tracks`.
#[test]
fn only_listed_code_moves_track_albums() {
    let update_tracks = Regex::new(
        r#"(?is)\bUPDATE(?:\s+OR\s+\w+)?\s+(?:main\s*\.\s*)?(?:\\?"local_tracks\\?"|`local_tracks`|\[local_tracks\]|\blocal_tracks\b)[^;]*\bSET\b[^;]*"#,
    )
    .unwrap();
    let upsert_tracks = Regex::new(
        r#"(?is)\bINSERT(?:\s+OR\s+\w+)?\s+INTO\s+(?:main\s*\.\s*)?(?:\\?"local_tracks\\?"|`local_tracks`|\[local_tracks\]|\blocal_tracks\b)[^;]*\bDO\s+UPDATE\s+SET\b[^;]*"#,
    )
    .unwrap();
    let assigned = Regex::new(
        r#"(?is)(?:\bSET|,)(?:\s|\\|\n)*(?:(?:\\?"local_album_id\\?"|`local_album_id`|\[local_album_id\]|\blocal_album_id\b)(?:\s|\\|\n)*=|\([^)=]*(?:\\?"local_album_id\\?"|`local_album_id`|\[local_album_id\]|\blocal_album_id\b)[^)=]*\)(?:\s|\\|\n)*=)"#,
    )
    .unwrap();
    let sources = workspace_sources();
    let mut used = vec![false; TRACK_ALBUM_MOVE_FILES.len()];
    let mut wrong = Vec::new();
    for source in &sources {
        if source.is_unit_test_file() {
            continue;
        }
        let code = source.shipping_code();
        let line_of = |at: usize| code[..at].matches('\n').count() + 1;
        for found in update_tracks
            .find_iter(&code)
            .chain(upsert_tracks.find_iter(&code))
        {
            if !assigned.is_match(found.as_str()) {
                continue;
            }
            match TRACK_ALBUM_MOVE_FILES
                .iter()
                .position(|place| source.path == place.path)
            {
                Some(at) => used[at] = true,
                None => wrong.push(format!(
                    "{}:{}: updates local_tracks.local_album_id outside TRACK_ALBUM_MOVE_FILES",
                    source.path,
                    line_of(found.start()),
                )),
            }
        }
    }
    for (place, used) in TRACK_ALBUM_MOVE_FILES.iter().zip(used) {
        if !used {
            wrong.push(format!(
                "{}: listed in TRACK_ALBUM_MOVE_FILES, but nothing there updates local_tracks.local_album_id; remove the entry ({})",
                place.path, place.why
            ));
        }
    }

    // Check that each mover statement and family builder is only called from
    // its one listed caller file (and at most once there).
    for mover in TRACK_ALBUM_MOVERS {
        let pattern = Regex::new(&format!(r"\b{}\b", regex::escape(mover.symbol))).unwrap();
        let mut caller_hits = 0usize;
        for source in &sources {
            if source.is_unit_test_file() || !source.path.starts_with(mover.scope) {
                continue;
            }
            if source.path == mover.defined_in {
                continue;
            }
            let code = source.shipping_code();
            let count = pattern.find_iter(&code).count();
            if count == 0 {
                continue;
            }
            if mover.caller == Some(source.path.as_str()) {
                caller_hits += count;
                if count > 1 {
                    wrong.push(format!(
                        "{}: invokes {} {count} times; review each call site and keep one per listed caller",
                        source.path, mover.symbol
                    ));
                }
            } else {
                wrong.push(format!(
                    "{}: references track-album mover {} outside its listed caller ({:?})",
                    source.path, mover.symbol, mover.caller
                ));
            }
        }
        if let Some(caller) = mover.caller
            && caller_hits == 0
        {
            wrong.push(format!(
                "{caller}: listed as caller of {}, but never invokes it; remove stale entry",
                mover.symbol
            ));
        }
    }
    // `MOVE_ALBUM_TRACKS` is scoped to scan/ and corrections/ above; make sure
    // no shipping file outside those two folders mentions it either.
    let move_album_tracks = Regex::new(r"\bMOVE_ALBUM_TRACKS\b").unwrap();
    for source in &sources {
        if source.is_unit_test_file()
            || source.path.starts_with("library/src/scan/")
            || source.path.starts_with("library/src/corrections/")
        {
            continue;
        }
        let code = source.shipping_code();
        if move_album_tracks.is_match(&code) {
            wrong.push(format!(
                "{}: references MOVE_ALBUM_TRACKS outside scan/ and corrections/",
                source.path
            ));
        }
    }

    // Also guard `server/migrations/`: no migration other than the immutable
    // `0229_per_user_libraries.sql` may move `local_tracks.local_album_id` or
    // recreate a trigger on `local_tracks` that writes `library_user_albums`.
    let trigger_on_tracks = Regex::new(
        r#"(?is)\bCREATE\s+(?:TEMP(?:ORARY)?\s+)?TRIGGER\b.*?\bON\s+(?:main\s*\.\s*)?(?:"local_tracks"|`local_tracks`|\[local_tracks\]|\blocal_tracks\b).*?\bBEGIN\b.*?\bEND\s*;"#,
    )
    .unwrap();
    let writes_holdings = Regex::new(
        r#"(?is)\b(?:INSERT(?:\s+OR\s+\w+)?\s+INTO|UPDATE(?:\s+OR\s+\w+)?|DELETE\s+FROM)\s+(?:main\s*\.\s*)?(?:"library_user_albums"|`library_user_albums`|\[library_user_albums\]|\blibrary_user_albums\b)|\btrg_library_user_albums_follow_tracks\b"#,
    )
    .unwrap();
    let migrations_dir = server_dir().join("migrations");
    let mut migration_files: Vec<_> = std::fs::read_dir(&migrations_dir)
        .expect("server/migrations readable")
        .filter_map(|entry| {
            let path = entry.expect("migration dir entry").path();
            (path.extension().and_then(|e| e.to_str()) == Some("sql")).then_some(path)
        })
        .collect();
    migration_files.sort();
    for path in migration_files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf-8 migration filename");
        if name == "0229_per_user_libraries.sql" {
            continue;
        }
        let raw = std::fs::read_to_string(&path).expect("migration readable");
        let sql = strip_sql_comments(&raw);
        for found in update_tracks
            .find_iter(&sql)
            .chain(upsert_tracks.find_iter(&sql))
        {
            if assigned.is_match(found.as_str()) {
                wrong.push(format!(
                    "migrations/{name}: updates local_tracks.local_album_id; review holdings carry before landing"
                ));
            }
        }
        for found in trigger_on_tracks.find_iter(&sql) {
            if writes_holdings.is_match(found.as_str()) {
                wrong.push(format!(
                    "migrations/{name}: creates a local_tracks trigger writing library_user_albums; migration 0230 replaced that trigger with statement-level calls"
                ));
            }
        }
    }

    assert!(
        wrong.is_empty(),
        "every update of local_tracks.local_album_id must carry per-user holdings \
         and be listed in TRACK_ALBUM_MOVE_FILES / TRACK_ALBUM_MOVERS:\n{}",
        wrong.join("\n")
    );
}

/// The library reads in `catalog/src/local/sql/` that answer for everyone
/// and take no view. Only `catalog::local` can name them (`pub(super)`);
/// inside it, only the files in [`EVERYONES_READERS`] may.
const EVERYONES_READS: &[&str] = &[
    "ALBUM_COUNT",
    "FAVORITE_ALBUM_COUNT",
    "ARTIST_TOTALS",
    "FAVORITE_ARTIST_TOTALS",
    "TRACK_COUNT_LIKE",
    "FAVORITE_TRACK_COUNT_LIKE",
    "TRACK_TOTAL",
    "STATS",
    "STATS_FORMATS",
    "RECENT_ALBUM_IDS",
    "DECADES",
    "DECADE_COVER_LOCAL",
    "DECADE_COVER_GROUP",
    "GENRES",
    "ALBUM_FORMAT_COUNTS",
    "LED_ALBUM_COUNT",
    "APPEARANCE_COUNT",
    "album_page",
    "album_key_at",
    "album_letters",
    "favorite_album_page",
    "artist_page_shapes",
    "artist_key_at",
    "artist_letters",
    "artist_scope_count",
    "favorite_artist_page_shapes",
    "favorite_artist_scope_count",
    "track_page_like",
    "track_page_words",
    "track_key_at_like",
    "track_key_at_words",
    "track_letters_like",
    "track_letters_words",
    "track_count_words",
    "favorite_track_page_like",
    "favorite_track_page_words",
    "favorite_track_count_words",
    "PLAYER_NATURAL_KEYS",
    "TRACK_KEY_SPAN",
    "PLAYER_LISTED_TRACK_COUNT",
];

/// The files that may name [`EVERYONES_READS`], each running them only
/// where the reader's view narrows nothing.
const EVERYONES_READERS: &[Place] = &[
    place(
        "catalog/src/local/sqlite/",
        "the library lists, on their `ViewScope::Everything` branch",
    ),
    place(
        "catalog/src/local/view/",
        "the server's size, each aggregate's `Everything` lead, and the player apps' \
         whole-library shortcuts (drawn keys, deep-page checkpoints), taken only where the \
         caller's view narrows nothing",
    ),
    place(
        "catalog/src/local/rules/eval.rs",
        "a rule's track total over everything, the `ViewLead::Everything` arm",
    ),
    place(
        "catalog/src/local/rules/summary.rs",
        "a saved smart playlist's catalog complement count over everything, where the view \
         narrows nothing",
    ),
    place(
        "catalog/src/local/rules/albums/eval.rs",
        "an album rule's count and letters over everything, the `ViewLead::Everything` arm",
    ),
    place(
        "catalog/src/local/player/tracks.rs",
        "the player apps' maintained totals, taken only where the caller's view narrows \
         nothing",
    ),
];

/// Inside `catalog/src/`, only [`EVERYONES_READERS`] name a read in
/// [`EVERYONES_READS`], by path or by import, so a new caller cannot skip
/// the reader's view. The leak check in `persist_schema` exempts those
/// reads on that ground.
#[test]
fn only_listed_code_reads_everyones_library() {
    let call = Regex::new(&format!(
        r"sql::(?:\{{[^}}]*\b)?(?:{})\b",
        EVERYONES_READS.join("|")
    ))
    .unwrap();
    let mut used = vec![false; EVERYONES_READERS.len()];
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if !source.path.starts_with("catalog/src/")
            || source.path.starts_with("catalog/src/local/sql/")
            || source.is_unit_test_file()
            || source.is_test_support_file()
        {
            continue;
        }
        let code = source.shipping_code();
        for found in call.find_iter(&code) {
            match EVERYONES_READERS
                .iter()
                .position(|place| source.path.starts_with(place.path))
            {
                Some(at) => used[at] = true,
                None => wrong.push(format!(
                    "{}:{}: {}",
                    source.path,
                    code[..found.start()].matches('\n').count() + 1,
                    found.as_str()
                )),
            }
        }
    }
    for (place, used) in EVERYONES_READERS.iter().zip(used) {
        if !used {
            wrong.push(format!(
                "{}: allowed to read everyone's library, but nothing there does; remove the entry ({})",
                place.path, place.why
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "a read of everyone's library skips the reader's view; read through \
         catalog::local::view, or review the caller and list it in EVERYONES_READERS:\n{}",
        wrong.join("\n")
    );
}

/// What the identity module may use from the rest of the library crate,
/// each with its reason. Anything else it needs moves into the module, so
/// the commands never reach back into the areas that call them.
const IDENTITY_USES: &[(&str, &str)] = &[
    ("catalog_revision", "moves the catalog revision"),
    (
        "clock",
        "turns the seconds it is given into the milliseconds its rows keep",
    ),
    (
        "corrections::continuation",
        "carries a file's history onto the files a match placed; reads identity rows, writes none",
    ),
    (
        "corrections::copy_join",
        "joins copies of one edition after an accepted match lands; reads identity rows and merges through identity",
    ),
    (
        "corrections::release_join",
        "joins a replaced file to the one that took its place; reads identity rows, writes none",
    ),
    (
        "holdings::follow_moved_albums",
        "carries an album's holders back when an undo moves its tracks",
    ),
    (
        "management::automatic::drop_unstamped",
        "clears unstamped automatic management queue rows when an album is declined",
    ),
    (
        "management::automatic::queue",
        "queues the album for automatic management, one statement",
    ),
    (
        "management::automatic::stamp_retag_followed",
        "the undo of a join of copies puts back the copy's \"retagged by hand\" stamp",
    ),
    (
        "identify::queue",
        "offers the album to identification and reads its input revision",
    ),
    ("identify::models", "the identity rows' data types"),
    ("catalog_actions::ActionKind", "the audit row's kind"),
    ("catalog_actions::CatalogAction", "the audit row"),
    ("catalog_actions::record_action", "the audit row"),
    (
        "reviews::settle_reviews",
        "closes an album's pending reviews",
    ),
    ("matching::Release", "the stored release document's type"),
    (
        "accepted",
        "its own SQL definition, exported at the crate root for the areas above",
    ),
    (
        "mbid_shape",
        "its own SQL definition, exported at the crate root for the areas above",
    ),
    (
        "not_yet_identified",
        "its own SQL definition, exported at the crate root for the areas above",
    ),
    (
        "names_another_group",
        "its own SQL definition, exported at the crate root for the areas above",
    ),
    (
        "owns_group",
        "its own SQL definition, exported at the crate root for the areas above",
    ),
    (
        "group_copies",
        "its own SQL definition, exported at the crate root for the areas above",
    ),
    (
        "persons_choice",
        "its own SQL definition, exported at the crate root for the areas above",
    ),
];

/// The use tree that starts `rest`: a path, ending in a name, `*` or a
/// brace group, which is taken whole however deep its groups nest.
fn use_tree(rest: &str) -> &str {
    let mut depth = 0usize;
    for (at, letter) in rest.char_indices() {
        match letter {
            '{' => depth += 1,
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    return &rest[..=at];
                }
            }
            _ if depth > 0 => {}
            letter if letter.is_alphanumeric() || matches!(letter, '_' | ':' | '*') => {}
            _ => return &rest[..at],
        }
    }
    rest
}

/// Every path a use tree names, its groups expanded, a rename dropped and
/// `self` read as the group's own path.
fn expand_use_tree(tree: &str) -> Vec<String> {
    let tree = tree.trim();
    let Some((prefix, inner)) = tree.strip_suffix('}').and_then(|head| head.split_once('{')) else {
        return tree
            .split_whitespace()
            .next()
            .map(|path| vec![path.to_owned()])
            .unwrap_or_default();
    };
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    for (at, letter) in inner.char_indices() {
        match letter {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&inner[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .flat_map(|part| {
            if part == "self" || part.starts_with("self ") {
                vec![prefix.trim_end_matches("::").to_owned()]
            } else {
                expand_use_tree(part)
                    .into_iter()
                    .map(|path| format!("{prefix}{path}"))
                    .collect()
            }
        })
        .collect()
}

/// The module a source file is, as a path from its crate's root:
/// `library/src/identity/sql.rs` is `identity::sql`, a `mod.rs` its folder.
fn module_of(path: &str) -> Vec<&str> {
    let within = path.split_once("/src/").map_or(path, |(_, within)| within);
    let mut module: Vec<&str> = within.split('/').collect();
    if let Some(file) = module.pop() {
        let name = file.trim_end_matches(".rs");
        if !matches!(name, "mod" | "lib" | "main") {
            module.push(name);
        }
    }
    module
}

/// The identity module uses only what [`IDENTITY_USES`] lists from the
/// rest of the crate, and every listed use is still made. A path is read
/// from `crate::` or resolved from `super::`, its groups expanded.
#[test]
fn the_identity_module_uses_only_what_it_lists() {
    let path = Regex::new(r"\b(?:crate|((?:super::)*super))::").unwrap();
    let mut used = vec![false; IDENTITY_USES.len()];
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if !source.path.starts_with(IDENTITY.path) {
            continue;
        }
        let code = source.shipping_code();
        let module = module_of(&source.path);
        for found in path.captures_iter(&code) {
            let whole = found.get(0).unwrap();
            let line = code[..whole.start()].matches('\n').count() + 1;
            let base: Vec<&str> = match found.get(1) {
                None => Vec::new(),
                Some(supers) => {
                    let up = supers.as_str().matches("super").count();
                    let Some(kept) = module.len().checked_sub(up) else {
                        wrong.push(format!(
                            "{}:{line}: `super::` above the crate root",
                            source.path
                        ));
                        continue;
                    };
                    module[..kept].to_vec()
                }
            };
            let tree = use_tree(&code[whole.end()..]);
            for item in expand_use_tree(tree) {
                let item = base
                    .iter()
                    .copied()
                    .chain(std::iter::once(item.as_str()))
                    .collect::<Vec<_>>()
                    .join("::");
                if item == "identity" || item.starts_with("identity::") {
                    continue;
                }
                let allowed = IDENTITY_USES.iter().position(|(listed, _)| {
                    item == *listed || item.starts_with(&format!("{listed}::"))
                });
                match allowed {
                    Some(at) => used[at] = true,
                    None => wrong.push(format!("{}:{line}: uses crate::{item}", source.path)),
                }
            }
        }
    }
    for ((listed, why), used) in IDENTITY_USES.iter().zip(used) {
        if !used {
            wrong.push(format!(
                "crate::{listed}: listed, but the identity module no longer uses it; remove the entry ({why})"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "the identity module reaches outside what it lists:\n{}",
        wrong.join("\n")
    );
}

/// A read of identity that shipping code outside `library/src/identity/`
/// writes by hand: each listed file with how many it holds and why. A new
/// one goes through the module's named definitions, or is listed here.
struct IdentityRead {
    what: &'static str,
    /// Only files under these are read; empty reads every file.
    within: &'static [&'static str],
    sites: &'static [(&'static str, usize, &'static str)],
}

/// Counts what `find` reports in each file the read covers, outside the
/// identity module, against the read's listed sites.
fn identity_read_holds(read: &IdentityRead, find: impl Fn(&str) -> usize) -> Vec<String> {
    let mut found = std::collections::BTreeMap::new();
    for source in workspace_sources() {
        let covered = read.within.is_empty()
            || read
                .within
                .iter()
                .any(|place| source.path.starts_with(place));
        if !covered || source.path.starts_with(IDENTITY.path) {
            continue;
        }
        let count = find(&source.shipping_code());
        if count > 0 {
            found.insert(source.path.clone(), count);
        }
    }
    let mut wrong = Vec::new();
    for (path, count) in &found {
        match read.sites.iter().find(|(listed, _, _)| listed == path) {
            Some((_, want, _)) if want == count => {}
            Some((_, want, why)) => wrong.push(format!(
                "{path}: {count} found, {want} listed ({why}); {}",
                read.what
            )),
            None => wrong.push(format!("{path}: {count} found, none listed; {}", read.what)),
        }
    }
    for (path, want, why) in read.sites {
        if !found.contains_key(*path) {
            wrong.push(format!(
                "{path}: {want} listed, none found; remove the entry ({why})"
            ));
        }
    }
    wrong
}

/// Names the match flag table, where `match_flagged!` and
/// `named_group_guess!` say what the flags mean.
const MATCH_STATE_READS: IdentityRead = IdentityRead {
    what: "names library_album_match_state",
    within: &[],
    sites: &[
        (
            "library/src/edition/sql.rs",
            3,
            "the albums waiting on a check and an album's edition view show the flag itself",
        ),
        (
            "library/src/management/sql.rs",
            1,
            "tagging's match gate reads the flag's state and reason",
        ),
        (
            "library/src/identify/sql.rs",
            2,
            "identification reads the flag it decides on and folds it into its input stamp",
        ),
        (
            "library/src/repairs/sql.rs",
            1,
            "track-ID backfill reads candidates_json on the match state row",
        ),
        (
            "library/src/corrections/sql.rs",
            1,
            "the retag join waits on every flag but that of a chosen edition that fitted no file",
        ),
        (
            "library/src/identify/sqlite/tests.rs",
            2,
            "a unit test seeds and asserts the person's decline flag directly",
        ),
    ],
};

/// Writes the recording rule out, where `recording_mbid!` states it.
const RECORDING_READS: IdentityRead = IdentityRead {
    what: "a COALESCE of a recording row and the tag's id",
    within: &[],
    sites: &[],
};

/// Tells a decision source by its stored name, where `PERSONS` and
/// `REVISABLE` name the sets.
const DECISION_SOURCE_READS: IdentityRead = IdentityRead {
    what: "compares decision_source to a literal",
    within: &[],
    sites: &[
        (
            "library/src/edition/sql.rs",
            1,
            "a match by hand stands only on the manual row it wrote",
        ),
        (
            "library/src/scan/sql.rs",
            1,
            "only an automatic match is unsettled; a row the tags carried rests on stronger evidence",
        ),
        (
            "catalog/src/youtube/sql.rs",
            1,
            "a YouTube link's held tracks keep their own stricter rule",
        ),
        (
            "tool/src/import/carry/sql.rs",
            3,
            "the offline import reads the pin rows it has just written as a person's, and moves a pin over a match v2's own importer made",
        ),
    ],
};

/// Reads the release group a file's tags name, where `owns_group!` says
/// what the tags may own.
const TAG_GROUP_READS: IdentityRead = IdentityRead {
    what: "reads embedded_release_group_mbid",
    within: &["acquire/src/", "catalog/src/", "media/src/", "compat/src/"],
    sites: &[
        (
            "catalog/src/discover/radio/sql.rs",
            3,
            "radio sends an unidentified album's tag group, as the players do, and \
             radio_tracks_of_albums prefilters via the embedded_release_group_mbid index",
        ),
        (
            "catalog/src/discover/sql.rs",
            1,
            "the Daily Mixes send an unidentified album's tag group, as the players do",
        ),
        (
            "catalog/src/local/sql/mod.rs",
            2,
            "ARTIST_SONGS keys owns_group! by a track's tag group to find the copy it plays",
        ),
        (
            "catalog/src/local/sql/player.rs",
            1,
            "player_album_ids sends an unidentified album's tag ids to player apps",
        ),
        (
            "acquire/src/landing/sql.rs",
            2,
            "the landing keeps copies on an album whose files' tags disagree, which own nothing",
        ),
    ],
};

/// The text inside each `COALESCE(..)` call, its brackets balanced, so a
/// call written across lines and strings is read whole.
fn coalesce_arguments(code: &str) -> Vec<&str> {
    let call = Regex::new(r"(?i)\bCOALESCE\s*\(").unwrap();
    call.find_iter(code)
        .filter_map(|found| {
            let start = found.end();
            let mut depth = 1usize;
            for (at, letter) in code[start..].char_indices() {
                match letter {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(&code[start..start + at]);
                        }
                    }
                    _ => {}
                }
            }
            None
        })
        .collect()
}

/// Shipping code outside `library/src/identity/` reads identity through
/// the definitions there: the match flags through `match_flagged!` and
/// `named_group_guess!`, a track's recording through `recording_mbid!`,
/// the decision sources through `PERSONS` and `REVISABLE`, and the group
/// a file's tags name, above the library, through `owns_group!`. Each
/// file that still writes one out is listed with its count and reason.
#[test]
fn identity_reads_go_through_their_definitions() {
    let match_state = Regex::new(r"\blibrary_album_match_state\b").unwrap();
    let recording = Regex::new(r"\brecording_mbid\b").unwrap();
    let tag = Regex::new(r"\bembedded_recording_mbid\b").unwrap();
    let decision_source = Regex::new(
        r"(?i)(?:\bWHERE|\bAND|\bOR|\bWHEN|\bON|\()[\s\\]*(?:\w+\.)?decision_source[\s\\]*(?:=|<>|!=|\bIS\b(?:[\s\\]+NOT\b)?|(?:\bNOT[\s\\]+)?\bIN\b)[\s\\]*\(?[\s\\]*'",
    )
    .unwrap();
    let tag_group = Regex::new(r"\bembedded_release_group_mbid\b").unwrap();
    let mut wrong = identity_read_holds(&MATCH_STATE_READS, |code| {
        match_state.find_iter(code).count()
    });
    wrong.extend(identity_read_holds(&RECORDING_READS, |code| {
        coalesce_arguments(code)
            .into_iter()
            .filter(|arguments| recording.is_match(arguments) && tag.is_match(arguments))
            .count()
    }));
    wrong.extend(identity_read_holds(&DECISION_SOURCE_READS, |code| {
        decision_source.find_iter(code).count()
    }));
    wrong.extend(identity_read_holds(&TAG_GROUP_READS, |code| {
        tag_group.find_iter(code).count()
    }));
    assert!(
        wrong.is_empty(),
        "read identity through library/src/identity/, or list the file with its reason:\n{}",
        wrong.join("\n")
    );
}

/// Names a person's decline reason string literal outside
/// `library/src/identity/`, where `declined_flag!`, `DETACHED_BY_PERSON`,
/// and `AUTOMATIC_EDITION_UNDONE` define the set once.
const DECLINE_REASON_READS: IdentityRead = IdentityRead {
    what: "names a decline reason literal directly",
    within: &[],
    sites: &[(
        "library/src/reasons.rs",
        4,
        "human-readable descriptions of match reason codes",
    )],
};

fn decline_reason_violations(sources: &[Source], read: &IdentityRead) -> Vec<String> {
    let literal = Regex::new(r"(?i)\b(?:DETACHED_BY_PERSON|AUTOMATIC_EDITION_UNDONE)\b").unwrap();
    let mut found = std::collections::BTreeMap::new();
    for source in sources {
        if source.path.starts_with(IDENTITY.path)
            || source.is_unit_test_file()
            || source.is_test_support_file()
        {
            continue;
        }
        let (_, literals) = split_literals(&source.shipping_code());
        let count: usize = literals
            .iter()
            .map(|(_, value)| literal.find_iter(value).count())
            .sum();
        if count > 0 {
            found.insert(source.path.clone(), count);
        }
    }
    let mut wrong = Vec::new();
    for (path, count) in &found {
        match read.sites.iter().find(|(listed, _, _)| listed == path) {
            Some((_, want, _)) if want == count => {}
            Some((_, want, why)) => wrong.push(format!(
                "{path}: {count} found, {want} listed ({why}); {}",
                read.what
            )),
            None => wrong.push(format!("{path}: {count} found, none listed; {}", read.what)),
        }
    }
    for (path, want, why) in read.sites {
        if !found.contains_key(*path) {
            wrong.push(format!(
                "{path}: {want} listed, none found; remove the entry ({why})"
            ));
        }
    }
    wrong
}

/// Shipping code outside `library/src/identity/` and `library/src/reasons.rs`
/// never spells `'DETACHED_BY_PERSON'` or `'AUTOMATIC_EDITION_UNDONE'` as raw
/// literals; it uses `declined_flag!` or the shared constants in `identity`.
#[test]
fn decline_reasons_stay_in_identity() {
    let wrong = decline_reason_violations(&workspace_sources(), &DECLINE_REASON_READS);
    assert!(
        wrong.is_empty(),
        "use library/src/identity/ constants or declined_flag! instead of raw decline literals:\n{}",
        wrong.join("\n")
    );

    let bait = [
        Source {
            path: "library/src/bait_sql.rs".to_owned(),
            text: "const Q: &str = \"WHERE reason_code = 'DETACHED_BY_PERSON'\";\n\
                   const R: &str = \"AUTOMATIC_EDITION_UNDONE\";\n\
                   const CONT: &str = \"WHERE reason_code = 'DETACHED_\\\n\
                       BY_PERSON'\";\n\
                   const LIKE: &str = \"WHERE reason_code LIKE '%DETACHED_BY_PERSON%'\";\n\
                   const LOWER: &str = \"automatic_edition_undone\";\n"
                .to_owned(),
        },
        Source {
            path: "library/src/ok_const.rs".to_owned(),
            text: "// 'DETACHED_BY_PERSON' and \"AUTOMATIC_EDITION_UNDONE\" in a comment\n\
                   /* 'DETACHED_BY_PERSON' */\n\
                   use crate::identity::DETACHED_BY_PERSON;\n\
                   fn f() -> &'static str { DETACHED_BY_PERSON }\n"
                .to_owned(),
        },
        Source {
            path: "library/src/identity/ok.rs".to_owned(),
            text: "pub const X: &str = \"DETACHED_BY_PERSON\";\n".to_owned(),
        },
        Source {
            path: "library/src/identify/sqlite/tests.rs".to_owned(),
            text: "const T: &str = \"'DETACHED_BY_PERSON'\";\n".to_owned(),
        },
    ];
    let caught = decline_reason_violations(
        &bait,
        &IdentityRead {
            what: "names a decline reason literal directly",
            within: &[],
            sites: &[],
        },
    );
    assert_eq!(
        caught.len(),
        1,
        "expected only bait_sql.rs caught: {caught:#?}"
    );
    assert!(
        caught[0].starts_with("library/src/bait_sql.rs: 5 found"),
        "{caught:#?}"
    );
}

/// Where long-lived tasks start: the loop supervisor (`kernel/src/jobs/`)
/// and the database's own threads (`kernel/src/db/`), which stop with
/// `DbRuntime::shutdown`, and the provider cache's writer, which stops with
/// `CacheDb::shutdown_within`. Any other spawn in shipping code is listed
/// below with its count in that file and why it is not a loop: work a
/// request or a loop starts and waits for, or that logs its own end.
const SPAWN_PLACES: &[&str] = &["kernel/src/jobs/", "kernel/src/db/"];

const UPLOAD_CLEANUP: &str = "removes unused uploads when the request's guard drops";
const SPOOL_CLEANUP: &str =
    "unlinks a temporary stream spool file off async worker threads when Spool drops";
const LIBRARY_CHECK: &str = "the library folder check, bounded by a timeout; one that hangs is left to end and none starts beside it";
const ROOM_CHECK: &str =
    "an upload's free-space check, bounded by a timeout; left to finish if the filesystem hangs";
const SETUP_FOLDER_LOOK: &str = "the setup guide's folder look, bounded by a timeout and serialized by a turn lock; one that hangs is left to end";
const CATALOG_LONG_READ: &str = "on_blocking_thread wrapper for catalog long-pool reads and the detached single-flight missing-tracks pass";
const DISK_WATCH_READ: &str = "a free-space read of one folder, bounded by a timeout; one that hangs is left to end and none of the same folder starts beside it";
const BUNDLE_READS: &str =
    "the support bundle's local file reads, bounded by a timeout; left to finish if a disk hangs";
const FAULT_SPACE: &str = "the free-space read behind a 5xx, bounded by a timeout; one that hangs is left to end and none starts beside it";
const DROP_IMPORT: &str = "a drop import a request starts; it logs its own end";
const HELD_ACTION: &str = "a held action a request starts and waits for, run detached so a dropped request cannot leave its entry claimed";
const PREFS_SAVE: &str = "a listening settings save a request starts and waits for, run detached so a dropped request cannot leave a saved privacy choice unapplied";
const MIX_REFRESH: &str = "a personal-mix refresh a request starts; it logs its own end";
const SEARCH: &str = "an acquire search a request starts; it logs its own end";
const WORKER_CHILD: &str = "a landing or review the download worker waits for";
const CATALOG_WARM: &str =
    "a background catalog warm a read starts, once per key; it logs its own end";
const DISCOVER_BUILD: &str = "a discover or home build a visit starts; it logs its own end";
const SESSION_TOUCH: &str = "a session's last-seen touch, queued off the request path, one per session; it logs its own failure";
const WARM_ENQUEUE: &str =
    "a page's image warm, queued off the request path; it logs its own failure";
const COVER_FLIGHT: &str =
    "a cover fetch that still lands in the cache when its request stops waiting";
const COVER_INDEX_LOAD: &str = "the cover cache index load a library view starts once, so the view never waits on the disk; its file work logs its own failure";
const ROOT_IO_BOUNDED: &str = "per-root bounded blocking I/O; releases its worker permit on timeout or drop while fencing the root path until the OS call returns";
const TRANSCODE: &str = "ffmpeg's output pump and stderr reader, bound to one transcode";
const PLUGIN_EVENTS: &str = "plugin event deliveries, each bounded by its call timeout";
const PLUGIN_REPLACED: &str =
    "stops a replaced plugin runtime off the request path; plugin lifecycle";
const PLUGIN_CHILD: &str =
    "the plugin child's I/O pumps and host-call answers, ended with its pipes";
const SHARED_FLIGHT: &str =
    "a coalesced flight that runs to its end when every caller stopped waiting, and logs a panic";
const PROVIDER_FETCH: &str = "a provider fetch shared by its callers, which stores its answer when they stop waiting and logs a panic";
const HTTP_SERVER: &str = "the HTTP server, joined by serve at the shutdown deadline";
const UPGRADE_RUN: &str = "an upgrade tool run a signed-in admin starts in upgrade mode; it records its own end, and the mode's stop kills its child";
const PROBLEM_CHECKS: &str = "the problems list's folder checks, one at a time and kept a minute; one that hangs is left to end and none starts beside it";
const FOLDER_LISTING: &str = "a folder listing its asker waits on up to a deadline; one that hangs is left to end, and at most four run at once";
const SPEAKER_WHOLE_CONVERT: &str = "a bounded disk-backed FLAC conversion for remote speaker playback, deduplicated per cache key and gated by TranscodeGate";
const SPEAKER_ENQUEUE_BATCH: &str = "background 16-item UPnP AddMultipleURIsToQueue batches after the initial batch starts playback, cancelled on session teardown";
const PENDING_SESSION_CLEANUP: &str =
    "removes and stops a cancelled pending speaker session inserted before UPnP load_and_play";

const SPAWN_SITES: &[(&str, usize, &str)] = &[
    ("acquire/src/downloads/worker/landings.rs", 1, WORKER_CHILD),
    ("acquire/src/downloads/worker/review.rs", 1, WORKER_CHILD),
    ("acquire/src/drop_import/mod.rs", 1, DROP_IMPORT),
    ("acquire/src/held/http.rs", 1, HELD_ACTION),
    ("acquire/src/requests/mix.rs", 1, MIX_REFRESH),
    ("acquire/src/search_jobs/mod.rs", 1, SEARCH),
    ("auth/src/sqlite/api_keys.rs", 1, SESSION_TOUCH),
    ("auth/src/sqlite/app_passwords.rs", 1, SESSION_TOUCH),
    ("auth/src/sqlite/sessions.rs", 1, SESSION_TOUCH),
    ("catalog/src/artwork/artist_fetch.rs", 1, COVER_FLIGHT),
    ("catalog/src/artwork/cache/mod.rs", 1, COVER_INDEX_LOAD),
    ("catalog/src/artwork/covers_fetch.rs", 1, COVER_FLIGHT),
    ("catalog/src/artwork/warm.rs", 1, WARM_ENQUEUE),
    ("catalog/src/discover/content.rs", 1, DISCOVER_BUILD),
    ("catalog/src/discover/home/mod.rs", 1, DISCOVER_BUILD),
    ("catalog/src/discover/page/mod.rs", 2, DISCOVER_BUILD),
    (
        "catalog/src/metadata/artist/discography.rs",
        1,
        CATALOG_WARM,
    ),
    (
        "catalog/src/metadata/discovery/top_songs.rs",
        1,
        CATALOG_WARM,
    ),
    ("catalog/src/metadata/search.rs", 1, CATALOG_WARM),
    (
        "compat/src/speakers/sonos_local/mod.rs",
        1,
        SPEAKER_ENQUEUE_BATCH,
    ),
    ("compat/src/speakers/poll.rs", 1, PENDING_SESSION_CLEANUP),
    ("library/src/scan/roots.rs", 1, FOLDER_LISTING),
    ("media/src/playback/listening_routes.rs", 1, PREFS_SAVE),
    ("media/src/stream/transcode.rs", 2, TRANSCODE),
    ("media/src/stream/whole.rs", 1, SPEAKER_WHOLE_CONVERT),
    ("plugins/src/capabilities/events.rs", 2, PLUGIN_EVENTS),
    ("plugins/src/host.rs", 1, PLUGIN_REPLACED),
    ("plugins/src/process.rs", 5, PLUGIN_CHILD),
    ("providers/src/cache.rs", 1, PROVIDER_FETCH),
    ("providers/src/singleflight.rs", 1, SHARED_FLIGHT),
    ("src/admin/problems.rs", 1, PROBLEM_CHECKS),
    ("src/bootstrap/serve.rs", 1, HTTP_SERVER),
    ("src/upgrade_mode/mod.rs", 1, HTTP_SERVER),
    ("src/upgrade_mode/mod.rs", 2, UPGRADE_RUN),
];

/// Non-awaited `spawn_blocking` sites: detached fire-and-forget cleanup,
/// helper wrappers returning a `JoinHandle`, and timeout-bounded probes that
/// detach if the blocking call hangs past its deadline.
const DETACHED_BLOCKING_SITES: &[(&str, usize, &str)] = &[
    ("acquire/src/downloads/worker/mod.rs", 1, LIBRARY_CHECK),
    ("acquire/src/drop_import/http.rs", 1, ROOM_CHECK),
    ("acquire/src/drop_import/http.rs", 1, UPLOAD_CLEANUP),
    ("acquire/src/setup_folders/mod.rs", 1, SETUP_FOLDER_LOOK),
    ("catalog/src/local/store.rs", 1, CATALOG_LONG_READ),
    ("kernel/src/disk.rs", 1, DISK_WATCH_READ),
    ("library/src/scan/pool.rs", 1, ROOT_IO_BOUNDED),
    ("media/src/stream/plugin_url.rs", 1, SPOOL_CLEANUP),
    ("media/src/stream/whole.rs", 1, SPOOL_CLEANUP),
    ("src/admin/support.rs", 1, BUNDLE_READS),
    ("src/middleware.rs", 1, FAULT_SPACE),
];

/// Every long-lived task runs on the supervisor, so it stops on the one
/// token and shows in the admin jobs view. Awaited `spawn_blocking` calls
/// inherit their caller's lifecycle and are excluded; any other spawn in
/// shipping code is one of the listed sites, and a listed count that no
/// longer matches fails too. A thread built with `thread::Builder` counts
/// at its `.spawn(`.
#[test]
fn every_spawn_is_supervised_or_listed() {
    let pattern = Regex::new(
        r"tokio::spawn\(|task::spawn\(|thread::spawn\(|thread::Builder::new\(\)[^;]*?\.spawn(?:_unchecked)?\(|\b\w*(?:runtime|handle)\.spawn\(",
    )
    .unwrap();
    let mut found: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for source in workspace_sources() {
        if SPAWN_PLACES
            .iter()
            .any(|place| source.path.starts_with(place))
        {
            continue;
        }
        let spawns = pattern.find_iter(&source.shipping_code()).count();
        if spawns > 0 {
            found.insert(source.path.clone(), spawns);
        }
    }
    let mut listed: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for (path, count, _) in SPAWN_SITES {
        *listed.entry((*path).to_owned()).or_default() += count;
    }
    let mut wrong = Vec::new();
    for (path, count) in &found {
        match listed.get(path) {
            Some(want) if want == count => {}
            Some(want) => wrong.push(format!("{path}: {count} spawns, {want} listed")),
            None => wrong.push(format!("{path}: {count} spawns, none listed")),
        }
    }
    for (path, want) in &listed {
        if !found.contains_key(path) {
            wrong.push(format!("{path}: {want} listed, none found"));
        }
    }
    assert!(
        wrong.is_empty(),
        "start long-lived work on the loop supervisor, or list the site with its reason:\n{}",
        wrong.join("\n")
    );
}

/// Index of the delimiter closing the `(`, `[`, or `{` opened at `open`.
/// Expects comments and string/char literals to have been stripped first.
fn closing_delimiter(code: &str, open: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut depth = 0usize;
    for (at, &byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// Index of the `>` closing the `<` opened at `open`, ignoring `->` and `=>`.
/// Expects comments and string/char literals to have been stripped first.
fn closing_angle(code: &str, open: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut depth = 0usize;
    for at in open..bytes.len() {
        match bytes[at] {
            b'<' => depth += 1,
            b'>' if at > 0 && matches!(bytes[at - 1], b'-' | b'=') => {}
            b'>' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// Find the opening `(` of a `spawn_blocking` call (with optional turbofish
/// `::<...>`) whose identifier ends at `ident_end`. Returns `None` for
/// `fn spawn_blocking` definitions or non-call references.
fn spawn_blocking_open_paren(code: &str, ident_start: usize, ident_end: usize) -> Option<usize> {
    let before = code[..ident_start].trim_end();
    if let Some(head) = before.strip_suffix("fn")
        && !head
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return None;
    }
    let bytes = code.as_bytes();
    let mut pos = ident_end;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if code[pos..].starts_with("::") {
        pos += 2;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'<') {
            return None;
        }
        let close = closing_angle(code, pos)?;
        pos = close + 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
    }
    (bytes.get(pos) == Some(&b'(')).then_some(pos)
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn preceded_by_dot_or_path(code: &str, pos: usize) -> bool {
    let before = code[..pos].trim_end();
    before.ends_with('.') || before.ends_with("::")
}

/// Whether the pattern of a `let <pat> [: Ty] = ...` statement (starting just
/// after `let`) binds `ident`, including destructuring patterns like
/// `let (h, _) = ...` or `let Foo { h } = ...`.
fn let_pattern_shadows_ident(after_let: &str, ident: &str) -> bool {
    let bytes = after_let.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
                i += 1;
            }
            b';' => return false,
            b'=' if depth == 0 => return false,
            b':' if bytes.get(i + 1) == Some(&b':') => {
                i += 2;
            }
            b':' if depth == 0 => return false,
            b if is_ident_start(b) => {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                let word = &after_let[start..i];
                if word == ident && !preceded_by_dot_or_path(after_let, start) {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}

/// Scan `tail` (stripped code immediately after `let [mut] <ident> = ...spawn_blocking(...);`)
/// for an unconditional brace-depth-0 `<ident>.await`.
///
/// Rejects if the enclosing scope ends first, if any early-exit token
/// (`return`, `break`, `continue`, `?`) appears at any brace depth before the
/// await, if `let [mut] <ident>` shadows or `drop(<ident>)` drops the handle
/// at depth 0, or if `<ident>.await` is preceded by `.` / `::` (across
/// whitespace) or short-circuiting `&&` / `||` in the same statement.
fn bound_handle_is_awaited(tail: &str, ident: &str) -> bool {
    let bytes = tail.as_bytes();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut short_circuit_in_stmt = false;

    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match byte {
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                if brace_depth == 0 {
                    return false;
                }
                brace_depth -= 1;
                if brace_depth == 0 {
                    let after_close = tail[i + 1..].trim_start();
                    let continues_expr = after_close.starts_with(|c: char| {
                        matches!(
                            c,
                            '=' | '!'
                                | '<'
                                | '>'
                                | '+'
                                | '-'
                                | '*'
                                | '/'
                                | '%'
                                | '^'
                                | '&'
                                | '|'
                                | '.'
                        )
                    }) || after_close.strip_prefix("as").is_some_and(|rest| {
                        !rest
                            .as_bytes()
                            .first()
                            .is_some_and(|c| is_ident_continue(*c))
                    });
                    if !continues_expr {
                        short_circuit_in_stmt = false;
                    }
                }
                i += 1;
            }
            b'(' | b'[' => {
                paren_depth += 1;
                i += 1;
            }
            b')' | b']' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b';' => {
                if brace_depth == 0 {
                    short_circuit_in_stmt = false;
                }
                i += 1;
            }
            b'?' => return false,
            b'&' if brace_depth == 0 && bytes.get(i + 1) == Some(&b'&') => {
                short_circuit_in_stmt = true;
                i += 2;
            }
            b'|' if brace_depth == 0 && bytes.get(i + 1) == Some(&b'|') => {
                short_circuit_in_stmt = true;
                i += 2;
            }
            b if is_ident_start(b) => {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                let word = &tail[start..i];
                let raw_ident = tail[..start].ends_with("r#");
                if !raw_ident && matches!(word, "return" | "break" | "continue") {
                    return false;
                }
                if word == ident && !preceded_by_dot_or_path(tail, start) {
                    let rest = tail[i..].trim_start();
                    if rest.starts_with('=') && !rest.starts_with("==") && !rest.starts_with("=>") {
                        return false;
                    }
                }
                if brace_depth != 0 {
                    continue;
                }
                if !raw_ident && word == "else" {
                    short_circuit_in_stmt = true;
                    continue;
                }
                if raw_ident {
                    continue;
                }
                if word == "let" {
                    if let_pattern_shadows_ident(&tail[i..], ident) {
                        return false;
                    }
                    continue;
                }
                if word == "drop" {
                    let rest = tail[i..].trim_start();
                    if let Some(after_open) = rest.strip_prefix('(') {
                        let inner = after_open.trim_start();
                        if let Some(after_ident) = inner.strip_prefix(ident)
                            && !after_ident
                                .as_bytes()
                                .first()
                                .is_some_and(|c| is_ident_continue(*c))
                            && after_ident.trim_start().starts_with(')')
                        {
                            return false;
                        }
                    }
                    continue;
                }
                if word == ident
                    && paren_depth == 0
                    && !short_circuit_in_stmt
                    && !preceded_by_dot_or_path(tail, start)
                    && let Some(after_dot) = tail[i..].trim_start().strip_prefix('.')
                    && let Some(after_await) = after_dot.trim_start().strip_prefix("await")
                    && !after_await
                        .as_bytes()
                        .first()
                        .is_some_and(|c| is_ident_continue(*c))
                {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}

/// Whether the `spawn_blocking(` call starting at `call_start` (with its
/// opening `(` at `open_paren`) is provably awaited: either immediately
/// followed by `.await`, or bound as `let [mut] <ident> = ...spawn_blocking(...);`
/// (excluding `_`) and unconditionally awaited at brace depth 0 in the same block.
fn is_awaited_blocking_spawn(
    code: &str,
    call_start: usize,
    open_paren: usize,
    let_binding: &Regex,
) -> bool {
    let Some(close) = closing_delimiter(code, open_paren) else {
        return false;
    };
    let rest = &code[close + 1..];
    let after = rest.trim_start();
    if let Some(after_dot) = after.strip_prefix('.') {
        let after_ws = after_dot.trim_start();
        if let Some(tail) = after_ws.strip_prefix("await")
            && !tail
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            return true;
        }
    }
    if !after.starts_with(';') {
        return false;
    }
    let Some(semi_offset) = rest.find(';') else {
        return false;
    };
    let prefix = &code[..call_start];
    let stmt_start = prefix.rfind([';', '{', '}']).map_or(0, |at| at + 1);
    let stmt_head = &prefix[stmt_start..];
    let Some(captures) = let_binding.captures(stmt_head) else {
        return false;
    };
    let ident = &captures[1];
    if ident == "_" {
        return false;
    }
    bound_handle_is_awaited(&code[close + 1 + semi_offset + 1..], ident)
}

fn detached_blocking_violations(sources: &[Source], sites: &[(&str, usize, &str)]) -> Vec<String> {
    let call = Regex::new(r"\bspawn_blocking\b").unwrap();
    let let_binding = Regex::new(
        r"(?s)^\s*let\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*(?::[^=;]+)?=\s*(?:[A-Za-z_][A-Za-z0-9_]*\s*(?:::|\.)\s*)*$",
    )
    .unwrap();
    let mut found: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for source in sources {
        if SPAWN_PLACES
            .iter()
            .any(|place| source.path.starts_with(place))
        {
            continue;
        }
        let (code, _) = split_literals(&source.shipping_code());
        let detached = call
            .find_iter(&code)
            .filter_map(|found| {
                let open_paren = spawn_blocking_open_paren(&code, found.start(), found.end())?;
                Some((found.start(), open_paren))
            })
            .filter(|&(call_start, open_paren)| {
                !is_awaited_blocking_spawn(&code, call_start, open_paren, &let_binding)
            })
            .count();
        if detached > 0 {
            found.insert(source.path.clone(), detached);
        }
    }
    let mut listed: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for (path, count, _) in sites {
        *listed.entry((*path).to_owned()).or_default() += count;
    }
    let mut wrong = Vec::new();
    for (path, count) in &found {
        match listed.get(path) {
            Some(want) if want == count => {}
            Some(want) => wrong.push(format!(
                "{path}: {count} detached blocking spawns, {want} listed"
            )),
            None => wrong.push(format!(
                "{path}: {count} detached blocking spawns, none listed"
            )),
        }
    }
    for (path, want) in &listed {
        if !found.contains_key(path) {
            wrong.push(format!("{path}: {want} listed, none found"));
        }
    }
    wrong
}

/// Every `spawn_blocking` call in shipping code must either be directly
/// awaited (immediate `.await` or bound to a local unconditionally awaited at
/// brace depth 0 in the same scope) or explicitly listed in
/// [`DETACHED_BLOCKING_SITES`] with its reason.
#[test]
fn detached_blocking_spawns_are_listed() {
    let wrong = detached_blocking_violations(&workspace_sources(), DETACHED_BLOCKING_SITES);
    assert!(
        wrong.is_empty(),
        "await spawn_blocking, or list intentional detached work in DETACHED_BLOCKING_SITES:\n{}",
        wrong.join("\n")
    );

    // Keep every bait case in its own async fn so no case can accidentally
    // rely on a later case's `?` or `return`.
    let bait = [Source {
        path: "acquire/src/bait.rs".to_owned(),
        text: "\
async fn bare_discard() {
    let _ = tokio::task::spawn_blocking(|| work());
}
async fn wrapped_discard() {
    let _ =
        tokio::task::spawn_blocking(move || {
            work();
        });
}
async fn dropped_expr() {
    drop(
        tokio::task::spawn_blocking(|| work()),
    );
}
async fn bare_multiline_with_string_paren() {
    tokio::task::spawn_blocking(move || {
        let s = \"not a closing paren )\";
        work(s);
    });
}
async fn turbofish_detached() {
    tokio::task::spawn_blocking::<_, ()>(|| work());
}
async fn unused_binding() {
    let _h = tokio::task::spawn_blocking(|| work());
}
async fn timeout_wrapped() {
    let timed = tokio::task::spawn_blocking(|| work());
    let _ = tokio::time::timeout(limit, timed).await;
}
async fn nested_if_await() {
    let h = tokio::task::spawn_blocking(|| work());
    if cond {
        let _ = h.await;
    }
}
async fn nested_timeout_async_block() {
    let h = tokio::task::spawn_blocking(|| work());
    let _ = tokio::time::timeout(limit, async move { h.await }).await;
}
async fn shadowed_binding() {
    let h = tokio::task::spawn_blocking(|| work());
    let h = other();
    let _ = h.await;
}
async fn shadowed_destructure() {
    let h = tokio::task::spawn_blocking(|| work());
    let (h, _) = other();
    let _ = h.await;
}
async fn early_question_mark() -> Result<(), ()> {
    let h = tokio::task::spawn_blocking(|| work());
    fallible()?;
    let _ = h.await;
    Ok(())
}
async fn early_return_in_block() -> Result<(), ()> {
    let h = tokio::task::spawn_blocking(|| work());
    if cond {
        return Ok(());
    }
    let _ = h.await;
    Ok(())
}
async fn dot_across_whitespace() {
    let h = tokio::task::spawn_blocking(|| work());
    let _ = other . h.await;
}
async fn path_separator() {
    let h = tokio::task::spawn_blocking(|| work());
    let _ = foo::h.await;
}
async fn dropped_before_await() {
    let h = tokio::task::spawn_blocking(|| work());
    drop(h);
    let _ = h.await;
}
async fn else_if_conditional_await() {
    let h = tokio::task::spawn_blocking(|| work());
    if cond {
        something();
    } else if h.await.is_ok() {
        other();
    }
}
async fn reassigned_handle() {
    let mut h = tokio::task::spawn_blocking(|| work());
    if cond {
        h = other();
    }
    let _ = h.await;
}
async fn short_circuit_across_block() {
    let h = tokio::task::spawn_blocking(|| work());
    let _ = cond && { 1 } == h.await.unwrap_or(0);
}
async fn paren_wrapped_await() {
    let h = tokio::task::spawn_blocking(|| work());
    let _ = some_macro!(cond, h.await);
}
async fn raw_ident_shadow() {
    let h = tokio::task::spawn_blocking(|| work());
    let r#h = other();
    let _ = h.await;
}
async fn ok_immediate_and_bound() {
    let _ok_immediate = tokio::task::spawn_blocking::<_, ()>(move || {
        work()
    })
    .await;
    let bound = tokio::task::spawn_blocking(|| work());
    let _ok_bound = bound.await;
}
"
        .to_owned(),
    }];
    let caught = detached_blocking_violations(&bait, &[]);
    assert_eq!(
        caught,
        vec!["acquire/src/bait.rs: 21 detached blocking spawns, none listed"]
    );
    let stale = detached_blocking_violations(&[], &[("acquire/src/gone.rs", 1, "stale")]);
    assert_eq!(stale, vec!["acquire/src/gone.rs: 1 listed, none found"]);
}

/// Where the settings store itself is held. Every other service reads its
/// sections through live handles (`Live<S>`), so a saved change reaches it
/// without a restart. Each place names why it needs the store.
const SETTINGS_STORE: &[Place] = &[
    place(
        "kernel/src/runtime_config/",
        "the store, its live handles and the sections",
    ),
    place(
        "kernel/src/platform.rs",
        "what every area is built from, which hands out the live handles while it builds",
    ),
    place(
        "src/settings/",
        "the settings service, which saves the sections the settings pages edit",
    ),
    place(
        "src/bootstrap/",
        "boot, which opens the store and hands each service its handles",
    ),
    place(
        "library/src/settings.rs",
        "adds a root and signs correction previews with the data key",
    ),
    place(
        "library/src/management/settings/service.rs",
        "Library Management's settings, which it migrates and saves",
    ),
    place(
        "acquire/src/wiring.rs",
        "acquire's composition point, which makes its live handles",
    ),
    place(
        "acquire/src/settings.rs",
        "the Lidarr and Spotify settings, which save through the store",
    ),
    place(
        "plugins/src/host.rs",
        "the plugin host, which stores each plugin's settings",
    ),
    place(
        "plugins/src/handlers.rs",
        "the plugin routes, which show each plugin's masked settings; plugin settings have no live handle",
    ),
    place(
        "auth/src/federated/",
        "the install ids, read from the internal state section through the store",
    ),
];

/// Services hold a live handle on each section they read, never the store
/// or a copy of a section taken through it.
#[test]
fn settings_are_read_through_live_handles() {
    let patterns = [
        Regex::new(r"Arc<(?:\w+::)*ConfigStore>").unwrap(),
        Regex::new(r"\b\w+:\s*(?:\w+::)*ConfigStore\s*[,)}]").unwrap(),
        Regex::new(r"\.get_raw::<").unwrap(),
    ];
    let mut used = vec![false; SETTINGS_STORE.len()];
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        let code = source.shipping_code();
        for pattern in &patterns {
            for found in pattern.find_iter(&code) {
                match SETTINGS_STORE
                    .iter()
                    .position(|place| source.path.starts_with(place.path))
                {
                    Some(at) => used[at] = true,
                    None => {
                        let line = code[..found.start()].matches('\n').count() + 1;
                        wrong.push(format!("{}:{line}: {}", source.path, found.as_str()));
                    }
                }
            }
        }
    }
    for (place, used) in SETTINGS_STORE.iter().zip(used) {
        if !used {
            wrong.push(format!(
                "{}: allowed to hold the settings store, but none there does; remove the entry ({})",
                place.path, place.why
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "read settings through `ConfigStore::live`, or list the place with its reason:\n{}",
        wrong.join("\n")
    );
}

/// The places that may hold a `Platform` by value.
const PLATFORM_HOLDERS: &[Place] = &[
    place(
        "kernel/src/platform.rs",
        "the type itself and its one constructor",
    ),
    place(
        "src/bootstrap/",
        "boot, which opens the platform and builds every area from it",
    ),
];

/// Areas take `&Platform` while they are built and keep only what they
/// use. The platform carries the settings store, so a kept platform would
/// be a way past the live handles: no field, wrapper or value of it lives
/// anywhere else.
#[test]
fn the_platform_is_borrowed_never_kept() {
    let pattern = Regex::new(r"(&\s*(?:'\w+\s+)?(?:mut\s+)?)?(?:\w+::)*\bPlatform\b(::)?").unwrap();
    let mut used = vec![false; PLATFORM_HOLDERS.len()];
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        let code = source.shipping_code();
        let mut in_use = false;
        for (at, line) in code.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
                in_use = true;
            }
            if in_use {
                in_use = !line.contains(';');
                continue;
            }
            for found in pattern.captures_iter(line) {
                if found.get(1).is_some() || found.get(2).is_some() {
                    continue;
                }
                match PLATFORM_HOLDERS
                    .iter()
                    .position(|place| source.path.starts_with(place.path))
                {
                    Some(place) => used[place] = true,
                    None => wrong.push(format!("{}:{}: {}", source.path, at + 1, line.trim())),
                }
            }
        }
    }
    for (place, used) in PLATFORM_HOLDERS.iter().zip(used) {
        if !used {
            wrong.push(format!(
                "{}: allowed to hold the platform, but none there does; remove the entry ({})",
                place.path, place.why
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "take `&Platform` and keep only what you use, or list the place with its reason:\n{}",
        wrong.join("\n")
    );
}

/// One way into the download queue: the concrete `DownloadDispatch`. A
/// download is not an outside service, so no trait stands in front of it.
#[test]
fn downloads_start_through_one_concrete_dispatch() {
    let pattern = Regex::new(r"\btrait\s+\w*Dispatch\w*").unwrap();
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if !source.path.starts_with("acquire/src/") {
            continue;
        }
        let code = source.code();
        for found in pattern.find_iter(&code) {
            let line = code[..found.start()].matches('\n').count() + 1;
            wrong.push(format!("{}:{line}: {}", source.path, found.as_str()));
        }
    }
    assert!(
        wrong.is_empty(),
        "start downloads through `dispatch::DownloadDispatch`, not a trait:\n{}",
        wrong.join("\n")
    );
}

/// Discover reads a person's media server only through their own link:
/// `ConnectionResolver::resolve` falls back to an admin's shared account,
/// whose plays are not that person's, so nothing under Discover calls it or
/// a resolver of the shared account.
#[test]
fn discover_never_resolves_a_shared_media_server_account() {
    let pattern = Regex::new(r"\.resolve(_shared)?\s*\(|::resolve(_shared)?\b").unwrap();
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if !source.path.starts_with("catalog/src/discover/") {
            continue;
        }
        let code = source.code();
        for found in pattern.find_iter(&code) {
            let line = code[..found.start()].matches('\n').count() + 1;
            wrong.push(format!("{}:{line}: {}", source.path, found.as_str()));
        }
    }
    assert!(
        wrong.is_empty(),
        "read the person's own link with `resolve_linked`:\n{}",
        wrong.join("\n")
    );
}

/// One stop: the supervisor's token. No loop keeps a stop flag, a sleep
/// seam or a jitter seam of its own.
#[test]
fn no_loop_has_its_own_stop_or_time_seam() {
    let pattern = Regex::new(
        r"watch::channel::<bool>|watch::channel\((?:false|true)\)|watch::(?:Sender|Receiver)<bool>|\bSleeper\b|\bJitter\b",
    )
    .unwrap();
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        let code = source.code();
        for found in pattern.find_iter(&code) {
            let line = code[..found.start()].matches('\n').count() + 1;
            wrong.push(format!("{}:{line}: {}", source.path, found.as_str()));
        }
    }
    assert!(
        wrong.is_empty(),
        "stop through the supervisor's token and pace through its schedule:\n{}",
        wrong.join("\n")
    );
}

/// The one file that reads the system clock: the kernel's `Clock` and its
/// `SystemClock`.
const KERNEL_CLOCK: &str = "kernel/src/clock.rs";

/// Wall time comes from the kernel clock, so a test's `ManualClock` drives
/// every path it reaches. Outside `kernel/src/clock.rs` and the offline tool
/// (`tool/src/`), shipping code must never call `SystemTime::now()`,
/// chrono's `Utc::now()` / `Local::now()`, jiff's `Timestamp::now()` /
/// `Zoned::now()`, or the time crate's `now_utc()` / `now_local()`.
/// `Instant::now()` is a monotonic timer and stays allowed.
#[test]
fn wall_time_comes_from_the_kernel_clock() {
    let reads = Regex::new(
        r"\b(?:SystemTime::now|Utc::now|Local::now|Timestamp::now|Zoned::now)\b|\bnow_(?:utc|local)\b",
    )
    .unwrap();
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if source.path == KERNEL_CLOCK || source.path.starts_with("tool/src/") {
            continue;
        }
        let code = source.shipping_code();
        for found in reads.find_iter(&code) {
            let line = code[..found.start()].matches('\n').count() + 1;
            wrong.push(format!("{}:{line}: {}", source.path, found.as_str()));
        }
    }
    assert!(
        wrong.is_empty(),
        "read wall time through the kernel clock:\n{}",
        wrong.join("\n")
    );
}

/// The tables a trigger follows, from the migrations: the ones read models
/// are kept from, and the ones whose rows a trigger guards.
fn trigger_followed_tables(migrations: &[(String, String)]) -> BTreeSet<String> {
    let trigger = Regex::new(
        r"(?i)CREATE\s+TRIGGER\s+(?:IF\s+NOT\s+EXISTS\s+)?\w+\s+(?:AFTER|BEFORE|INSTEAD\s+OF)\s+(?:INSERT|DELETE|UPDATE)(?:\s+OF\s+[\w\s,]+?)?\s+ON\s+(\w+)",
    )
    .unwrap();
    migrations
        .iter()
        .flat_map(|(_, text)| trigger.captures_iter(text))
        .map(|found| found[1].to_lowercase())
        .collect()
}

/// Every migration file, by name, with its text.
fn migrations() -> Vec<(String, String)> {
    let dir = server_dir().join("migrations");
    let mut files: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("migrations list")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sql"))
        .map(|path| {
            let name = format!(
                "migrations/{}",
                path.file_name().expect("a file name").to_string_lossy()
            );
            (
                name,
                std::fs::read_to_string(&path).expect("migration reads"),
            )
        })
        .collect();
    files.sort();
    files
}

/// A REPLACE removes the row it conflicts with without firing that row's
/// delete triggers (recursive triggers are off), so a read model kept by
/// triggers would keep counting a row that is gone. No statement in the
/// source or the migrations writes a table a trigger follows with
/// `REPLACE INTO`, `INSERT OR REPLACE` or `UPDATE OR REPLACE`.
#[test]
fn no_replace_on_trigger_followed_tables() {
    let migrations = migrations();
    let followed = trigger_followed_tables(&migrations);
    assert!(
        followed.contains("local_tracks") && followed.contains("library_play_history"),
        "the trigger scan finds the followed tables"
    );
    let replace = Regex::new(
        r#"(?i)\b(?:INSERT\s+OR\s+REPLACE\s+INTO|REPLACE\s+INTO|UPDATE\s+OR\s+REPLACE)\s+(?:main\.)?"?(\w+)"#,
    )
    .unwrap();
    // A statement written across lines of a Rust string reads as one line.
    let continued = Regex::new(r"\\\n\s*").unwrap();
    let texts = workspace_sources()
        .into_iter()
        .map(|source| (source.path.clone(), source.code()))
        .chain(migrations);
    let mut wrong = Vec::new();
    for (path, text) in texts {
        let text = continued.replace_all(&text, " ");
        for found in replace.captures_iter(&text) {
            let table = found[1].to_lowercase();
            if followed.contains(&table) {
                wrong.push(format!(
                    "{path}: {} (a trigger follows `{table}`)",
                    &found[0]
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "write a trigger-followed table with INSERT .. ON CONFLICT DO UPDATE, never REPLACE:\n{}",
        wrong.join("\n")
    );
}

/// Recorded third-party answers and documentation addresses that happen to
/// spell the dropped v2 music source's name, by path and why.
const FREE_SOURCE_NAME_ALLOWED: &[(&str, &str)] = &[
    (
        "providers/src/audiodb.rs",
        "AudioDB's own documentation address, which carries the name",
    ),
    (
        "providers/src/rates.rs",
        "AudioDB's own documentation address, which carries the name",
    ),
    (
        "tests/fixtures/github/releases_list.json",
        "a recorded GitHub answer: the v2 release notes, as published",
    ),
    (
        "tests/fixtures/listenbrainz/top_release_groups_radiohead.json",
        "a recorded ListenBrainz answer that links an outside music archive",
    ),
];

/// Every file under `server/` but the build folder and the tool crate, as
/// a path from `server/` and its text.
fn server_files() -> Vec<(String, String)> {
    let server = &server_dir();
    let mut files = Vec::new();
    let mut pending = vec![server.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("folder lists") {
            let path = entry.expect("entry").path();
            let relative = path
                .strip_prefix(server)
                .expect("under server/")
                .to_string_lossy()
                .replace('\\', "/");
            if relative == "target" || relative == "tool" {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("file reads");
                files.push((relative, String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
    }
    files.sort();
    files
}

/// The v2 lawful music source was dropped: nothing in the server crates,
/// their tests, the migrations or the API document names it. The tool
/// crate keeps what it needs to recognise and report the v2 setting.
#[test]
fn the_dropped_music_source_is_not_named() {
    let name = Regex::new(&format!("(?i){}", ["free", ".?", "music"].concat())).unwrap();
    let files = server_files();
    assert!(
        files
            .iter()
            .any(|(path, _)| path.starts_with("migrations/"))
            && files.iter().any(|(path, _)| path.starts_with("openapi/")),
        "the walk reaches the migrations and the API document"
    );
    let mut wrong = Vec::new();
    let mut used = vec![false; FREE_SOURCE_NAME_ALLOWED.len()];
    for (path, text) in &files {
        let Some(found) = name.find(text) else {
            continue;
        };
        match FREE_SOURCE_NAME_ALLOWED
            .iter()
            .position(|(allowed, _)| allowed == path)
        {
            Some(at) => used[at] = true,
            None => {
                let line = text[..found.start()].matches('\n').count() + 1;
                wrong.push(format!("{path}:{line}: {}", found.as_str()));
            }
        }
    }
    for ((path, why), used) in FREE_SOURCE_NAME_ALLOWED.iter().zip(used) {
        if !used {
            wrong.push(format!(
                "{path}: allowed ({why}), but no longer matches; remove the entry"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "names the dropped music source:\n{}",
        wrong.join("\n")
    );
}

/// The workspace's crates from the bottom: each may depend only on crates
/// before it. The mock servers in `testkit` are never a shipping
/// dependency.
const LAYERS: &[(&str, &str)] = &[
    ("kernel", "droppedneedle-kernel"),
    ("providers", "droppedneedle-providers"),
    ("auth", "droppedneedle-auth"),
    ("library", "droppedneedle-library"),
    ("plugins", "droppedneedle-plugins"),
    ("media", "droppedneedle-media"),
    ("catalog", "droppedneedle-catalog"),
    ("acquire", "droppedneedle-acquire"),
    ("compat", "droppedneedle-compat"),
    ("tool", "droppedneedle-tool"),
    ("sound", "droppedneedle-sound"),
    (".", "droppedneedle"),
];

/// A crate's shipping dependencies point down the layers only, and every
/// workspace member inherits `[workspace.lints]`. Cargo refuses a cycle;
/// this also refuses an upward edge that makes none, any crate of the
/// workspace left off the list, any member missing `[lints] workspace = true`,
/// and any workspace crate in the gates crate's manifest, which must keep
/// building in seconds.
#[test]
fn crates_depend_only_downward() {
    let server = &server_dir();
    let manifest: toml::Table = std::fs::read_to_string(server.join("Cargo.toml"))
        .expect("manifest reads")
        .parse()
        .expect("manifest parses");
    let members: Vec<&str> = manifest["workspace"]["members"]
        .as_array()
        .expect("workspace members")
        .iter()
        .map(|member| member.as_str().expect("member path"))
        .collect();
    let mut wrong = Vec::new();
    for member in &members {
        let member_manifest: toml::Table =
            std::fs::read_to_string(server.join(member).join("Cargo.toml"))
                .expect("member manifest reads")
                .parse()
                .expect("member manifest parses");
        let inherits_lints = member_manifest
            .get("lints")
            .and_then(|lints| lints.get("workspace"))
            .and_then(toml::Value::as_bool)
            == Some(true);
        if !inherits_lints {
            wrong.push(format!(
                "{member}: Cargo.toml must set `[lints] workspace = true`"
            ));
        }
    }
    for member in members
        .iter()
        .copied()
        .filter(|member| !["testkit", "gates"].contains(member))
    {
        if !LAYERS.iter().any(|(folder, _)| *folder == member) {
            wrong.push(format!(
                "{member}: a workspace crate with no place in the layers"
            ));
        }
    }
    for (at, (folder, name)) in LAYERS.iter().enumerate() {
        let crate_manifest: toml::Table =
            std::fs::read_to_string(server.join(folder).join("Cargo.toml"))
                .expect("crate manifest reads")
                .parse()
                .expect("crate manifest parses");
        let Some(dependencies) = crate_manifest
            .get("dependencies")
            .and_then(|deps| deps.as_table())
        else {
            continue;
        };
        for dependency in dependencies.keys() {
            if !dependency.starts_with("droppedneedle") {
                continue;
            }
            match LAYERS.iter().position(|(_, layer)| layer == dependency) {
                Some(below) if below < at => {}
                Some(_) => wrong.push(format!("{name} depends on {dependency}, above it")),
                None => wrong.push(format!(
                    "{name} depends on {dependency}, outside the layers"
                )),
            }
        }
    }
    let gates: toml::Table = std::fs::read_to_string(server.join("gates").join("Cargo.toml"))
        .expect("gates manifest reads")
        .parse()
        .expect("gates manifest parses");
    for dependency in workspace_dependencies(&gates) {
        wrong.push(format!(
            "droppedneedle-gates depends on {dependency}; the gates crate builds none of the \
             workspace"
        ));
    }
    assert!(wrong.is_empty(), "crate layers:\n{}", wrong.join("\n"));
}

/// The `droppedneedle*` keys in every dependency table of a manifest:
/// normal, dev and build, under a `[target.*]` table too.
fn workspace_dependencies(manifest: &toml::Table) -> Vec<String> {
    let mut found = Vec::new();
    for (key, value) in manifest {
        let Some(table) = value.as_table() else {
            continue;
        };
        if key.ends_with("dependencies") {
            found.extend(
                table
                    .keys()
                    .filter(|name| name.starts_with("droppedneedle"))
                    .cloned(),
            );
        } else if key == "target" {
            for platform in table.values().filter_map(toml::Value::as_table) {
                found.extend(workspace_dependencies(platform));
            }
        }
    }
    found
}

/// Where the narration gate looks, from the repository root: code, tests
/// and config. The tool crate keeps v2's names to read the old data, and
/// the plugin SDK is left out.
const NARRATION_ROOTS: &[&str] = &[
    "server",
    "frontend/src",
    "examples/plugins",
    ".github",
    "Dockerfile",
    "Makefile",
    "entrypoint.sh",
];

/// Under the roots, what the gate skips and why.
const NARRATION_SKIPPED: &[(&str, &str)] = &[
    ("server/target", "build output"),
    (
        "server/tool",
        "the offline tool, which names v2's data as v2 wrote it",
    ),
    (
        "server/tests/fixtures",
        "recorded third-party answers, kept as they were sent",
    ),
    (
        "server/sound/models",
        "the sound analysis model files, binary, and their licence as written",
    ),
];

/// Every file under `root` (a file or a folder), as a path from the
/// repository root and its text, past the skipped places and any folder
/// named `node_modules`.
fn narration_files(repo: &Path, root: &str, files: &mut Vec<(String, String)>) {
    let mut pending = vec![repo.join(root)];
    while let Some(path) = pending.pop() {
        let relative = path
            .strip_prefix(repo)
            .expect("under the repository")
            .to_string_lossy()
            .replace('\\', "/");
        if NARRATION_SKIPPED
            .iter()
            .any(|(skipped, _)| relative == *skipped)
            || path.file_name().is_some_and(|name| name == "node_modules")
        {
            continue;
        }
        if path.is_dir() {
            for entry in std::fs::read_dir(&path).expect("folder lists") {
                pending.push(entry.expect("entry").path());
            }
        } else if path.is_file() {
            let bytes = std::fs::read(&path).expect("file reads");
            files.push((relative, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
}

/// Comments say what and why, never how the code came to be: no port
/// narration, and no plan, package, task or review id, which point at
/// notes outside the repository. Each pattern is spelled in parts so this
/// file does not match itself.
#[test]
fn no_port_narration_or_plan_ids() {
    let patterns: Vec<Regex> = [
        format!(r"(?i)\b{}{}", "ported", " from"),
        format!(r"(?i)\b{}{}", "parity", " with"),
        r"\bstage[- ][0-9]".to_owned(),
        r"\bW[0-9]+\.[0-9]+\b".to_owned(),
        r"\b[A-L][0-9]{1,2}-[0-9]{2}[a-z]?\b".to_owned(),
        r"\bEUI-[0-9]+".to_owned(),
        r"\bAM[U]-".to_owned(),
        r"\bQW[0-9]".to_owned(),
        r"\bST[0-9]".to_owned(),
        r"\bSlice [0-9]".to_owned(),
        format!(
            r"(?m)(?:^|//[/!]?|#|\*)\s*(?:{}|{}):\s",
            "Step", "Reviewed-by"
        ),
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).unwrap())
    .collect();
    let server = server_dir();
    let repo = server.parent().expect("the repository root");
    let mut files = Vec::new();
    for root in NARRATION_ROOTS {
        narration_files(repo, root, &mut files);
    }
    assert!(
        files
            .iter()
            .any(|(path, _)| path.starts_with("frontend/src/"))
            && files.iter().any(|(path, _)| path == "Dockerfile"),
        "the walk reaches every root"
    );
    let mut wrong = Vec::new();
    for (path, text) in &files {
        for pattern in &patterns {
            for found in pattern.find_iter(text) {
                let line = text[..found.start()].matches('\n').count() + 1;
                wrong.push(format!("{path}:{line}: {}", found.as_str().trim()));
            }
        }
    }
    wrong.sort();
    assert!(
        wrong.is_empty(),
        "port narration or a plan id:\n{}",
        wrong.join("\n")
    );
}

/// Places other than a crate's root that may name the `test-support`
/// feature, each with its reason.
const TEST_SUPPORT_SITES: &[(&str, &str)] = &[
    (
        "kernel/src/db/mod.rs",
        "the database's own test knobs, which reach the lane, the read pools and the cache from inside db/",
    ),
    (
        "kernel/src/db/statement.rs",
        "the statement registry the sql! macro writes into each sql.rs for the schema test",
    ),
    (
        "kernel/src/config/mod.rs",
        "the switch that turns the /__test__ hooks on",
    ),
    ("src/app.rs", "mounts the /__test__ hooks"),
    ("src/handlers.rs", "the /__test__ hook handlers"),
    (
        "src/bootstrap/jobs.rs",
        "the scripted job kind and its clock, registered only under the test hooks",
    ),
];

/// Replace every comment (`//...`, nested `/*...*/`) and the interior of
/// every string/raw-string/char literal with ASCII spaces while preserving
/// exact byte offsets and newlines.
fn mask_comments_and_strings(text: &str) -> String {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = String::with_capacity(text.len());
    let push_masked = |out: &mut String, ch: char| {
        if ch == '\n' {
            out.push('\n');
        } else {
            for _ in 0..ch.len_utf8() {
                out.push(' ');
            }
        }
    };
    let mut idx = 0usize;
    while idx < chars.len() {
        let c = chars[idx].1;
        let next = chars.get(idx + 1).map(|&(_, ch)| ch);
        if c == '/' && next == Some('/') {
            while idx < chars.len() && chars[idx].1 != '\n' {
                push_masked(&mut out, chars[idx].1);
                idx += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            let mut depth = 1usize;
            out.push_str("  ");
            idx += 2;
            while idx < chars.len() && depth > 0 {
                let cur = chars[idx].1;
                let peek = chars.get(idx + 1).map(|&(_, ch)| ch);
                if cur == '/' && peek == Some('*') {
                    depth += 1;
                    out.push_str("  ");
                    idx += 2;
                } else if cur == '*' && peek == Some('/') {
                    depth -= 1;
                    out.push_str("  ");
                    idx += 2;
                } else {
                    push_masked(&mut out, cur);
                    idx += 1;
                }
            }
            continue;
        }
        if c == '\'' {
            if next == Some('\\') {
                out.push('\'');
                idx += 1;
                while idx < chars.len() && chars[idx].1 != '\'' {
                    if chars[idx].1 == '\\' {
                        push_masked(&mut out, '\\');
                        idx += 1;
                        if idx < chars.len() {
                            push_masked(&mut out, chars[idx].1);
                            idx += 1;
                        }
                        continue;
                    }
                    push_masked(&mut out, chars[idx].1);
                    idx += 1;
                }
                if idx < chars.len() {
                    out.push('\'');
                    idx += 1;
                }
                continue;
            }
            if let Some(&(_, mid)) = chars.get(idx + 1)
                && mid != '\n'
                && chars.get(idx + 2).map(|&(_, ch)| ch) == Some('\'')
            {
                out.push('\'');
                push_masked(&mut out, mid);
                out.push('\'');
                idx += 3;
                continue;
            }
        }
        let prev_is_ident = idx > 0 && {
            let p = chars[idx - 1].1;
            p.is_alphanumeric() || p == '_'
        };
        let is_raw_start =
            !prev_is_ident && (c == 'r' || (matches!(c, 'b' | 'c') && next == Some('r')));
        if is_raw_start {
            let prefix_len = if c == 'r' { 1 } else { 2 };
            let mut quote = idx + prefix_len;
            let mut hashes = 0usize;
            while chars.get(quote).map(|&(_, ch)| ch) == Some('#') {
                hashes += 1;
                quote += 1;
            }
            if chars.get(quote).map(|&(_, ch)| ch) == Some('"') {
                for &(_, ch) in &chars[idx..=quote] {
                    out.push(ch);
                }
                idx = quote + 1;
                while idx < chars.len() {
                    if chars[idx].1 == '"'
                        && (1..=hashes).all(|k| chars.get(idx + k).map(|&(_, ch)| ch) == Some('#'))
                    {
                        out.push('"');
                        for _ in 0..hashes {
                            out.push('#');
                        }
                        idx += 1 + hashes;
                        break;
                    }
                    push_masked(&mut out, chars[idx].1);
                    idx += 1;
                }
                continue;
            }
        }
        if c == '"' {
            out.push('"');
            idx += 1;
            while idx < chars.len() && chars[idx].1 != '"' {
                if chars[idx].1 == '\\' {
                    push_masked(&mut out, '\\');
                    idx += 1;
                    if idx < chars.len() {
                        push_masked(&mut out, chars[idx].1);
                        idx += 1;
                    }
                    continue;
                }
                push_masked(&mut out, chars[idx].1);
                idx += 1;
            }
            if idx < chars.len() {
                out.push('"');
                idx += 1;
            }
            continue;
        }
        out.push(c);
        idx += 1;
    }
    debug_assert_eq!(out.len(), text.len());
    out
}

/// Whether an outer attribute slice from raw shipping source is
/// `#[cfg(any(test, feature = "test-support"))]` (comments/whitespace aside).
fn is_test_support_cfg_attr(raw_attr: &str, cfg_attr: &Regex) -> bool {
    let mut uncommented = String::with_capacity(raw_attr.len());
    let chars: Vec<char> = raw_attr.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '"' {
            uncommented.push('"');
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    uncommented.push('\\');
                    i += 1;
                    if i < chars.len() {
                        uncommented.push(chars[i]);
                        i += 1;
                    }
                    continue;
                }
                uncommented.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                uncommented.push('"');
                i += 1;
            }
            continue;
        }
        if chars[i] == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            let mut depth = 1usize;
            i += 2;
            while i < chars.len() && depth > 0 {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            uncommented.push(' ');
            continue;
        }
        uncommented.push(chars[i]);
        i += 1;
    }
    cfg_attr.is_match(uncommented.trim())
}

/// Walk backwards from `mod_pos` (the start of `mod test_support` in `masked`)
/// over ONLY an optional visibility (`pub` or `pub(...)`) and immediately
/// attached outer `#[...]` attributes, stopping on `;`, `{`, `}`, or any other
/// token. Returns true iff one of those attached outer attributes is
/// `#[cfg(any(test, feature = "test-support"))]`.
fn mod_has_attached_test_support_cfg(
    masked: &str,
    raw_shipping: &str,
    mod_pos: usize,
    cfg_attr: &Regex,
) -> bool {
    let bytes = masked.as_bytes();
    let mut cursor = mod_pos;
    while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
        cursor -= 1;
    }
    // Optional single visibility specifier: `pub` or `pub(...)`.
    if cursor > 0 && bytes[cursor - 1] == b')' {
        let mut depth = 0usize;
        let mut at = cursor;
        let mut open = None;
        while at > 0 {
            at -= 1;
            match bytes[at] {
                b')' => depth += 1,
                b'(' => {
                    depth -= 1;
                    if depth == 0 {
                        open = Some(at);
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(open_paren) = open {
            let before_paren = masked[..open_paren].trim_end();
            if let Some(before_pub) = before_paren.strip_suffix("pub")
                && !before_pub
                    .as_bytes()
                    .last()
                    .is_some_and(|b| is_ident_continue(*b))
            {
                cursor = before_pub.len();
            }
        }
    } else if let Some(before_pub) = masked[..cursor].strip_suffix("pub")
        && !before_pub
            .as_bytes()
            .last()
            .is_some_and(|b| is_ident_continue(*b))
    {
        cursor = before_pub.len();
    }

    // Zero or more immediately attached outer `#[...]` attributes.
    loop {
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor == 0 || bytes[cursor - 1] != b']' {
            return false;
        }
        let close_bracket = cursor - 1;
        let mut depth = 0usize;
        let mut at = cursor;
        let mut open_bracket = None;
        while at > 0 {
            at -= 1;
            match bytes[at] {
                b']' => depth += 1,
                b'[' => {
                    depth -= 1;
                    if depth == 0 {
                        open_bracket = Some(at);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(open) = open_bracket else {
            return false;
        };
        let mut hash = open;
        while hash > 0 && bytes[hash - 1].is_ascii_whitespace() {
            hash -= 1;
        }
        // Only outer attributes (`#[...]`), never inner (`#![...]`).
        if hash == 0 || bytes[hash - 1] != b'#' {
            return false;
        }
        let attr_start = hash - 1;
        if is_test_support_cfg_attr(&raw_shipping[attr_start..=close_bracket], cfg_attr) {
            return true;
        }
        cursor = attr_start;
    }
}

fn brace_depth_at(masked: &str, pos: usize) -> usize {
    let mut depth = 0usize;
    for byte in masked[..pos].bytes() {
        match byte {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth
}

fn has_gated_external_test_support_mod(
    masked: &str,
    raw_shipping: &str,
    mod_decl: &Regex,
    cfg_attr: &Regex,
) -> bool {
    mod_decl.find_iter(masked).any(|found| {
        brace_depth_at(masked, found.start()) == 0
            && masked[found.end()..].trim_start().starts_with(';')
            && mod_has_attached_test_support_cfg(masked, raw_shipping, found.start(), cfg_attr)
    })
}

fn test_support_violations(sources: &[Source], sites: &[(&str, &str)]) -> Vec<String> {
    let cfg_attr = Regex::new(
        r#"^#\s*\[\s*cfg\s*\(\s*any\s*\(\s*(?:test\s*,\s*feature\s*=\s*"test-support"|feature\s*=\s*"test-support"\s*,\s*test)\s*,?\s*\)\s*\)\s*\]$"#,
    )
    .unwrap();
    let mod_decl = Regex::new(r"\bmod\s+test_support\b").unwrap();
    let attr_start_re = Regex::new(r"#\s*!?\s*\[").unwrap();
    let path_assign = Regex::new(r"\bpath\s*=").unwrap();
    let mut wrong = Vec::new();
    let mut seen = vec![false; sites.len()];

    let processed: Vec<(&Source, String, String)> = sources
        .iter()
        .map(|source| {
            let shipping = source.shipping_code();
            let masked = mask_comments_and_strings(&shipping);
            (source, shipping, masked)
        })
        .collect();
    let by_path: std::collections::BTreeMap<&str, (&str, &str)> = processed
        .iter()
        .map(|(source, shipping, masked)| {
            (source.path.as_str(), (shipping.as_str(), masked.as_str()))
        })
        .collect();

    for (source, shipping, masked) in &processed {
        let code = source.code();
        let path = source.path.as_str();

        // Any `mod test_support` declaration in shipping code (anywhere on a
        // line, file or inline) must have an attached outer
        // `#[cfg(any(test, feature = "test-support"))]` attribute.
        for found in mod_decl.find_iter(masked) {
            if !mod_has_attached_test_support_cfg(masked, shipping, found.start(), &cfg_attr) {
                let line = masked[..found.start()].matches('\n').count() + 1;
                wrong.push(format!(
                    "{path}:{line}: ungated `mod test_support`; gate it with `#[cfg(any(test, feature = \"test-support\"))]`"
                ));
            }
        }

        // Reject any `#[path = "..."]` or `#[cfg_attr(..., path = "...")]` in
        // shipping code targeting `test_support`.
        for found in attr_start_re.find_iter(masked) {
            let open_bracket = found.end() - 1;
            let Some(close_bracket) = closing_delimiter(masked, open_bracket) else {
                continue;
            };
            if !path_assign.is_match(&masked[open_bracket..=close_bracket]) {
                continue;
            }
            let raw_attr = &shipping[found.start()..=close_bracket];
            if split_literals(raw_attr)
                .1
                .iter()
                .any(|(_, value)| value.contains("test_support"))
            {
                let line = masked[..found.start()].matches('\n').count() + 1;
                wrong.push(format!(
                    "{path}:{line}: `#[path = ...]` reaches a test_support file from shipping code"
                ));
            }
        }

        // Every canonical `test_support` file must be gated by its declaring parent
        // in real shipping code (never inside a comment, string literal, or nested mod).
        if let Some(parent_path) = source.test_support_parent() {
            match by_path.get(parent_path.as_str()) {
                Some(&(parent_shipping, parent_masked))
                    if has_gated_external_test_support_mod(
                        parent_masked,
                        parent_shipping,
                        &mod_decl,
                        &cfg_attr,
                    ) => {}
                Some(_) => wrong.push(format!(
                    "{path}: declaring parent {parent_path} is missing `#[cfg(any(test, feature = \"test-support\"))]` directly gating `mod test_support;`"
                )),
                None => wrong.push(format!(
                    "{path}: declaring parent {parent_path} not found"
                )),
            }
        }

        let named: Vec<usize> = code
            .match_indices("test-support")
            .map(|(at, _)| at)
            .collect();
        if named.is_empty() {
            continue;
        }
        if let Some(site) = sites.iter().position(|(site, _)| *site == path) {
            seen[site] = true;
            continue;
        }
        let root = path == "src/lib.rs" || path.ends_with("/src/lib.rs");
        if root
            && named.len() == 1
            && has_gated_external_test_support_mod(masked, shipping, &mod_decl, &cfg_attr)
        {
            continue;
        }
        for at in named {
            let line = code[..at].matches('\n').count() + 1;
            wrong.push(format!(
                "{path}:{line}: names test-support; move the item into the crate's test_support module{}",
                if root {
                    ", which the crate root declares once"
                } else {
                    ""
                }
            ));
        }
    }
    for ((path, why), seen) in sites.iter().zip(seen) {
        if !seen {
            wrong.push(format!(
                "{path}: listed, but no longer names test-support; remove the entry ({why})"
            ));
        }
    }
    wrong
}

/// Test-only code lives in one place per crate: its `test_support`
/// module, declared once in its `lib.rs` (or `kernel/src/db/mod.rs`), and the
/// few named sites above. Nothing else in shipping `src/` names the
/// `test-support` feature, declares an ungated `mod test_support`, or reaches
/// a `test_support` file through `#[path = ...]`, so no production type
/// carries a field, variant or branch only tests see and
/// `Source::is_test_support_file` only skips genuinely gated test-only files.
#[test]
fn test_support_stays_in_named_places() {
    let wrong = test_support_violations(&workspace_sources(), TEST_SUPPORT_SITES);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // Canonical vs non-canonical path checks for `Source::is_test_support_file`.
    let canonical = [
        "src/test_support.rs",
        "src/test_support/helpers.rs",
        "library/src/test_support/tags.rs",
        "media/src/test_support.rs",
        "kernel/src/db/test_support.rs",
    ];
    for path in canonical {
        let src = Source {
            path: path.to_owned(),
            text: String::new(),
        };
        assert!(src.is_test_support_file(), "expected canonical: {path}");
    }
    let non_canonical = [
        "library/src/sub/test_support.rs",
        "library/src/sub/test_support/mod.rs",
        "src/sub/test_support.rs",
    ];
    for path in non_canonical {
        let src = Source {
            path: path.to_owned(),
            text: String::new(),
        };
        assert!(
            !src.is_test_support_file(),
            "nested test_support must not be skipped: {path}"
        );
    }

    // Bait checks: ungated `mod test_support;` (file, inline, same-line
    // attribute, or after a semicolon/block comment), cfg separated by a
    // decoy item (even with its own attribute), raw-string decoy in parent,
    // `#[path = "...test_support..."]`, and orphan `test_support.rs` all fail,
    // while a properly gated canonical module passes.
    let good = [
        Source {
            path: "foo/src/lib.rs".to_owned(),
            text: "#[cfg(any(test, feature = \"test-support\"))]\npub mod test_support;\n"
                .to_owned(),
        },
        Source {
            path: "foo/src/test_support.rs".to_owned(),
            text: "pub fn helper() {}\n".to_owned(),
        },
    ];
    assert!(test_support_violations(&good, &[]).is_empty());

    let ungated_root = [
        Source {
            path: "foo/src/lib.rs".to_owned(),
            text: "pub mod test_support;\n".to_owned(),
        },
        Source {
            path: "foo/src/test_support.rs".to_owned(),
            text: "pub fn helper() {}\n".to_owned(),
        },
    ];
    assert!(
        test_support_violations(&ungated_root, &[]).len() >= 2,
        "ungated root mod test_support must fail both parent and mod checks"
    );

    let ungated_nested = [Source {
        path: "foo/src/sub.rs".to_owned(),
        text: "mod test_support;\npub mod test_support { pub fn leak() {} }\n".to_owned(),
    }];
    assert_eq!(
        test_support_violations(&ungated_nested, &[]).len(),
        2,
        "ungated nested and inline mod test_support must fail without mentioning test-support"
    );

    let same_line_attr = [Source {
        path: "foo/src/sub.rs".to_owned(),
        text: "#[allow(dead_code)] pub mod test_support;\npub mod a; pub mod test_support;\nmod inner { pub mod test_support; }\n/* note */ pub mod test_support;\n".to_owned(),
    }];
    assert_eq!(
        test_support_violations(&same_line_attr, &[]).len(),
        4,
        "same-line attribute, post-semicolon, nested inline, and post-comment mod test_support must all fail"
    );

    let detached_cfg = [
        Source {
            path: "foo/src/lib.rs".to_owned(),
            text: "#[cfg(any(test, feature = \"test-support\"))]\n#[allow(dead_code)] fn decoy() {}\npub mod test_support;\n".to_owned(),
        },
        Source {
            path: "foo/src/test_support.rs".to_owned(),
            text: "pub fn helper() {}\n".to_owned(),
        },
    ];
    assert!(
        test_support_violations(&detached_cfg, &[]).len() >= 2,
        "cfg separated by an attributed decoy item must fail both mod and parent checks"
    );

    let raw_string_decoy = [
        Source {
            path: "foo/src/lib.rs".to_owned(),
            text: "const DECOY: &str = r#\"#[cfg(any(test, feature = \"test-support\"))]\npub mod test_support;\"#;\n".to_owned(),
        },
        Source {
            path: "foo/src/test_support.rs".to_owned(),
            text: "pub fn helper() {}\n".to_owned(),
        },
    ];
    let decoy_violations = test_support_violations(&raw_string_decoy, &[]);
    assert!(
        decoy_violations
            .iter()
            .any(|msg| msg.contains("declaring parent foo/src/lib.rs is missing")),
        "raw-string decoy in parent must not satisfy parent gate: {decoy_violations:#?}"
    );

    let path_bypass = [Source {
        path: "foo/src/sub.rs".to_owned(),
        text: "#[path = \"test_support/tags.rs\"]\nmod leaked;\n#[cfg_attr(all(), path = \"test_support/more.rs\")]\nmod leaked_cfg;\n"
            .to_owned(),
    }];
    assert_eq!(
        test_support_violations(&path_bypass, &[]).len(),
        2,
        "#[path = \"test_support/...\"] and #[cfg_attr(..., path = \"test_support/...\")] in shipping code must fail"
    );

    let missing_mod = [
        Source {
            path: "foo/src/lib.rs".to_owned(),
            text: "pub fn live() {}\n".to_owned(),
        },
        Source {
            path: "foo/src/test_support.rs".to_owned(),
            text: "pub fn helper() {}\n".to_owned(),
        },
    ];
    assert!(
        !test_support_violations(&missing_mod, &[]).is_empty(),
        "test_support.rs without gated parent declaration must fail"
    );
}

/// Admin-listed scrobble servers stay out of the providers crate: their
/// client has its own wrapper over the kernel factory's `card_feed()`
/// client, so no rate-table row, executor or MetaBrainz budget is reached.
#[test]
fn scrobble_servers_never_reach_the_providers_crate() {
    let pattern = Regex::new(r"\bdroppedneedle_providers\b").unwrap();
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if !source.path.starts_with("media/src/scrobblers/") {
            continue;
        }
        let code = source.shipping_code();
        for found in pattern.find_iter(&code) {
            let line = code[..found.start()].matches('\n').count() + 1;
            wrong.push(format!("{}:{line}: {}", source.path, found.as_str()));
        }
    }
    assert!(
        wrong.is_empty(),
        "admin-listed scrobble servers must not reach droppedneedle_providers:\n{}",
        wrong.join("\n")
    );
}

/// Only the scrobble servers module names its three tables; every other
/// area reaches them through its public functions so the isolation and the
/// I1 invariant stay in one place.
#[test]
fn only_scrobble_servers_names_its_tables() {
    let pattern = Regex::new(r"\bmedia_scrobbler(?:s|_links|_sends)?\b").unwrap();
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if source.path.starts_with("media/src/scrobblers/") {
            continue;
        }
        let code = source.shipping_code();
        for found in pattern.find_iter(&code) {
            let line = code[..found.start()].matches('\n').count() + 1;
            wrong.push(format!("{}:{line}: {}", source.path, found.as_str()));
        }
    }
    assert!(
        wrong.is_empty(),
        "scrobble server tables are named only under media/src/scrobblers/:\n{}",
        wrong.join("\n")
    );
}

/// A sound vector is never a track's identity. Only the sound module reads
/// `library_sound_analyses`, and none of its statements compares or joins on
/// the vector column: tracks are joined by id, and anything built on the
/// vectors gets them through the module's reads, never to merge, link or
/// de-duplicate tracks.
#[test]
fn nothing_joins_tracks_on_a_sound_vector() {
    let table = Regex::new(r"\blibrary_sound_analyses\b").unwrap();
    // Within one string literal: a comparison with the vector, or the
    // vector after ON, GROUP BY, ORDER BY or PARTITION BY. Keeping a row
    // sets the column from the new value, which is no comparison.
    let on_vector = Regex::new(
        r#"(?i)\bvector\s*(=|<>|!=|<|>|\bIS\b|\bIN\b|\bLIKE\b)|(=|<>|!=|\bIS\b|\bIN\b)\s*\(?\s*(\w+\.)?vector\b|\b(ON|GROUP\s+BY|ORDER\s+BY|PARTITION\s+BY)\b[^"]*?\bvector\b"#,
    )
    .unwrap();
    let mut wrong = Vec::new();
    for source in workspace_sources() {
        if source.path.starts_with("gates/") {
            continue;
        }
        let code = source.code();
        let ours = source.path.starts_with("library/src/sound/");
        for found in table.find_iter(&code) {
            if !ours {
                let line = code[..found.start()].matches('\n').count() + 1;
                wrong.push(format!("{}:{line}: reads the sound rows", source.path));
            }
        }
        if source.path == "library/src/sound/sql.rs" {
            let code = code.replace("vector = excluded.vector", "");
            for found in on_vector.find_iter(&code) {
                let line = code[..found.start()].matches('\n').count() + 1;
                wrong.push(format!("{}:{line}: {}", source.path, found.as_str()));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "read track sounds through `droppedneedle_library::sound`, which joins tracks by id only:\n{}",
        wrong.join("\n")
    );
}

/// Root `AGENTS.md` stays lean under a hard ceiling, `CLAUDE.md` stays a thin
/// `@AGENTS.md` shim (100% parity, zero drift), every area file in
/// `contracts/*.md` is routed in `AGENTS.md` and vice versa, and no private
/// local paths leak into the tracked contract files.
#[test]
fn root_contract_stays_lean_and_in_parity() {
    const MAX_ROOT_LINES: usize = 300;
    const MAX_ROOT_BYTES: usize = 18_500;
    const MAX_SHIM_LINES: usize = 10;

    let server = server_dir();
    let root = server
        .parent()
        .expect("server/ sits directly under repo root");
    let agents_path = root.join("AGENTS.md");
    let claude_path = root.join("CLAUDE.md");
    let contracts_dir = root.join("contracts");

    let agents = std::fs::read_to_string(&agents_path).expect("AGENTS.md at repo root");
    let claude = std::fs::read_to_string(&claude_path).expect("CLAUDE.md at repo root");

    let agents_lines = agents.lines().count();
    assert!(
        agents_lines <= MAX_ROOT_LINES && agents.len() <= MAX_ROOT_BYTES,
        "AGENTS.md grew past its root budget ({agents_lines} lines / {} bytes; ceiling {MAX_ROOT_LINES} lines / {MAX_ROOT_BYTES} bytes). Move area details into contracts/*.md, module docs, or a gate.",
        agents.len()
    );

    let first_line = claude.lines().next().unwrap_or("");
    let claude_lines = claude.lines().count();
    assert!(
        first_line == "@AGENTS.md" && claude_lines <= MAX_SHIM_LINES,
        "CLAUDE.md must stay a thin @AGENTS.md import shim (<= {MAX_SHIM_LINES} lines), found {claude_lines} lines starting with {first_line:?}"
    );

    let on_disk: BTreeSet<String> = std::fs::read_dir(&contracts_dir)
        .expect("contracts/ directory at repo root")
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.ends_with(".md").then(|| format!("contracts/{name}"))
        })
        .collect();
    assert!(
        !on_disk.is_empty(),
        "contracts/ must hold tracked area contracts"
    );

    let link_re = Regex::new(r"contracts/[a-z0-9_-]+\.md").unwrap();
    let referenced: BTreeSet<String> = link_re
        .find_iter(&agents)
        .map(|m| m.as_str().to_string())
        .collect();
    assert_eq!(
        referenced, on_disk,
        "AGENTS.md routing table and contracts/*.md files on disk drifted"
    );

    let private_re = Regex::new(
        r"(?i)(\.claude/|\.agents/|\.dev-notes/|controlled-chaos|/srv/hosting/|music-dev\.|AdminTest)",
    )
    .unwrap();
    let mut leaks = Vec::new();
    for rel in std::iter::once("AGENTS.md".to_string())
        .chain(std::iter::once("CLAUDE.md".to_string()))
        .chain(on_disk)
    {
        let text = std::fs::read_to_string(root.join(&rel)).expect("readable contract file");
        for (idx, line) in text.lines().enumerate() {
            if let Some(m) = private_re.find(line) {
                leaks.push(format!("{rel}:{}: private leak {:?}", idx + 1, m.as_str()));
            }
        }
    }
    assert!(
        leaks.is_empty(),
        "tracked contract files must stay public:\n{}",
        leaks.join("\n")
    );
}

/// Shipping lines under `library/src/` (outside `publish/`) allowed to call a
/// file-mutating `std::fs`/`tokio::fs` helper, as `(path, trimmed line, why)`.
const LIBRARY_FILE_CHANGE_ALLOWED: &[(&str, &str, &str)] = &[(
    "library/src/management/settings/activation.rs",
    "let _ = std::fs::remove_file(&probe);",
    "adding a library folder checks it is writable with an empty probe file of its own, removed at once; never a music file",
)];

/// Check shipping `library/src/` files outside `publish/` (and outside unit
/// tests / `test_support`) for file-mutating `fs::` calls, direct imports, or
/// wide/multiline `fs` imports that would hide a bare call.
fn library_file_change_violations(
    sources: &[Source],
    allowed: &[(&str, &str, &str)],
) -> Vec<String> {
    const NAMES: &str =
        "rename|copy|hard_link|symlink|soft_link|remove_file|remove_dir|remove_dir_all";
    let calls = Regex::new(&format!(r"\bfs::({NAMES})\b")).unwrap();
    let imports = Regex::new(&format!(
        r"\buse\s+(?:std|tokio)::fs::(?:\{{[^}}]*\b)?({NAMES})\b"
    ))
    .unwrap();
    // A whole-module import, an alias, or a use list split over lines would
    // hide a bare call, so those are refused too.
    let wide = Regex::new(r"\buse\s+(?:std|tokio)::fs(?:::\*|\s+as\s|::\{[^}]*$)").unwrap();

    let mut used = vec![false; allowed.len()];
    let mut wrong = Vec::new();
    for source in sources {
        if !source.path.starts_with("library/src/")
            || source.path.starts_with("library/src/publish/")
            || source.is_unit_test_file()
            || source.is_test_support_file()
        {
            continue;
        }
        let code = source.shipping_code();
        for (idx, line) in code.lines().enumerate() {
            if !(calls.is_match(line) || imports.is_match(line) || wide.is_match(line)) {
                continue;
            }
            let trimmed = line.trim();
            match allowed
                .iter()
                .enumerate()
                .position(|(at, (path, expected, _))| {
                    !used[at] && *path == source.path && *expected == trimmed
                }) {
                Some(at) => used[at] = true,
                None => wrong.push(format!(
                    "{}:{}: file change outside the publisher: {trimmed}",
                    source.path,
                    idx + 1
                )),
            }
        }
    }
    for ((path, line, why), matched) in allowed.iter().zip(used) {
        if !matched {
            wrong.push(format!(
                "{path}: allowed line no longer found: {line} ({why})"
            ));
        }
    }
    wrong
}

/// Every rename, copy, link, and delete of a file in `library/src/` goes
/// through the staged publisher in `server/library/src/publish/`.
#[test]
fn library_file_changes_go_through_publisher() {
    let wrong = library_file_change_violations(&workspace_sources(), LIBRARY_FILE_CHANGE_ALLOWED);
    assert!(
        wrong.is_empty(),
        "move the file change into server/library/src/publish/, or list it in \
         LIBRARY_FILE_CHANGE_ALLOWED with its reason:\n{}",
        wrong.join("\n")
    );

    // Bait checks: calls, direct imports, and wide/multiline imports fail in
    // shipping library code, while publish/, test_support/, and #[cfg(test)]
    // modules stay exempt.
    let bait = [
        Source {
            path: "library/src/bait.rs".to_owned(),
            text: "\
use std::fs::remove_file;
use tokio::fs::{self, copy};
use std::fs::*;
use tokio::fs as tfs;
use std::fs::{
    rename,
};
fn bad(a: &std::path::Path, b: &std::path::Path) {
    let _ = std::fs::rename(a, b);
    let _ = std::os::unix::fs::symlink(a, b);
}
#[cfg(test)]
mod tests {
    fn ok(a: &std::path::Path) {
        let _ = std::fs::remove_dir_all(a);
    }
}
"
            .to_owned(),
        },
        Source {
            path: "library/src/publish/place.rs".to_owned(),
            text:
                "fn ok(a: &std::path::Path, b: &std::path::Path) { let _ = std::fs::rename(a, b); }"
                    .to_owned(),
        },
        Source {
            path: "library/src/test_support/tags.rs".to_owned(),
            text: "fn ok(a: &std::path::Path) { let _ = std::fs::remove_file(a); }".to_owned(),
        },
    ];
    let caught = library_file_change_violations(&bait, &[]);
    assert_eq!(
        caught.len(),
        7,
        "expected all 7 bait lines caught and exemptions skipped: {caught:#?}"
    );
}

/// Every shipping source file allowed to reference `SECRET_MASK`,
/// `resolve_on_save`, or the literal `"********"` mask sentinel. New secret
/// holders must route through `ConfigStore` (`SecretSection` with
/// `SecretBinding`) or enforce `TargetOrigin::check_masked_keep` before being
/// listed here.
const SECRET_MASK_ALLOWED: &[Place] = &[
    place(
        "kernel/src/runtime_config/mask.rs",
        "defines SECRET_MASK, resolve_on_save, and display_mask",
    ),
    place(
        "kernel/src/runtime_config/mod.rs",
        "re-exports SECRET_MASK from runtime_config::mask",
    ),
    place(
        "kernel/src/runtime_config/store.rs",
        "central ConfigStore::seal and ConfigStore::unmask enforcing SecretBinding::Origin via TargetOrigin::check_masked_keep",
    ),
    place(
        "kernel/src/runtime_config/store_collections.rs",
        "ConfigStore indexer and plugin mask resolvers enforcing TargetOrigin::check_masked_keep",
    ),
    place(
        "auth/src/users/services/recovery_and_links.rs",
        "per-user Last.fm key pair pinned to fixed host ws.audioscrobbler.com (no caller-supplied target URL)",
    ),
    place(
        "src/cards/feeds/models.rs",
        "card-feed secret header parser producing HeaderInput::KeepExisting (origin-checked by FeedStore::update and FeedService::test_feed)",
    ),
    place(
        "src/cards/feeds/service.rs",
        "card-feed admin view masked header display (test_feed enforces TargetOrigin::check_masked_keep)",
    ),
    place(
        "src/notifications/http.rs",
        "put_notification_settings pre-save ntfy origin check enforcing TargetOrigin::check_masked_keep before pausing user targets",
    ),
    place(
        "src/notifications/deliver.rs",
        "test_ntfy_server live probe mask resolution enforcing TargetOrigin::check_masked_keep in KeepMode::Probe",
    ),
    place(
        "src/notifications/store.rs",
        "admin Discord/Webhook target URL and signing-secret mask parsing (Discord pins host to discord.com; Webhook enforces TargetOrigin::check_masked_keep in update_admin_target)",
    ),
];

fn secret_mask_violations(sources: &[Source], allowed: &[Place]) -> Vec<String> {
    let ident_pattern = Regex::new(r"\b(?:SECRET_MASK|resolve_on_save)\b").unwrap();
    let mut used = vec![false; allowed.len()];
    let mut wrong = Vec::new();
    for source in sources {
        if source.is_unit_test_file() || source.is_test_support_file() {
            continue;
        }
        let code = source.shipping_code();
        let (stripped, literals) = split_literals(&code);
        let mut record = |line: usize, snippet: &str| match allowed
            .iter()
            .position(|place| source.path == place.path)
        {
            Some(at) => used[at] = true,
            None => wrong.push(format!(
                "{}:{line}: unreviewed mask reference ({snippet})",
                source.path
            )),
        };
        for found in ident_pattern.find_iter(&stripped) {
            let line = stripped[..found.start()].matches('\n').count() + 1;
            record(line, found.as_str());
        }
        for (line, value) in &literals {
            if value == "********" {
                record(*line, "\"********\"");
            }
        }
    }
    for (place, matched) in allowed.iter().zip(used) {
        if !matched && !place.reserved {
            wrong.push(format!(
                "{}: allowed to reference SECRET_MASK/resolve_on_save, but nothing there does; remove the entry ({})",
                place.path, place.why
            ));
        }
    }
    wrong
}

/// Shipping code outside the audited resolver allowlist must not handle
/// `SECRET_MASK`, `resolve_on_save`, or literal `"********"` ad hoc; secret
/// resolution goes through `ConfigStore` (`SecretBinding`) or an audited
/// origin-checked store.
#[test]
fn secret_mask_stays_in_audited_resolvers() {
    let wrong = secret_mask_violations(&workspace_sources(), SECRET_MASK_ALLOWED);
    assert!(
        wrong.is_empty(),
        "route masked secrets through ConfigStore::unmask/seal or add an origin-checked \
         resolver to SECRET_MASK_ALLOWED:\n{}",
        wrong.join("\n")
    );

    let bait = [
        Source {
            path: "acquire/src/bait.rs".to_owned(),
            text: "\
fn bad_const(k: &str) -> bool {
    k == droppedneedle_kernel::runtime_config::SECRET_MASK
}
fn bad_lit(k: &str) -> bool {
    k == \"********\"
}
fn bad_raw_lit(k: &str) -> bool {
    k == r#\"********\"#
}
fn bad_resolver(k: &str) -> bool {
    let _ = droppedneedle_kernel::runtime_config::mask::resolve_on_save(k, false);
    false
}
fn inline_comment_ok(k: &str) -> bool {
    let _ = k; // SECRET_MASK resolve_on_save \"********\"
    /* SECRET_MASK resolve_on_save \"********\" */
    false
}
#[cfg(test)]
mod tests {
    fn ok(k: &str) -> bool {
        let _ = droppedneedle_kernel::runtime_config::mask::resolve_on_save(k, false);
        k == droppedneedle_kernel::runtime_config::SECRET_MASK || k == \"********\"
    }
}
"
            .to_owned(),
        },
        Source {
            path: "kernel/src/runtime_config/mask.rs".to_owned(),
            text: "pub const SECRET_MASK: &str = \"********\";".to_owned(),
        },
    ];
    let caught = secret_mask_violations(&bait, &SECRET_MASK_ALLOWED[..1]);
    assert_eq!(
        caught.len(),
        4,
        "expected all 4 shipping bait references caught and comments/#[cfg(test)] skipped: {caught:#?}"
    );
}

/// Extract string literals from `const <name>: &[&str] = &[ ... ];`.
fn extract_str_slice_const(text: &str, const_name: &str) -> Vec<String> {
    let (stripped, literals) = split_literals(text);
    let needle = format!("const {const_name}");
    let Some(start) = stripped.find(&needle) else {
        return Vec::new();
    };
    let rest = &stripped[start..];
    let Some(eq) = rest.find('=') else {
        return Vec::new();
    };
    let after_eq = &rest[eq..];
    let Some(open) = after_eq.find('[') else {
        return Vec::new();
    };
    let Some(close) = find_matching_delim(after_eq.as_bytes(), open, b'[', b']') else {
        return Vec::new();
    };
    let slice_start = start + eq + open + 1;
    let slice_end = start + eq + close;
    let before_count = stripped[..slice_start].matches("\"\"").count();
    let inside_count = stripped[slice_start..slice_end].matches("\"\"").count();
    literals
        .into_iter()
        .skip(before_count)
        .take(inside_count)
        .map(|(_, value)| value)
        .collect()
}

fn find_matching_delim(bytes: &[u8], open_at: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, &b) in bytes.iter().enumerate().skip(open_at) {
        if b == open {
            depth += 1;
        } else if b == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn matches_segment_prefix(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn scope_browser_surface_violations(sources: &[Source]) -> Vec<String> {
    let scope_source = sources
        .iter()
        .find(|source| source.path == "auth/src/session/scope.rs")
        .expect("auth/src/session/scope.rs must exist");
    let scope_code = scope_source.shipping_code();
    let prefixes = extract_str_slice_const(&scope_code, "GLOBAL_DENY_PREFIXES");
    let exact = extract_str_slice_const(&scope_code, "GLOBAL_DENY_EXACT");
    assert!(
        !prefixes.is_empty(),
        "failed to parse GLOBAL_DENY_PREFIXES from auth/src/session/scope.rs"
    );

    let utoipa_path = Regex::new(r#"path\s*=\s*"(/api/v3/[^"]+)""#).unwrap();
    let section_route = Regex::new(r#"\bat\s+"(/api/v3/[^"]+)""#).unwrap();
    let mut wrong = Vec::new();
    for source in sources {
        if source.path == "auth/src/session/scope.rs"
            || source.is_unit_test_file()
            || source.is_test_support_file()
        {
            continue;
        }
        let code = source.shipping_code();
        for caps in utoipa_path
            .captures_iter(&code)
            .chain(section_route.captures_iter(&code))
        {
            let route = &caps[1];
            let sensitive_segment = route.split('/').any(|seg| {
                matches!(
                    seg,
                    "custom-cards" | "card-feeds" | "appearance" | "css-themes" | "layouts"
                )
            });
            if !sensitive_segment {
                continue;
            }
            let denied = exact.iter().any(|entry| entry == route)
                || prefixes
                    .iter()
                    .any(|prefix| matches_segment_prefix(route, prefix));
            if !denied {
                let offset = caps.get(0).map_or(0, |m| m.start());
                let line = code[..offset].matches('\n').count() + 1;
                wrong.push(format!(
                    "{}:{line}: browser-surface route {route} is not globally denied in auth/src/session/scope.rs",
                    source.path
                ));
            }
        }
    }
    wrong
}

/// Every route under `custom-cards`, `card-feeds`, `appearance`, `css-themes`,
/// or `layouts` (matched by exact path segment, never substring) must be
/// globally denied to API keys in `auth/src/session/scope.rs`.
#[test]
fn scope_covers_browser_surfaces() {
    let wrong = scope_browser_surface_violations(&workspace_sources());
    assert!(
        wrong.is_empty(),
        "add every browser-surface route prefix to GLOBAL_DENY_PREFIXES in \
         server/auth/src/session/scope.rs:\n{}",
        wrong.join("\n")
    );

    let bait = [
        Source {
            path: "auth/src/session/scope.rs".to_owned(),
            text: r#"
pub const GLOBAL_DENY_PREFIXES: &[&str] = &[
    "/api/v3/ignored/]-bracket", // inline comment with ] must not end the slice
    /* block comment with ] */
    "/api/v3/admin/custom-cards",
];
pub const GLOBAL_DENY_EXACT: &[&str] = &[];
"#
            .to_owned(),
        },
        Source {
            path: "src/bait.rs".to_owned(),
            text: r#"
#[utoipa::path(get, path = "/api/v3/admin/custom-cards/covered")]
fn ok_covered_cards() {}
#[utoipa::path(get, path = "/api/v3/me/layouts/{page}")]
fn bad_layout() {}
#[utoipa::path(get, path = "/api/v3/library/artists/{id}/appearances")]
fn ok_artist_appearances() {}
section_routes! { plain Appearance at "/api/v3/settings/appearance" }
"#
            .to_owned(),
        },
    ];
    let caught = scope_browser_surface_violations(&bait);
    assert_eq!(
        caught.len(),
        2,
        "expected layout and appearance routes caught while /appearances stays allowed: {caught:#?}"
    );
}

/// Unambiguous secret field names that must not appear on a shipping
/// `#[derive(...Debug...)]` struct or enum struct-variant unless typed as
/// `Secret` (or `Option<Secret>` / `Vec<Secret>`).
const SECRET_DEBUG_FIELD_NAMES: &[&str] = &[
    "password",
    "client_secret",
    "api_key",
    "access_token",
    "refresh_token",
    "ntfy_token",
    "user_token",
    "header_value",
    "discord_webhook",
    "pin_secret",
    "plaintext",
    "new_password",
    "current_password",
    "shared_secret",
    "auth_token",
    "server_access_token",
    "token_json",
    "code_verifier",
    "id_token",
    "recovery_code",
    "secret_encrypted",
    "session_key_encrypted",
];

fn skip_ws_and_attrs(bytes: &[u8], mut i: usize) -> usize {
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'#')
            && bytes.get(i + 1) == Some(&b'[')
            && let Some(close) = find_matching_delim(bytes, i + 1, b'[', b']')
        {
            i = close + 1;
            continue;
        }
        return i;
    }
}

fn skip_visibility(bytes: &[u8], mut i: usize) -> usize {
    if bytes.get(i..i + 3) == Some(b"pub")
        && bytes.get(i + 3).is_none_or(|&b| !is_ident_continue(b))
    {
        i += 3;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'(')
            && let Some(close) = find_matching_delim(bytes, i, b'(', b')')
        {
            i = close + 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
    }
    i
}

fn split_top_level_commas(text: &str) -> Vec<(usize, &str)> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let (mut paren, mut bracket, mut brace, mut angle) = (0usize, 0usize, 0usize, 0usize);
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b'<' => angle += 1,
            b'>' => {
                if i == 0 || bytes[i - 1] != b'-' {
                    angle = angle.saturating_sub(1);
                }
            }
            b',' if paren == 0 && bracket == 0 && brace == 0 && angle == 0 => {
                parts.push((start, &text[start..i]));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < text.len() {
        parts.push((start, &text[start..]));
    }
    parts
}

fn extract_named_fields(block: &str) -> Vec<(usize, String, String)> {
    let mut fields = Vec::new();
    for (item_off, item) in split_top_level_commas(block) {
        let bytes = item.as_bytes();
        let i = skip_visibility(bytes, skip_ws_and_attrs(bytes, 0));
        let (name_start, mut cur) = if bytes.get(i..i + 2) == Some(b"r#") {
            (i + 2, i + 2)
        } else {
            (i, i)
        };
        if !bytes.get(cur).is_some_and(|&b| is_ident_start(b)) {
            continue;
        }
        while cur < bytes.len() && is_ident_continue(bytes[cur]) {
            cur += 1;
        }
        let name = &item[name_start..cur];
        while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
            cur += 1;
        }
        if bytes.get(cur) != Some(&b':') || bytes.get(cur + 1) == Some(&b':') {
            continue;
        }
        let ty = item[cur + 1..].trim();
        if !ty.is_empty() {
            fields.push((item_off + name_start, name.to_owned(), ty.to_owned()));
        }
    }
    fields
}

fn is_secret_field_type(ty: &str) -> bool {
    let compact: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
    let is_plain_secret = |s: &str| s == "Secret" || s.ends_with("::Secret");
    if is_plain_secret(&compact) {
        return true;
    }
    for wrapper in ["Option<", "std::option::Option<", "Vec<", "std::vec::Vec<"] {
        if let Some(inner) = compact
            .strip_prefix(wrapper)
            .and_then(|rest| rest.strip_suffix('>'))
            && is_plain_secret(inner)
        {
            return true;
        }
    }
    false
}

fn unredacted_secret_debug_violations(sources: &[Source]) -> Vec<String> {
    let derive_re = Regex::new(r"#\[\s*derive\s*\(([^)]*)\)\s*\]").unwrap();
    let debug_word = Regex::new(r"\bDebug\b").unwrap();
    let mut wrong = Vec::new();

    for source in sources {
        if source.is_unit_test_file() || source.is_test_support_file() {
            continue;
        }
        let code = source.shipping_code();
        let (stripped, _) = split_literals(&code);
        let bytes = stripped.as_bytes();
        let mut seen_bodies = BTreeSet::new();

        for caps in derive_re.captures_iter(&stripped) {
            if !debug_word.is_match(&caps[1]) {
                continue;
            }
            let after_derive = caps.get(0).map_or(0, |m| m.end());
            let mut pos = skip_visibility(bytes, skip_ws_and_attrs(bytes, after_derive));
            let is_enum = if bytes.get(pos..pos + 6) == Some(b"struct")
                && bytes.get(pos + 6).is_some_and(|b| b.is_ascii_whitespace())
            {
                pos += 6;
                false
            } else if bytes.get(pos..pos + 4) == Some(b"enum")
                && bytes.get(pos + 4).is_some_and(|b| b.is_ascii_whitespace())
            {
                pos += 4;
                true
            } else {
                continue;
            };
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            let name_start = pos;
            if !bytes.get(pos).is_some_and(|&b| is_ident_start(b)) {
                continue;
            }
            while pos < bytes.len() && is_ident_continue(bytes[pos]) {
                pos += 1;
            }
            let type_name = &stripped[name_start..pos];

            // Skip optional generic parameter list `<...>`.
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if bytes.get(pos) == Some(&b'<')
                && let Some(close) = find_matching_delim(bytes, pos, b'<', b'>')
            {
                pos = close + 1;
            }
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            // Tuple or unit structs have no named fields.
            if matches!(bytes.get(pos), Some(b'(' | b';')) {
                continue;
            }
            // Advance past any `where ...` clause to the opening `{`.
            let (mut paren, mut bracket, mut angle) = (0usize, 0usize, 0usize);
            let mut brace_pos = None;
            while pos < bytes.len() {
                match bytes[pos] {
                    b'(' => paren += 1,
                    b')' => paren = paren.saturating_sub(1),
                    b'[' => bracket += 1,
                    b']' => bracket = bracket.saturating_sub(1),
                    b'<' => angle += 1,
                    b'>' => {
                        if pos == 0 || bytes[pos - 1] != b'-' {
                            angle = angle.saturating_sub(1);
                        }
                    }
                    b';' if paren == 0 && bracket == 0 && angle == 0 => break,
                    b'{' if paren == 0 && bracket == 0 && angle == 0 => {
                        brace_pos = Some(pos);
                        break;
                    }
                    _ => {}
                }
                pos += 1;
            }
            let Some(open) = brace_pos else {
                continue;
            };
            let Some(close) = find_matching_delim(bytes, open, b'{', b'}') else {
                continue;
            };
            if !seen_bodies.insert(open) {
                continue;
            }
            let body = &stripped[open + 1..close];
            let mut field_hits = Vec::new();
            if !is_enum {
                for (rel_off, name, ty) in extract_named_fields(body) {
                    field_hits.push((open + 1 + rel_off, name, ty));
                }
            } else {
                for (var_off, variant) in split_top_level_commas(body) {
                    let vbytes = variant.as_bytes();
                    let vi = skip_ws_and_attrs(vbytes, 0);
                    let Some(rel_open) = variant[vi..].find('{').map(|o| vi + o) else {
                        continue;
                    };
                    let Some(rel_close) = find_matching_delim(vbytes, rel_open, b'{', b'}') else {
                        continue;
                    };
                    let variant_fields = &variant[rel_open + 1..rel_close];
                    for (rel_off, name, ty) in extract_named_fields(variant_fields) {
                        field_hits.push((open + 1 + var_off + rel_open + 1 + rel_off, name, ty));
                    }
                }
            }
            for (abs_off, field_name, field_ty) in field_hits {
                if SECRET_DEBUG_FIELD_NAMES.contains(&field_name.as_str())
                    && !is_secret_field_type(&field_ty)
                {
                    let line = stripped[..abs_off].matches('\n').count() + 1;
                    wrong.push(format!(
                        "{}:{line}: `{type_name}.{field_name}: {field_ty}` derives Debug without redaction",
                        source.path
                    ));
                }
            }
        }
    }
    wrong
}

/// No shipping struct or enum struct-variant may `#[derive(Debug)]` while
/// holding an unredacted secret field unless typed as `Secret`.
#[test]
fn no_unredacted_secret_debug_derives() {
    let wrong = unredacted_secret_debug_violations(&workspace_sources());
    assert!(
        wrong.is_empty(),
        "remove Debug from #[derive(...)] and write an explicit redacting impl fmt::Debug \
         (or wrap the field in Secret):\n{}",
        wrong.join("\n")
    );

    let bait = [Source {
        path: "src/bait.rs".to_owned(),
        text: r#"
#[derive(Debug, Clone)]
pub struct BadStruct {
    pub username: String,
    pub password: String,
}
#[derive(Debug)]
pub enum BadEnum {
    Token { access_token: String },
    Safe(String),
}
#[derive(Debug)]
pub struct GoodSecret {
    pub password: Secret,
    pub api_key: Option<droppedneedle_kernel::runtime_config::Secret>,
}
#[derive(Clone)]
pub struct GoodManualDebug {
    pub password: String,
}
#[cfg(test)]
mod tests {
    #[derive(Debug)]
    struct TestOnly {
        password: String,
    }
}
"#
        .to_owned(),
    }];
    let caught = unredacted_secret_debug_violations(&bait);
    assert_eq!(
        caught.len(),
        2,
        "expected struct and enum-variant bait hits caught and Secret/manual/test skipped: {caught:#?}"
    );
}

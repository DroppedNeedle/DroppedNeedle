//! Query plan guards: declared statements reach guarded large tables and
//! scan lookups by key even before `ANALYZE` populates `sqlite_stat1`.

use std::collections::BTreeMap;

use droppedneedle_kernel::db::statement::{Declared, Schema};
use regex::Regex;

use super::statements::{IMPORT_MODULE, REGISTRIES};
use super::views::label_items;

/// The registered statements that read every indexed track on purpose:
/// the library-wide track list, its total, the key of the track at a
/// position in it and how many tracks each letter files (each over the
/// whole filtered list, in its sort order), the newest and oldest
/// imports, a random pick, the genres (everyone's, which a person's view
/// takes some albums' from) and one genre's tracks and total,
/// the playable totals across every folder, and the player apps' track
/// lists, totals and unplayed halves over the whole library (one album's
/// or one exact title's are families of their own, checked here), and
/// their lists of every track and genre. Also the upgrade worklist, which
/// reads every owned album's tracks to find each album's worst file, the
/// whole owned set (Weekly Mix's, and the groups the upgrade sweep leaves
/// to a person), which reads every tagged track for albums owned through
/// their tags. The acquire reads of one release group's or one recording's
/// tracks (the album and recording quality checks and "the library holds
/// it") walk only because no index covers lowered release-group or
/// recording ids; the expression indexes that cover them take them off
/// this list. The library's four: the scan's pass over every indexed track
/// of a live album, the continuation sweep's walk of every missing track
/// when no album is named, the remap sweep over every identified album's
/// tracks, and the loudness loop's look for the tracks it has not measured,
/// newest first, a background read about every 20 files.
/// Sound analysis's four: its look for the tracks it has not analysed, as
/// loudness's, about every 10 files; at a pass's end, the check for tracks
/// left under a folder that is not there and the drop of an old version's
/// rows once the new one covers every track; and the coverage counts on its
/// settings card, which an admin has open. (`VECTORS`, `SEARCH_TRACKS`, and
/// `LAST_NOT_ANALYSED` now drive from `idx_library_sound_analyses_serving`
/// and `idx_library_sound_analyses_failed` and seek `local_tracks` by key.)
/// Discover's two: the check for any local file, which stops at the first row,
/// and the owned groups with their album artist links, which read every tagged
/// track for albums owned through their tags. (Radio and Daily Mix track
/// lookups drive from `wanted CROSS JOIN` over the lowered artist and album
/// indexes and reach `local_tracks` by key.)
/// The library policy settings' three: the save preview's totals, which count
/// every track under the scopes asked about, the list of folders the catalog
/// holds tracks for, and the check for any track, which stops at the first
/// row. An admin opens these by hand.
/// The duplicates list, a curator's page that lists groups across the whole
/// library: it reads every tagged file to find the groups' owners.
/// The playlist import's one read: every live track once, to build the index
/// it matches the file's entries against, on a request a person started.
/// The lists on rotation's reads by a fact of every track (the newest, the
/// unplayed, the lossless, the long, one decade's and the decades' counts),
/// once a day for each active person, in the background.
/// The support bundle's counts, which count every track once when an admin
/// downloads it.
/// The library management overview's per-root counts and the Review updates
/// stale-rules selection, which share one album-state query that scans every
/// indexed track across configured roots when an admin opens the overview or
/// builds a Review updates plan.
const TRACK_WALKS: &[&str] = &[
    "droppedneedle_catalog::collections::rotation::sql::ADDED_RECENTLY",
    "droppedneedle_catalog::collections::rotation::sql::NEVER_PLAYED",
    "droppedneedle_catalog::collections::rotation::sql::LOSSLESS",
    "droppedneedle_catalog::collections::rotation::sql::LONG_ONES",
    "droppedneedle_catalog::collections::rotation::sql::DECADE",
    "droppedneedle_catalog::collections::rotation::sql::DECADE_SONGS",
    "droppedneedle_library::scan::sql::ALBUM_TRACKS",
    "droppedneedle_library::corrections::sql::CANDIDATE_ALBUMS",
    "droppedneedle_library::corrections::sql::CANDIDATES",
    "droppedneedle_library::duplicates::sql::DUPLICATE_ALBUMS",
    "droppedneedle_library::management::sql::OVERVIEW_ROOT_COUNTS",
    "droppedneedle_library::management::sql::OVERVIEW_STALE_RULES_ALBUMS",
    "droppedneedle_library::management::sql::LIVE_GENRE_CATALOG_ALBUMS",
    "droppedneedle_library::management::sql::LIVE_GENRE_CATALOG_ALBUMS_ROOT",
    "droppedneedle_library::loudness::sql::DUE_UNMEASURED",
    "droppedneedle_library::sound::sql::DUE",
    "droppedneedle_library::sound::sql::ANY_DUE",
    "droppedneedle_library::sound::sql::HAS_UNCOVERED_INDEXED",
    "droppedneedle_library::sound::sql::COVERAGE",
    "droppedneedle_catalog::local::sql::TRACK_PAGE_LIKE",
    "droppedneedle_catalog::local::sql::TRACK_PAGE_WORDS",
    "droppedneedle_catalog::local::sql::TRACK_KEY_AT_LIKE",
    "droppedneedle_catalog::local::sql::TRACK_KEY_AT_WORDS",
    "droppedneedle_catalog::local::sql::TRACK_LETTERS_LIKE",
    "droppedneedle_catalog::local::sql::TRACK_LETTERS_WORDS",
    "droppedneedle_catalog::local::sql::TRACK_COUNT_LIKE",
    "droppedneedle_catalog::local::sql::TRACK_COUNT_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_PAGE_LIKE",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_PAGE_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_KEY_AT_LIKE",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_KEY_AT_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_LETTERS_LIKE",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_LETTERS_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_COUNT_LIKE",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_COUNT_WORDS",
    "droppedneedle_catalog::local::rules::sql::SMART_PLAYLIST_CATALOG_COUNT",
    "droppedneedle_catalog::local::rules::sql::SMART_PLAYLIST_CATALOG_COVERS",
    "droppedneedle_catalog::local::sql::GENRES",
    "droppedneedle_catalog::local::sql::PLAYABLE_COUNTS",
    "droppedneedle_catalog::local::sql::IMPORT_TRACKS",
    "droppedneedle_catalog::local::sql::PLAYER_TRACK_PAGE",
    "droppedneedle_catalog::local::sql::PLAYER_TRACK_PAGE_SONGS",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_MARKS",
    "droppedneedle_catalog::local::sql::PLAYER_TRACK_COUNT",
    "droppedneedle_catalog::local::sql::PLAYER_TRACKS_UNPLAYED",
    "droppedneedle_catalog::local::sql::PLAYER_TRACKS_UNPLAYED_COUNT",
    "droppedneedle_compat::jellyfin::ids::sql::NEW_TRACKS",
    "droppedneedle_acquire::flows::sql::CUTOFF_UNMET",
    "droppedneedle_acquire::flows::sql::FLAGGED_GROUPS",
    "droppedneedle_catalog::local::sql::OWNED_GROUPS",
    "droppedneedle_catalog::discover::sql::HAS_LOCAL_FILES",
    "droppedneedle_catalog::discover::page::sql::ALL_OWNERS",
    "droppedneedle::settings::sql::SCOPE_TOTALS",
    "droppedneedle::settings::sql::CATALOG_ROOTS",
    "droppedneedle::settings::sql::ANY_TRACK",
    "droppedneedle::admin::sql::BUNDLE_COUNTS",
];

/// A person's view read from every album, where no index holds what it
/// keeps. An own library holding most of the server leaves out a few
/// albums, so its other side (`RestAlbums`) and its artists counted as
/// everyone's less that side (`LessRestAlbums`) start from every album;
/// what is in nobody's library (`Nobody`, an admin's view) is tested album
/// by album. `VIEW_ALBUM_FORMATS [Everything]` is `ALBUM_FORMAT_COUNTS`,
/// and `VIEW_RECENT_ALBUM_IDS` walks the creation index to a full page.
const VIEW_ALBUM_WALKS: &[&str] = &[
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_PAGE_LIKE [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_PAGE_WORDS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_KEY_AT_LIKE [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_KEY_AT_WORDS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_LETTERS_LIKE [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_LETTERS_WORDS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_COUNT_LIKE [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::sql::SMART_TRACK_CATALOG_COUNT_WORDS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_PAGE [WalkSongs|RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_KEY_AT [WalkSongs|RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_LETTERS [WalkSongs|RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_SCOPE_COUNT [WalkSongs|RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_TOTALS [WalkSongs|RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_COUNT [RestAlbums]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_LETTERS [RestAlbums]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FEW_REMOVED_OFFSET_PAGE [WalkWholeNotIn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FILTERED_COUNT [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FILTERED_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FORMAT_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_Q_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_ALBUM_FORMATS [Everything|WalkSongs|RestAlbums|RestSongs|Nobody]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_OVERFETCH_PAGE [Everything|WalkOwn|WalkOwnIn|WalkOwnSongs|WalkWhole|WalkWholeNotIn|WalkWholeSongs|NotMineOwn|NotMineOwnSongs|NotMineWhole|NotMineWholeSongs|NotMine|Nobody]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::artists::sql::VIEW_ARTIST_COUNT_PAGE [LessRestAlbums]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_DECADE_COVER [RestAlbums]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_DECADES [RestAlbums]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_GENRES [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_STATS_DELTA [RestAlbums]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_COUNT [RestAlbums]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_LETTERS [RestAlbums]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_TRACK_FORMATS [RestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::sql::VIEW_RECENT_ALBUM_IDS",
];

/// The genres' `Everything` combination, which is `GENRES`, the tallies of
/// someone who took out or lacks single songs, which test song by song
/// (`*Songs`), plus the lean narrowed track walks (`Walk*|Rest`) that stop at
/// a full page on their sort index.
const VIEW_TRACK_WALKS: &[&str] = &[
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_GENRES [Everything|WalkSongs|RestSongs]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_TRACK_FORMATS [WalkSongs|RestSongs]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_FEW_REMOVED_OFFSET_PAGE [WalkWholeNotIn]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_FORMAT_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_KEY_AT [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_GENRE_TRACK_WALK [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
];

/// Statements allowed to walk a guarded table, for one reason. An entry
/// `NAME [A|B]` allows only the combinations of family `NAME` whose label
/// holds choice `A` or `B`.
type Allowlist = &'static [&'static str];

/// Whether allowlist `entry` covers combination `label` of statement `name`.
fn allows(entry: &str, name: &str, label: &str) -> bool {
    match entry.split_once(" [") {
        None => entry == name,
        Some((family, choices)) => {
            family == name
                && choices
                    .trim_end_matches(']')
                    .split('|')
                    .any(|choice| label_items(label).contains(&choice))
        }
    }
}

/// The seven large tables guarded against walks when the planner has no
/// statistics, each with its low-cardinality columns and its allowlists. An
/// index range constrained only by low-cardinality columns (`state=?`,
/// `root_id=?`) reads a large share of the table, so it counts as a walk.
const GUARDED_SCAN_TABLES: &[(&str, &[&str], &[Allowlist])] = &[
    (
        "local_tracks",
        &["availability", "root_id"],
        &[
            TRACK_WALKS,
            VIEW_TRACK_WALKS,
            TRACK_ROOT_LONG_READS,
            TRACK_ROOT_ADMIN_READS,
            TRACK_WRITE_BREAKS,
        ],
    ),
    (
        "local_albums",
        &["root_id"],
        &[ALBUM_WALKS, VIEW_ALBUM_WALKS, ALBUM_ROOT_ADMIN_READS],
    ),
    ("library_play_history", &[], &[PLAY_HISTORY_WALKS]),
    ("media_imported_listens", &[], &[IMPORTED_LISTENS_WALKS]),
    (
        "download_tasks",
        &["status"],
        &[
            DOWNLOAD_TASK_WALKS,
            DOWNLOAD_LIVE_TASK_READS,
            DOWNLOAD_SETTLED_TASK_READS,
            DOWNLOAD_WRITE_BREAKS,
        ],
    ),
    ("catalog_playlist_tracks", &[], &[PLAYLIST_TRACK_WALKS]),
    (
        "library_identify_jobs",
        &["state", "priority"],
        &[
            IDENTIFY_JOB_WALKS,
            IDENTIFY_LIVE_JOB_READS,
            IDENTIFY_LIVE_JOB_WRITES,
            IDENTIFY_FINISHED_JOB_READS,
        ],
    ),
];

/// Background reads of one root's tracks on `read_long`. The catalog map
/// is the root's indexed rows by design. The scan's scope checks count or
/// list one scope, but the root form (`?2 = '.' OR ...`) leaves the index
/// no path range, so a sub-scope reads the whole root. The publisher's
/// check before a folder rename looks for tracks outside the folder
/// through `substr(lower(...))`, which no index ranges over.
const TRACK_ROOT_LONG_READS: &[&str] = &[
    "droppedneedle_library::scan::sql::LOAD_CATALOG_MAP",
    "droppedneedle_library::scan::sql::INDEXED_COUNT_IN_SCOPE",
    "droppedneedle_library::scan::sql::VANISH_COUNTS",
    "droppedneedle_library::scan::sql::SUB_SCOPE_VANISH_COUNTS",
    "droppedneedle_library::scan::sql::ROWS_FOUND_AT_TWINS",
    "droppedneedle_library::scan::sql::MISSING_CATALOG_PATHS",
    "droppedneedle_library::publish::sql::SUBTREE_OUTSIDE_TRACKS",
];

/// Admin reads over whole roots on the read pool: the held folders' track
/// counts, Library Management's overview and activation sample over the roots
/// its rules cover, and Audio Health's `MEASURED_V3` subtraction over the
/// sparse `idx_local_tracks_non_indexed` partial covering index
/// (`availability != 'indexed'`). An admin opens these by hand.
const TRACK_ROOT_ADMIN_READS: &[&str] = &[
    "droppedneedle_library::audio_health::sql::MEASURED_V3",
    "droppedneedle_library::scan::sql::LIST_HELD_SCOPES",
    "droppedneedle_library::management::sql::OVERVIEW_RULED_ALBUMS",
    "droppedneedle_library::management::sql::OVERVIEW_RULED_ALBUM_TRACKS",
    "droppedneedle_library::management::sql::ACTIVATION_PREFLIGHT_ALBUMS",
];

/// Every registered write statement on `local_tracks` stays bounded by key.
const TRACK_WRITE_BREAKS: &[&str] = &[];

/// Intentional full scans of `local_albums`: catalog browse/count/letter/year
/// pages, search LIKE queries, Discover shelves/anniversaries/release marks,
/// library management and repair scope walks (including the overview's
/// per-root counts and the Review updates stale-rules selection, which share
/// one album-state query), reconcile/identify backfills, Jellyfin new/retired
/// reads, support bundle counts, and the duplicates list (it finds albums that
/// own no release group).
const ALBUM_WALKS: &[&str] = &[
    "droppedneedle::admin::sql::BUNDLE_COUNTS",
    "droppedneedle_catalog::discover::engine::sources::sql::SET_SHELVES",
    "droppedneedle_catalog::discover::home::sql::ANNIVERSARY_ALBUMS",
    "droppedneedle_catalog::discover::home::sql::CRATE_ALBUM_IDS",
    "droppedneedle_catalog::discover::home::sql::RECENT_ALBUMS",
    "droppedneedle_catalog::discover::sql::RELEASE_MARKS",
    "droppedneedle_catalog::local::rules::albums::sql::SMART_ALBUM_CATALOG_COUNT",
    "droppedneedle_catalog::local::rules::albums::sql::SMART_ALBUM_CATALOG_KEY_AT",
    "droppedneedle_catalog::local::rules::albums::sql::SMART_ALBUM_CATALOG_LETTERS",
    "droppedneedle_catalog::local::rules::albums::sql::SMART_ALBUM_CATALOG_PAGE",
    "droppedneedle_catalog::local::sql::ALBUM_COUNT",
    "droppedneedle_catalog::local::sql::ALBUM_FORMAT_COUNTS",
    "droppedneedle_catalog::local::sql::ALBUM_KEY_AT",
    "droppedneedle_catalog::local::sql::ALBUM_LETTERS",
    "droppedneedle_catalog::local::sql::ALBUM_PAGE",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUM_COUNT",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUM_PAGE",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUMS_UNPLAYED",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUMS_UNPLAYED_COUNT",
    "droppedneedle_catalog::local::sql::PLAYER_ALBUM_YEARS",
    "droppedneedle_catalog::local::sql::RECENT_ALBUM_IDS",
    "droppedneedle_catalog::local::sql::STATS",
    "droppedneedle_catalog::local::sql::STATS_EXTRAS",
    "droppedneedle_catalog::search::sql::ALBUM_HITS",
    "droppedneedle_compat::jellyfin::ids::sql::NEW_ALBUMS",
    "droppedneedle_compat::jellyfin::ids::sql::RETIRED_ALBUMS",
    "droppedneedle_library::duplicates::sql::DUPLICATE_ALBUMS",
    "droppedneedle_library::identify::sql::RELOOK_DUE",
    "droppedneedle_library::management::sql::ALBUMS_OF_ARTISTS",
    "droppedneedle_library::management::sql::FILTERED_ALBUMS",
    "droppedneedle_library::management::sql::OVERVIEW_ROOT_COUNTS",
    "droppedneedle_library::management::sql::OVERVIEW_STALE_RULES_ALBUMS",
    "droppedneedle_library::reconcile::sql::GROUP_OWNED_ALBUMS",
    "droppedneedle_library::repairs::sql::COUNT_REPAIR_SCOPE",
    "droppedneedle_library::repairs::sql::EMPTY_DUPLICATE_CANDIDATES",
    "droppedneedle_library::repairs::sql::HYGIENE_CANDIDATES_EXIST",
    "droppedneedle_library::repairs::sql::QUEUE_REPAIR_WORK",
    "droppedneedle_library::repairs::sql::TRACK_ID_BACKFILL_ALBUMS",
];

/// Library Management's selection of every album in the roots an admin
/// picked, a read on the pool.
const ALBUM_ROOT_ADMIN_READS: &[&str] =
    &["droppedneedle_library::management::sql::ALBUMS_OF_ROOTS"];

/// Every registered statement on `library_play_history` reaches rows by key.
const PLAY_HISTORY_WALKS: &[&str] = &[];

/// Every registered statement on `media_imported_listens` reaches rows by key.
const IMPORTED_LISTENS_WALKS: &[&str] = &[];

/// Intentional scans of `download_tasks` over dedicated narrow partial or
/// covering indexes: activity counts, recent landed albums (stopped at 20
/// distinct groups in Rust), newest unsettled and retryable tasks (shown
/// failed/partial only), queue page/count, shown settled task ids (covering
/// id), upgrade history, plus the admin reason-code audit.
const DOWNLOAD_TASK_WALKS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::ACTIVITY_COUNTS",
    "droppedneedle_acquire::downloads::sql::LANDED_ALBUMS",
    "droppedneedle_acquire::downloads::sql::NEWEST_UNSETTLED",
    "droppedneedle_acquire::downloads::sql::QUEUE_COUNT",
    "droppedneedle_acquire::downloads::sql::QUEUE_PAGE",
    "droppedneedle_acquire::downloads::sql::RETRYABLE",
    "droppedneedle_acquire::downloads::sql::SHOWN_SETTLED_TASK_IDS",
    "droppedneedle_acquire::downloads::sql::STORED_REASONS",
    "droppedneedle_acquire::flows::sql::UPGRADE_HISTORY",
];

/// Reads of live download tasks (queued, downloading, processing), a set
/// bounded by open work: the worker's queue and live view with their
/// attempts, startup recovery, and the live-twin check.
const DOWNLOAD_LIVE_TASK_READS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::ACTIVE_TASKS_OVERLAY",
    "droppedneedle_acquire::downloads::sql::HAS_ACTIVE_OR_DUE_CLEANUP",
    "droppedneedle_acquire::downloads::sql::QUEUED_FOR_WORKER",
    "droppedneedle_acquire::downloads::sql::TASKS_IN",
    "droppedneedle_acquire::downloads::sql::ATTEMPTS_OF_TASKS_IN",
    "droppedneedle_acquire::downloads::sql::LIVE_TWIN",
];

/// Pooled reads over settled tasks by status, which grow with history
/// (rows are never deleted): only the settle pass's candidate read remains.
const DOWNLOAD_SETTLED_TASK_READS: &[&str] = &["droppedneedle_acquire::downloads::sql::SETTLEABLE"];

/// Every registered write statement on `download_tasks` stays bounded by key.
const DOWNLOAD_WRITE_BREAKS: &[&str] = &[];

/// Intentional scans of `library_identify_jobs`, which holds every
/// identification ever run: the scan diagnostics download's job counts by
/// state, one read when an admin presses it.
const IDENTIFY_JOB_WALKS: &[&str] = &["droppedneedle_library::repairs::sql::EXPORT_JOB_COUNTS"];

/// The Activity card's pooled reads of live jobs and failures: live,
/// failed and attention counts, totals, the next priority, the latest
/// failure and the jobs waiting on one. A set bounded by open work, plus
/// the failure rows (a small share of all jobs).
const IDENTIFY_LIVE_JOB_READS: &[&str] = &[
    "droppedneedle_library::activity::sql::JOB_COUNTS_BY_LIVE_STATE",
    "droppedneedle_library::activity::sql::JOB_TOTALS",
    "droppedneedle_library::activity::sql::NEXT_JOB_PRIORITY",
    "droppedneedle_library::activity::sql::FAILED_JOBS",
    "droppedneedle_library::activity::sql::WAITING_FAILURE_COUNTS",
    "droppedneedle_library::activity::sql::WAITING_JOBS_WITH_FAILURE",
];

/// Writes bounded by open work. The claim takes the first due job of each
/// live state (`LIMIT 1` per state, its plan pinned by
/// `scan_lookups_reach_albums_and_moves_by_key`); recovery requeues
/// running jobs at boot; the outage path reads jobs waiting in attention
/// and checks the live ones; an album's removal checks for a running job.
const IDENTIFY_LIVE_JOB_WRITES: &[&str] = &[
    "droppedneedle_library::identify::sql::NEXT_CLAIMABLE_JOB",
    "droppedneedle_library::identify::sql::RECOVER",
    "droppedneedle_library::identify::sql::OUTAGE_PROBE",
    "droppedneedle_library::identify::sql::REQUEUE_WAITED_OUT",
    "droppedneedle_library::removal::sql::HAS_LIVE_WORK",
];

/// Every finished-job cursor read now seeks `idx_identify_jobs_finished_updated`.
const IDENTIFY_FINISHED_JOB_READS: &[&str] = &[];

/// Intentional scans of `catalog_playlist_tracks`: background playlist-to-local
/// relinking.
const PLAYLIST_TRACK_WALKS: &[&str] =
    &["droppedneedle_catalog::collections::sql::PLAYLISTS_TO_LINK"];

/// Before the first ANALYZE (a fresh install) the planner has no
/// statistics, and an index led by `availability` can look as good as a
/// key: a read of one album's tracks then walks every indexed track. Every
/// registered statement outside the stale-checked allowlists in
/// [`GUARDED_SCAN_TABLES`] reaches all seven large tables (`local_tracks`,
/// `local_albums`, `library_play_history`, `media_imported_listens`,
/// `download_tasks`, `catalog_playlist_tracks`, `library_identify_jobs`)
/// by a key: never a `SCAN`, whichever index it walks, and never an index
/// range constrained only by the table's low-cardinality columns. The
/// importer's statements are left out: they run offline on the bundle's
/// rows.
#[test]
fn registered_statements_reach_tracks_by_key() {
    let dir = crate::common::ScratchDir::new("track-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");
    let has_stats: bool = app
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat1')",
            [],
            |row| row.get(0),
        )
        .expect("schema reads");
    assert!(!has_stats, "the template holds no planner statistics");
    let index_tables: BTreeMap<String, String> = app
        .prepare(
            "SELECT il.name, m.name FROM sqlite_schema AS m, pragma_index_list(m.name) AS il \
             WHERE m.type = 'table'",
        )
        .expect("index list prepares")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("index list reads")
        .collect::<Result<_, _>>()
        .expect("index rows read");

    let keyword = Regex::new(
        r"(?i)^(where|join|left|right|full|inner|outer|cross|on|set|indexed|group|order|limit|union|intersect|except|using|values|returning|natural|not|and|or|select|from|as)$",
    )
    .unwrap();
    let scan_re = Regex::new(r"^SCAN (\S+)(?: USING (?:COVERING )?INDEX (\S+))?").unwrap();
    let search_re = Regex::new(r"^SEARCH \S+ USING (?:COVERING )?INDEX (\S+) \((.*)\)$").unwrap();
    let column_re = Regex::new(r"^\w+").unwrap();

    let mut table_rules: Vec<_> = GUARDED_SCAN_TABLES
        .iter()
        .map(|(table, low_keys, lists)| {
            let alias_re = Regex::new(&format!(
                r"(?i)(?:FROM|JOIN|UPDATE|INTO|,)\s+{table}(?:\s+AS)?\s+([a-z_][a-z0-9_]*)"
            ))
            .unwrap();
            let allowed = lists
                .iter()
                .flat_map(|list| list.iter().map(|entry| (*entry, false)));
            (*table, *low_keys, alias_re, allowed.collect::<Vec<_>>())
        })
        .collect();
    let table_of = |index: &str| -> &str {
        index_tables
            .get(index)
            .unwrap_or_else(|| panic!("plan names index {index}, missing from the schema"))
    };

    let mut checked = 0;
    let mut wrong = Vec::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) || file.module.starts_with(IMPORT_MODULE) {
                continue;
            }
            for declared in file.declared {
                let (name, texts) = match declared {
                    Declared::Statement(one) => {
                        (one.name(), vec![(String::new(), one.text().to_owned())])
                    }
                    Declared::Family(family) => {
                        (family.name(), family.combinations().unwrap_or_default())
                    }
                    Declared::Fragment(_) | Declared::Row(_) => continue,
                };
                for (label, text) in texts {
                    let aliases_per_table: Vec<Vec<String>> = table_rules
                        .iter()
                        .map(|(table, _, alias_re, _)| {
                            let mut names = vec![(*table).to_owned()];
                            names.extend(
                                alias_re
                                    .captures_iter(&text)
                                    .map(|found| found[1].to_owned())
                                    .filter(|found| !keyword.is_match(found)),
                            );
                            names
                        })
                        .collect();
                    let mut statement = app
                        .prepare(&format!("EXPLAIN QUERY PLAN {text}"))
                        .expect("registered statement prepares");
                    let mut rows = statement.raw_query();
                    while let Some(row) = rows.next().expect("plan row reads") {
                        let detail: String = row.get(3).expect("plan detail reads");
                        for (at, (table, low_keys, _, allowed)) in
                            table_rules.iter_mut().enumerate()
                        {
                            // A plain scan names only an alias; an index names its table.
                            let walks = if let Some(found) = scan_re.captures(&detail) {
                                match found.get(2) {
                                    Some(index) => table_of(index.as_str()) == *table,
                                    None => {
                                        aliases_per_table[at].iter().any(|one| *one == found[1])
                                    }
                                }
                            } else if let Some(found) = search_re.captures(&detail) {
                                table_of(&found[1]) == *table
                                    && found[2].split(" AND ").all(|term| {
                                        column_re.find(term).is_some_and(|column| {
                                            low_keys.contains(&column.as_str())
                                        })
                                    })
                            } else {
                                false
                            };
                            if walks {
                                match allowed
                                    .iter_mut()
                                    .find(|(entry, _)| allows(entry, name, &label))
                                {
                                    Some((_, used)) => *used = true,
                                    None => {
                                        wrong.push(format!("[{table}] {name} {label}: {detail}"))
                                    }
                                }
                            }
                        }
                    }
                    checked += 1;
                }
            }
        }
    }
    for (table, _, _, allowed) in &table_rules {
        for (entry, used) in allowed {
            if !used {
                wrong.push(format!(
                    "[{table}] {entry}: listed in allowlist, but no longer walks {table} (or no longer exists); remove the entry"
                ));
            }
        }
    }
    assert!(checked > 0, "no statement checked");
    assert!(
        wrong.is_empty(),
        "statements that walk guarded large tables with no statistics:\n{}",
        wrong.join("\n")
    );
}

/// With no statistics (every first scan), the scan's per-file album lookup
/// and the run end's moved-track check reach their rows by key. The album
/// lookup never walks the live albums (`retired_into_album_id IS NULL`
/// holds for nearly all of them), and the moved-track check never walks
/// every move of the run for each track. Either walk grows with the rows
/// already there: the first made a 100,000-file first scan five times
/// slower by its end, the second makes a large retag's run end quadratic.
/// The discovery count seeks each scope's current files instead of walking
/// every inventory row of the run: inside the write it ran past the budget
/// on a 500,000-file library (#900). An index window's already-handled
/// check is reached by key and the compilation pre-pass reads a folder by
/// depth, so splitting a window that ran out of time makes it cheaper.
/// Lifting a held folder reads only the tracks that went missing in the
/// run, never the whole root once per held folder.
#[test]
fn scan_lookups_reach_albums_and_moves_by_key() {
    let dir = crate::common::ScratchDir::new("scan-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");
    let walks = [
        (
            "droppedneedle_library::scan::sql::ALBUMS_FOR_GROUPING",
            Regex::new(r"^SCAN local_albums|idx_local_albums_retired").unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::DEPARTED_FROM",
            Regex::new(r"^SEARCH m USING (?:COVERING )?INDEX \w+ \(run_id=\?\)$").unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::REGROUPED_COUNTS",
            Regex::new(r"^SEARCH m USING (?:COVERING )?INDEX \w+ \(run_id=\?\)$").unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::STAMP_DEPARTURE_ARRIVAL",
            Regex::new(r"^SCAN|\(run_id=\?\)$").unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::DROP_RETURNED_DEPARTURE",
            Regex::new(r"^SCAN|\(run_id=\?\)$").unwrap(),
        ),
        (
            "droppedneedle_library::identify::sql::INPUT_ALREADY_HANDLED",
            Regex::new(r"idx_identify_jobs_claim \(state=\?\)|^SCAN library_identify_jobs")
                .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::FOLDER_FILES",
            Regex::new(
                r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \((?:root_id=\?|root_id=\? AND <expr>=\?|root_id=\? AND relative_path.*)\)$",
            )
            .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::FOLDER_PATHS",
            Regex::new(
                r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \((?:root_id=\?|root_id=\? AND <expr>=\?|root_id=\? AND relative_path.*)\)$",
            )
            .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::ROOT_FILES",
            Regex::new(r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \(root_id=\?\)$")
                .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::ROOT_PATHS",
            Regex::new(r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \(root_id=\?\)$")
                .unwrap(),
        ),
        (
            "droppedneedle_library::identify::sql::NEXT_CLAIMABLE_JOB",
            Regex::new(
                r"MULTI-INDEX OR|^SCAN library_identify_jobs|FOR LAST \d+ TERMS OF ORDER BY",
            )
            .unwrap(),
        ),
        (
            "droppedneedle_library::scan::sql::CURRENT_INVENTORY_COUNT",
            Regex::new(r"^(?:SCAN i\b|SEARCH i USING (?:COVERING )?INDEX \w+ \(run_id=\?\)$)")
                .unwrap(),
        ),
    ];
    let texts: BTreeMap<&str, String> = droppedneedle_library::test_support::statement_files()
        .into_iter()
        .flat_map(|file| file.declared)
        .filter_map(|declared| match declared {
            Declared::Statement(one) => Some((one.name(), one.text().to_owned())),
            _ => None,
        })
        .collect();
    let mut wrong = Vec::new();
    let mut check = |walks: &[(&str, Regex)]| {
        for (name, walk) in walks {
            let Some(text) = texts.get(name) else {
                wrong.push(format!("{name}: not registered"));
                continue;
            };
            let mut statement = app
                .prepare(&format!("EXPLAIN QUERY PLAN {text}"))
                .expect("registered statement prepares");
            let mut rows = statement.raw_query();
            while let Some(row) = rows.next().expect("plan row reads") {
                let detail: String = row.get(3).expect("plan detail reads");
                if walk.is_match(&detail) {
                    wrong.push(format!("{name}: {detail}"));
                }
            }
        }
    };
    check(&walks);
    // After an upgrade the analyze pass reaches a new index one step at a
    // time: until then the other indexes have statistics and it has none.
    // The hold-lift check must still read only the tracks the run lost.
    app.execute_batch(
        "ANALYZE library_scan_held_scopes; \
         INSERT INTO sqlite_stat1 VALUES \
         ('local_tracks', 'idx_local_tracks_availability', '300000 150000 1000 1'); \
         ANALYZE sqlite_schema;",
    )
    .expect("statistics load");
    let hold_walk = || {
        Regex::new(r"^SCAN t\b|^SEARCH t USING (?:COVERING )?INDEX \w+ \(root_id=\?\)$").unwrap()
    };
    check(&[
        (
            "droppedneedle_library::scan::sql::SETTLED_HOLD_KEYS",
            hold_walk(),
        ),
        ("droppedneedle_library::scan::sql::ROWS_LET_GO", hold_walk()),
    ]);
    assert!(
        wrong.is_empty(),
        "scan lookups that walk:\n{}",
        wrong.join("\n")
    );
}

/// The held-file checks run once per failed task on every retry pass and
/// history page, so each reaches its rows by key both before `ANALYZE` (no
/// `sqlite_stat1`) and with skewed `sqlite_stat1` (album-heavy
/// `idx_download_tasks_ask` and import-folder-heavy NULL `source_task_id` on
/// `idx_acquire_held_files_task`): never a table/index scan, never an
/// automatic index, never a Bloom filter, and never every task a user asked
/// for (`idx_download_tasks_ask` without its recording term).
#[test]
fn held_asks_reach_tasks_and_files_by_key() {
    let dir = crate::common::ScratchDir::new("held-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");
    let by_ask =
        Regex::new(r"INDEX idx_download_tasks_ask \(user_id=\? AND download_type=\? AND <expr>=\?")
            .unwrap();
    let by_id =
        Regex::new(r"^SEARCH t USING INDEX sqlite_autoindex_download_tasks_1 \(id=\?\)$").unwrap();
    let held = Regex::new(
        r"INDEX idx_acquire_held_files_task \(source_task_id=\?|^SEARCH e (EXISTS )?USING INTEGER PRIMARY KEY",
    )
    .unwrap();
    let mut statements: BTreeMap<&str, String> = BTreeMap::new();
    let mut families: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
    for file in droppedneedle_acquire::test_support::statement_files() {
        for declared in file.declared {
            match declared {
                Declared::Statement(one) => {
                    statements.insert(one.name(), one.text().to_owned());
                }
                Declared::Family(family) => {
                    families.insert(family.name(), family.combinations().unwrap_or_default());
                }
                Declared::Fragment(_) | Declared::Row(_) => {}
            }
        }
    }
    let mut cases: Vec<(String, String, bool)> = vec![
        (
            "droppedneedle_acquire::held::sql::ASK_HOLDS".to_owned(),
            statements["droppedneedle_acquire::held::sql::ASK_HOLDS"].clone(),
            true,
        ),
        (
            "droppedneedle_acquire::held::sql::ALBUM_VERSION_FILES".to_owned(),
            statements["droppedneedle_acquire::held::sql::ALBUM_VERSION_FILES"].clone(),
            true,
        ),
        (
            "droppedneedle_acquire::held::sql::TASK_HOLDS".to_owned(),
            statements["droppedneedle_acquire::held::sql::TASK_HOLDS"].clone(),
            false,
        ),
    ];
    for family in ["ASKS_HOLDING", "ASKS_HOLDING_ENTRIES"] {
        let name = format!("droppedneedle_acquire::held::sql::{family}");
        let combos = families
            .get(name.as_str())
            .expect("held ask family registered");
        assert!(!combos.is_empty(), "{family} has ListLen combinations");
        for (label, text) in combos {
            cases.push((format!("{name} [{label}]"), text.clone(), true));
        }
    }

    let check_all = |phase: &str| {
        let mut wrong = Vec::new();
        for (name, text, expects_ask) in &cases {
            let mut statement = app
                .prepare(&format!("EXPLAIN QUERY PLAN {text}"))
                .expect("registered statement prepares");
            let mut rows = statement.raw_query();
            let mut details = Vec::new();
            let mut asks = 0;
            let mut file_seeks = 0;
            while let Some(row) = rows.next().expect("plan row reads") {
                let detail: String = row.get(3).expect("plan detail reads");
                details.push(detail.clone());
                if detail.contains("AUTOMATIC")
                    || detail.contains("BLOOM FILTER")
                    || detail.contains("TEMP B-TREE")
                {
                    wrong.push(format!("{phase} {name}: {detail}"));
                    continue;
                }
                if by_ask.is_match(&detail) {
                    asks += 1;
                } else if detail.contains("INDEX idx_acquire_held_files_task (source_task_id=?") {
                    file_seeks += 1;
                } else if (detail.starts_with("SEARCH") || detail.starts_with("SCAN"))
                    && detail != "SCAN CONSTANT ROW"
                    && !by_id.is_match(&detail)
                    && !held.is_match(&detail)
                {
                    wrong.push(format!("{phase} {name}: {detail}"));
                }
            }
            if wrong
                .iter()
                .any(|line| line.starts_with(&format!("{phase} {name}:")))
            {
                wrong.push(format!("  plan: {details:?}"));
            }
            if *expects_ask && asks == 0 {
                wrong.push(format!(
                    "{phase} {name}: never reads tasks by their ask: {details:?}"
                ));
            }
            if file_seeks == 0 {
                wrong.push(format!(
                    "{phase} {name}: never seeks acquire_held_files by source_task_id: {details:?}"
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "held checks that walk or use bad plans ({phase}):\n{}",
            wrong.join("\n")
        );
    };

    check_all("without sqlite_stat1");

    // Skewed statistics matching an album-heavy download history and an
    // import-folder-heavy held queue (most acquire_held_files rows carry NULL
    // source_task_id, while download_tasks is dominated by album rows where
    // COALESCE(recording_mbid, '') = '').
    app.execute_batch(
        "ANALYZE; \
         DELETE FROM sqlite_stat1 WHERE tbl IN ( \
           'download_tasks', 'acquire_held_files', 'acquire_held_entries' \
         ); \
         INSERT INTO sqlite_stat1 VALUES \
           ('download_tasks', 'sqlite_autoindex_download_tasks_1', '50000 1'), \
           ('download_tasks', 'idx_download_tasks_ask', '50000 25000 25000 25000 2 2 1'), \
           ('download_tasks', 'idx_download_tasks_status', '50000 12500'), \
           ('download_tasks', 'idx_download_tasks_status_created', '50000 12500 1'), \
           ('download_tasks', 'idx_download_tasks_rgmbid', '50000 2'), \
           ('download_tasks', 'idx_download_tasks_rgmbid_lower', '50000 2'), \
           ('acquire_held_entries', 'idx_acquire_held_entries_expiry', '5000 2500 1'), \
           ('acquire_held_entries', 'idx_acquire_held_entries_retry', '5000 2500 10'), \
           ('acquire_held_entries', 'idx_acquire_held_entries_user', '5000 2500 1250'), \
           ('acquire_held_files', 'idx_acquire_held_files_entry', '50000 10 5'), \
           ('acquire_held_files', 'idx_acquire_held_files_task', '50000 5000 2500'); \
         ANALYZE sqlite_schema;",
    )
    .expect("skewed stat1 loads");

    check_all("with skewed sqlite_stat1");
}

/// `TRACK_FILE_BY_PATH` must seek `local_tracks` via its unique
/// `(root_id, relative_path)` index (`sqlite_autoindex_local_tracks_2`) both
/// before `ANALYZE` (no `sqlite_stat1`) and after `sqlite_stat1` carries
/// 100k-scale statistics.
#[test]
fn track_file_by_path_uses_unique_index_with_and_without_stat1() {
    let dir = crate::common::ScratchDir::new("track-by-path-plan");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");
    let sql_text = droppedneedle_media::test_support::statement_files()
        .into_iter()
        .flat_map(|file| file.declared)
        .find_map(|declared| match declared {
            Declared::Statement(one)
                if one.name() == "droppedneedle_media::stream::sql::TRACK_FILE_BY_PATH" =>
            {
                Some(one.text().to_owned())
            }
            _ => None,
        })
        .expect("TRACK_FILE_BY_PATH is registered");

    let assert_unique_seek = |phase: &str| {
        let mut stmt = app
            .prepare(&format!("EXPLAIN QUERY PLAN {sql_text}"))
            .expect("statement prepares");
        let details: Vec<String> = stmt
            .query_map(["root-1", "Artist/Album/01.flac"], |row| {
                row.get::<_, String>(3)
            })
            .expect("plan queries")
            .collect::<Result<_, _>>()
            .expect("plan rows read");
        assert!(
            details.iter().any(|detail| {
                detail.contains("SEARCH local_tracks USING INDEX sqlite_autoindex_local_tracks_2")
                    && detail.contains("root_id=? AND relative_path=?")
            }),
            "{phase}: expected unique index seek, got {details:?}"
        );
        assert!(
            details.iter().all(|detail| !detail.starts_with("SCAN ")),
            "{phase}: unexpected table scan: {details:?}"
        );
    };

    assert_unique_seek("without sqlite_stat1");

    app.execute_batch(
        "ANALYZE; \
         DELETE FROM sqlite_stat1 WHERE tbl = 'local_tracks'; \
         INSERT INTO sqlite_stat1 VALUES \
         ('local_tracks', 'sqlite_autoindex_local_tracks_2', '100000 50000 1'), \
         ('local_tracks', 'idx_local_tracks_availability', '100000 95000 50000 1'); \
         ANALYZE sqlite_schema;",
    )
    .expect("stat1 loads");

    assert_unique_seek("with 100k sqlite_stat1");
}

/// Zero-migration 100k hot-query and writer-lane plan guards: writer-lane
/// break lists stay empty and every tuned statement keeps its indexed plan
/// both before `ANALYZE` (no `sqlite_stat1`) and with skewed 100k-scale
/// `sqlite_stat1` rows.
#[test]
fn hot_queries_and_writer_lane_plans_hold_with_and_without_stat1() {
    assert!(
        TRACK_WRITE_BREAKS.is_empty(),
        "TRACK_WRITE_BREAKS must stay empty, found: {TRACK_WRITE_BREAKS:?}"
    );
    assert!(
        DOWNLOAD_WRITE_BREAKS.is_empty(),
        "DOWNLOAD_WRITE_BREAKS must stay empty, found: {DOWNLOAD_WRITE_BREAKS:?}"
    );

    let dir = crate::common::ScratchDir::new("hot-query-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");

    let mut statements: BTreeMap<&str, String> = BTreeMap::new();
    let mut families: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                match declared {
                    Declared::Statement(one) => {
                        statements.insert(one.name(), one.text().to_owned());
                    }
                    Declared::Family(family) => {
                        families.insert(family.name(), family.combinations().unwrap_or_default());
                    }
                    Declared::Fragment(_) | Declared::Row(_) => {}
                }
            }
        }
    }

    let plan_of = |conn: &rusqlite::Connection, sql_text: &str| -> Vec<(i64, String)> {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql_text}"))
            .expect("statement prepares");
        let mut rows = stmt.raw_query();
        let mut details = Vec::new();
        while let Some(row) = rows.next().expect("plan row reads") {
            let parent: i64 = row.get(1).expect("plan parent reads");
            let detail: String = row.get(3).expect("plan detail reads");
            details.push((parent, detail));
        }
        details
    };

    let check_all = |phase: &str| {
        // 1. LIBRARY_BYTES reads only the ~8-row format stats table.
        let lib_bytes = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::requests::sql::LIBRARY_BYTES")
                .expect("LIBRARY_BYTES registered"),
        );
        assert!(
            lib_bytes
                .iter()
                .any(|(_, d)| d.contains("SCAN catalog_track_format_stats")),
            "{phase}: LIBRARY_BYTES must scan catalog_track_format_stats, got {lib_bytes:?}"
        );
        assert!(
            lib_bytes.iter().all(|(_, d)| !d.contains("local_tracks")),
            "{phase}: LIBRARY_BYTES must not touch local_tracks, got {lib_bytes:?}"
        );

        // 2. SERVING_VERSION and ANALYSED_COUNTS use two O(log N) seeks on
        // idx_library_sound_analyses_serving plus idx_library_sound_analyses_failed.
        let serving = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sound::sql::SERVING_VERSION")
                .expect("SERVING_VERSION registered"),
        );
        assert!(
            serving.iter().any(|(_, d)| {
                d.contains("COVERING INDEX idx_library_sound_analyses_serving (analysis_version>?)")
            }),
            "{phase}: SERVING_VERSION missing >? seek: {serving:?}"
        );
        assert!(
            serving.iter().any(|(_, d)| {
                d.contains("COVERING INDEX idx_library_sound_analyses_serving (analysis_version<?)")
            }),
            "{phase}: SERVING_VERSION missing <? seek: {serving:?}"
        );
        assert!(
            serving
                .iter()
                .all(|(_, d)| !d.contains("SCAN library_sound_analyses")),
            "{phase}: SERVING_VERSION must not scan library_sound_analyses: {serving:?}"
        );

        let counts = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sound::sql::ANALYSED_COUNTS")
                .expect("ANALYSED_COUNTS registered"),
        );
        assert!(
            counts.iter().any(|(_, d)| {
                d.contains("COVERING INDEX idx_library_sound_analyses_serving (analysis_version>?)")
            }) && counts.iter().any(|(_, d)| {
                d.contains("COVERING INDEX idx_library_sound_analyses_serving (analysis_version<?)")
            }),
            "{phase}: ANALYSED_COUNTS missing serving version seeks: {counts:?}"
        );
        assert!(
            counts.iter().any(|(_, d)| {
                d.contains("COVERING INDEX idx_library_sound_analyses_serving (analysis_version=? AND outcome=?)")
            }),
            "{phase}: ANALYSED_COUNTS missing analysed count covering seek: {counts:?}"
        );
        assert!(
            counts.iter().any(|(_, d)| {
                d.contains("USING INDEX idx_library_sound_analyses_failed (analysis_version=?)")
            }),
            "{phase}: ANALYSED_COUNTS missing failed index seek: {counts:?}"
        );
        assert!(
            counts
                .iter()
                .all(|(_, d)| !d.contains("SCAN library_sound_analyses")),
            "{phase}: ANALYSED_COUNTS must not scan library_sound_analyses: {counts:?}"
        );

        // 3. Removed-root keyset read and unjudged cleanup.
        let removed_tracks = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sql::REMOVED_ROOT_INDEXED_TRACK_IDS")
                .expect("REMOVED_ROOT_INDEXED_TRACK_IDS registered"),
        );
        assert!(
            removed_tracks.iter().any(|(_, d)| {
                d.contains("SEARCH local_tracks USING INDEX sqlite_autoindex_local_tracks_2 (root_id=? AND relative_path>?)")
            }),
            "{phase}: REMOVED_ROOT_INDEXED_TRACK_IDS must keyset on (root_id, relative_path): {removed_tracks:?}"
        );
        assert!(
            removed_tracks
                .iter()
                .all(|(_, d)| !d.contains("TEMP B-TREE FOR ORDER BY")),
            "{phase}: REMOVED_ROOT_INDEXED_TRACK_IDS must not temp-sort: {removed_tracks:?}"
        );

        let unjudged = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sql::DROP_ROOT_UNJUDGED_NON_INDEXED")
                .expect("DROP_ROOT_UNJUDGED_NON_INDEXED registered"),
        );
        assert!(
            unjudged
                .iter()
                .any(|(_, d)| d.contains("SCAN library_scan_unjudged_tracks")),
            "{phase}: DROP_ROOT_UNJUDGED_NON_INDEXED must drive from library_scan_unjudged_tracks: {unjudged:?}"
        );
        assert!(
            unjudged.iter().any(|(_, d)| {
                d.contains("SEARCH t USING INDEX sqlite_autoindex_local_tracks_1 (id=?)")
            }),
            "{phase}: DROP_ROOT_UNJUDGED_NON_INDEXED must seek local_tracks by PK: {unjudged:?}"
        );

        // 4. MIX_ARTIST_TRACKS and RADIO_TRACKS_BY_ARTISTS drive Branches 1 & 2
        // from idx_local_artist_identity_provider_lower and probe outer tracks by PK.
        for family_name in [
            "droppedneedle_catalog::discover::sql::MIX_ARTIST_TRACKS",
            "droppedneedle_catalog::discover::radio::sql::RADIO_TRACKS_BY_ARTISTS",
        ] {
            let combos = families.get(family_name).expect("family registered");
            assert!(!combos.is_empty(), "{family_name} has combinations");
            for (label, text) in combos {
                let details = plan_of(&app, text);
                let artist_seeks = details
                    .iter()
                    .filter(|(_, d)| {
                        d.contains("idx_local_artist_identity_provider_lower (<expr>=?)")
                    })
                    .count();
                assert!(
                    artist_seeks >= 2,
                    "{phase}: {family_name} [{label}] must seek idx_local_artist_identity_provider_lower in both identified branches, got {artist_seeks}: {details:?}"
                );
                assert!(
                    details.iter().any(|(_, d)| {
                        d.contains(
                            "idx_local_tracks_id_availability_album (id=? AND availability=?)",
                        )
                    }),
                    "{phase}: {family_name} [{label}] outer track lookup must use idx_local_tracks_id_availability_album: {details:?}"
                );
                if family_name.ends_with("MIX_ARTIST_TRACKS") {
                    assert!(
                        details
                            .iter()
                            .filter(|(parent, _)| *parent == 0)
                            .all(|(_, d)| !d.contains("TEMP B-TREE FOR ORDER BY")),
                        "{phase}: MIX_ARTIST_TRACKS [{label}] outer ORDER BY id must not temp-sort: {details:?}"
                    );
                }
            }
        }

        // 5. SHOWN_SETTLED_TASK_IDS, PURGE_ALBUM_TASK_BY_ID, and RETRYABLE_IN.
        let shown = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::downloads::sql::SHOWN_SETTLED_TASK_IDS")
                .expect("SHOWN_SETTLED_TASK_IDS registered"),
        );
        assert!(
            shown.iter().any(|(_, d)| {
                d.contains("SCAN download_tasks USING INDEX idx_download_tasks_shown_settled")
            }),
            "{phase}: SHOWN_SETTLED_TASK_IDS must use idx_download_tasks_shown_settled: {shown:?}"
        );

        let purge_by_id = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::downloads::sql::PURGE_ALBUM_TASK_BY_ID")
                .expect("PURGE_ALBUM_TASK_BY_ID registered"),
        );
        assert!(
            purge_by_id.iter().any(|(_, d)| {
                d.contains(
                    "SEARCH download_tasks USING INDEX sqlite_autoindex_download_tasks_1 (id=?)",
                )
            }),
            "{phase}: PURGE_ALBUM_TASK_BY_ID must seek by PK: {purge_by_id:?}"
        );
        assert!(
            purge_by_id.iter().all(|(_, d)| !d.starts_with("SCAN ")),
            "{phase}: PURGE_ALBUM_TASK_BY_ID must not scan: {purge_by_id:?}"
        );

        let retryable_in = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::downloads::sql::RETRYABLE_IN")
                .expect("RETRYABLE_IN registered"),
        );
        assert!(
            retryable_in.iter().any(|(_, d)| {
                d.contains("SEARCH t USING INDEX sqlite_autoindex_download_tasks_1 (id=?)")
            }),
            "{phase}: RETRYABLE_IN must seek t by PK: {retryable_in:?}"
        );
        assert!(
            retryable_in.iter().any(|(_, d)| {
                d.starts_with("SEARCH n USING ") && d.contains("idx_download_tasks_ask")
            }),
            "{phase}: RETRYABLE_IN must seek n via idx_download_tasks_ask: {retryable_in:?}"
        );
        assert!(
            retryable_in
                .iter()
                .all(|(_, d)| !d.contains("SCAN download_tasks") && !d.contains("SCAN t")),
            "{phase}: RETRYABLE_IN must not scan download_tasks: {retryable_in:?}"
        );

        // 6. Chunked sound cutover drains, set-based clear_history, snapshot
        //    TOCTOU delete, search json_each by recording, and batched Year
        //    heard-before lookup must stay indexed in both stat1 modes.
        let drop_analyses = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sound::sql::DROP_OLD_ANALYSES_CHUNK")
                .expect("DROP_OLD_ANALYSES_CHUNK registered"),
        );
        assert!(
            drop_analyses.iter().any(|(_, d)| d
                .contains("SEARCH library_sound_analyses USING INTEGER PRIMARY KEY (rowid=?)")),
            "{phase}: DROP_OLD_ANALYSES_CHUNK must delete by rowid PK: {drop_analyses:?}"
        );
        assert!(
            drop_analyses.iter().any(|(_, d)| {
                d.contains("COVERING INDEX idx_library_sound_analyses_serving (analysis_version=?)")
            }),
            "{phase}: DROP_OLD_ANALYSES_CHUNK subquery must seek idx_library_sound_analyses_serving: {drop_analyses:?}"
        );

        let drop_tags = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sound::sql::DROP_OLD_TAG_VERSIONS_CHUNK")
                .expect("DROP_OLD_TAG_VERSIONS_CHUNK registered"),
        );
        assert!(
            drop_tags.iter().any(|(_, d)| {
                d.contains(
                    "COVERING INDEX idx_library_track_sound_tags_lookup (analysis_version=?)",
                )
            }),
            "{phase}: DROP_OLD_TAG_VERSIONS_CHUNK subquery must seek idx_library_track_sound_tags_lookup: {drop_tags:?}"
        );
        assert!(
            drop_tags
                .iter()
                .all(|(_, d)| !d.contains("SCAN library_track_sound_tags")),
            "{phase}: DROP_OLD_TAG_VERSIONS_CHUNK must not scan library_track_sound_tags: {drop_tags:?}"
        );

        let hide_batch = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::downloads::sql::HIDE_TASKS_BATCH")
                .expect("HIDE_TASKS_BATCH registered"),
        );
        assert!(
            hide_batch.iter().any(|(_, d)| {
                d.contains(
                    "SEARCH download_tasks USING INDEX sqlite_autoindex_download_tasks_1 (id=?)",
                )
            }),
            "{phase}: HIDE_TASKS_BATCH must seek download_tasks by PK: {hide_batch:?}"
        );
        assert!(
            hide_batch
                .iter()
                .all(|(_, d)| !d.contains("idx_download_tasks_status")),
            "{phase}: HIDE_TASKS_BATCH must not walk idx_download_tasks_status: {hide_batch:?}"
        );

        let delete_snaps = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sql::DELETE_EXPIRED_METADATA_SNAPSHOTS_BY_ROWIDS")
                .expect("DELETE_EXPIRED_METADATA_SNAPSHOTS_BY_ROWIDS registered"),
        );
        assert!(
            delete_snaps.iter().any(|(_, d)| {
                d.contains("SEARCH library_management_metadata_snapshots USING INTEGER PRIMARY KEY (rowid=?)")
            }),
            "{phase}: DELETE_EXPIRED_METADATA_SNAPSHOTS_BY_ROWIDS must seek outer by rowid: {delete_snaps:?}"
        );
        assert!(
            delete_snaps
                .iter()
                .any(|(_, d)| d.contains("idx_local_album_identity_release_lower")),
            "{phase}: DELETE_EXPIRED_METADATA_SNAPSHOTS_BY_ROWIDS must seek idx_local_album_identity_release_lower: {delete_snaps:?}"
        );
        assert!(
            delete_snaps
                .iter()
                .any(|(_, d)| { d.contains("SEARCH ns USING INTEGER PRIMARY KEY (rowid>?)") }),
            "{phase}: DELETE_EXPIRED_METADATA_SNAPSHOTS_BY_ROWIDS must seek ns by rowid>?: {delete_snaps:?}"
        );

        let sibling_snaps = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sql::METADATA_SNAPSHOT_SIBLING_ENTITIES")
                .expect("METADATA_SNAPSHOT_SIBLING_ENTITIES registered"),
        );
        assert!(
            sibling_snaps.iter().any(|(_, d)| {
                d.contains(
                    "COVERING INDEX sqlite_autoindex_library_management_metadata_snapshots_2 (provider=? AND entity_kind=?)",
                )
            }),
            "{phase}: METADATA_SNAPSHOT_SIBLING_ENTITIES must walk covering unique index once: {sibling_snaps:?}"
        );

        let by_recording = plan_of(
            &app,
            statements
                .get("droppedneedle_catalog::search::sql::SONG_HITS_BY_RECORDING")
                .expect("SONG_HITS_BY_RECORDING registered"),
        );
        assert!(
            by_recording
                .iter()
                .any(|(_, d)| d.contains("idx_local_track_identity_recording_lower")),
            "{phase}: SONG_HITS_BY_RECORDING must seek idx_local_track_identity_recording_lower: {by_recording:?}"
        );
        assert!(
            by_recording
                .iter()
                .any(|(_, d)| d.contains("idx_local_tracks_recording_lower")),
            "{phase}: SONG_HITS_BY_RECORDING must seek idx_local_tracks_recording_lower: {by_recording:?}"
        );
        assert!(
            by_recording
                .iter()
                .all(|(_, d)| !d.contains("SCAN cb") && !d.contains("SCAN local_albums")),
            "{phase}: SONG_HITS_BY_RECORDING must not scan local_albums: {by_recording:?}"
        );

        let heard_before = plan_of(
            &app,
            statements
                .get("droppedneedle_catalog::year::sql::HEARD_BEFORE_BATCH")
                .expect("HEARD_BEFORE_BATCH registered"),
        );
        assert!(
            heard_before.iter().any(|(_, d)| {
                d.contains("SEARCH media_imported_listens")
                    && d.contains(
                        "idx_media_imported_listens_user_artist (user_id=? AND artist_mbid=?)",
                    )
            }),
            "{phase}: HEARD_BEFORE_BATCH must seek idx_media_imported_listens_user_artist: {heard_before:?}"
        );
    };

    check_all("without sqlite_stat1");

    app.execute_batch(
        "ANALYZE; \
         DELETE FROM sqlite_stat1 WHERE tbl IN ( \
           'local_tracks', 'local_albums', 'local_track_artists', \
           'local_artist_external_identities', 'library_sound_analyses', \
           'library_track_sound_tags', 'library_scan_unjudged_tracks', \
           'download_tasks', 'catalog_track_format_stats', \
           'library_management_metadata_snapshots', 'media_imported_listens' \
         ); \
         INSERT INTO sqlite_stat1 VALUES \
           ('catalog_track_format_stats', NULL, '8'), \
           ('local_tracks', 'sqlite_autoindex_local_tracks_1', '100000 1'), \
           ('local_tracks', 'sqlite_autoindex_local_tracks_2', '100000 50000 1'), \
           ('local_tracks', 'idx_local_tracks_availability', '100000 95000 50000 1'), \
           ('local_tracks', 'idx_local_tracks_recent', '100000 95000 1 1'), \
           ('local_tracks', 'idx_local_tracks_id_availability_album', '100000 1 1 1'), \
           ('local_tracks', 'idx_local_tracks_album_availability', '100000 10 10'), \
           ('local_tracks', 'idx_local_tracks_recording_lower', '80000 1'), \
           ('local_albums', 'sqlite_autoindex_local_albums_1', '10000 1'), \
           ('local_albums', 'idx_local_albums_artist_id', '10000 5'), \
           ('local_track_artists', 'idx_local_track_artists_reverse', '100000 50 1'), \
           ('local_artist_external_identities', 'sqlite_autoindex_local_artist_external_identities_2', '3000 3000 1'), \
           ('local_artist_external_identities', 'idx_local_artist_identity_provider_lower', '3000 1'), \
           ('library_sound_analyses', 'idx_library_sound_analyses_serving', '100000 100000 99000 1'), \
           ('library_sound_analyses', 'idx_library_sound_analyses_failed', '1000 1000 1 1'), \
           ('library_track_sound_tags', 'idx_library_track_sound_tags_lookup', '300000 300000 10000 1 1'), \
           ('library_scan_unjudged_tracks', NULL, '25'), \
           ('download_tasks', 'sqlite_autoindex_download_tasks_1', '50000 1'), \
           ('download_tasks', 'idx_download_tasks_status_created', '50000 12500 1'), \
           ('download_tasks', 'idx_download_tasks_shown', '120 1'), \
           ('download_tasks', 'idx_download_tasks_ask', '50000 25000 25000 2 2 1'), \
           ('library_management_metadata_snapshots', 'idx_management_metadata_provider_kind_expiry', '50000 50000 50000 1 1'), \
           ('media_imported_listens', 'idx_media_imported_listens_user_artist', '100000 50000 10 1'); \
         ANALYZE sqlite_schema;",
    )
    .expect("skewed 100k stat1 loads");

    check_all("with 100k skewed sqlite_stat1");
}

/// Migration `0245_overhaul_indexes.sql` plan guards: every rewritten hot
/// statement and every statement covered by the 11 new indexes or 4 `_lower`
/// twins keeps its exact indexed plan across all three `sqlite_stat1` states:
/// 1. `NO_STAT1` (fresh install before `ANALYZE`),
/// 2. `STAT1_TRANSITIONAL` (pre-0245 indexes have 100k stats; new 0245 indexes do not yet),
/// 3. `STAT1_FULL` (100k skewed stats across both old and new indexes).
#[test]
fn overhaul_0245_indexes_and_plans_in_all_stat1_modes() {
    assert!(
        IDENTIFY_FINISHED_JOB_READS.is_empty(),
        "IDENTIFY_FINISHED_JOB_READS must stay empty, found: {IDENTIFY_FINISHED_JOB_READS:?}"
    );

    let dir = crate::common::ScratchDir::new("overhaul-0245-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");

    let mut statements: BTreeMap<&str, String> = BTreeMap::new();
    let mut families: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                match declared {
                    Declared::Statement(one) => {
                        statements.insert(one.name(), one.text().to_owned());
                    }
                    Declared::Family(family) => {
                        families.insert(family.name(), family.combinations().unwrap_or_default());
                    }
                    Declared::Fragment(_) | Declared::Row(_) => {}
                }
            }
        }
    }

    let plan_of = |conn: &rusqlite::Connection, sql_text: &str| -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql_text}"))
            .expect("statement prepares");
        let mut rows = stmt.raw_query();
        let mut details = Vec::new();
        while let Some(row) = rows.next().expect("plan row reads") {
            details.push(row.get::<_, String>(3).expect("plan detail reads"));
        }
        details
    };

    let table_col_reads = |conn: &rusqlite::Connection, sql_text: &str| -> usize {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN {sql_text}"))
            .expect("statement prepares");
        let mut rows = stmt.raw_query();
        let mut count = 0usize;
        while let Some(row) = rows.next().expect("bytecode row reads") {
            let op: String = row.get(1).expect("opcode reads");
            let p1: i64 = row.get(2).expect("p1 reads");
            if op == "Column" && p1 == 0 {
                count += 1;
            }
        }
        count
    };

    let check_all = |phase: &str| {
        // 1. Lowered release_group_mbid lookups on download_tasks.
        for name in [
            "droppedneedle_acquire::downloads::sql::LIVE_IN_GROUP",
            "droppedneedle_acquire::downloads::sql::PURGE_ALBUM_TASK_IDS",
            "droppedneedle_acquire::downloads::sql::ALBUM_REJECTED_COPIES",
            "droppedneedle_acquire::downloads::sql::ALBUM_WRONG_ALBUM_COPIES",
            "droppedneedle_acquire::downloads::sql::ASK_LANDED_SHORT",
        ] {
            let plan = plan_of(&app, statements.get(name).expect(name));
            assert!(
                plan.iter()
                    .any(|d| d.contains("idx_download_tasks_rgmbid_lower (<expr>=?)")),
                "{phase}: {name} must seek idx_download_tasks_rgmbid_lower: {plan:?}"
            );
            assert!(
                plan.iter()
                    .all(|d| !d.starts_with("SCAN ") || d == "SCAN CONSTANT ROW"),
                "{phase}: {name} must not scan: {plan:?}"
            );
        }

        // 2. Partial/covering download_tasks scans (LANDED_ALBUMS, RETRYABLE,
        //    NEWEST_UNSETTLED, SHOWN_SETTLED_TASK_IDS, UPGRADE_HISTORY, NEWEST_UPGRADE).
        let landed_sql = statements
            .get("droppedneedle_acquire::downloads::sql::LANDED_ALBUMS")
            .expect("LANDED_ALBUMS");
        let landed = plan_of(&app, landed_sql);
        assert!(
            landed
                .iter()
                .any(|d| d
                    .contains("SCAN download_tasks USING INDEX idx_download_tasks_landed_recent")),
            "{phase}: LANDED_ALBUMS must use idx_download_tasks_landed_recent: {landed:?}"
        );
        assert!(
            landed.iter().all(|d| !d.contains("TEMP B-TREE")),
            "{phase}: LANDED_ALBUMS must not use temp B-tree: {landed:?}"
        );
        assert_eq!(
            table_col_reads(&app, landed_sql),
            0,
            "{phase}: LANDED_ALBUMS must execute with 0 table column reads"
        );

        let retryable = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::downloads::sql::RETRYABLE")
                .expect("RETRYABLE"),
        );
        assert!(
            retryable
                .iter()
                .any(|d| d.contains("idx_download_tasks_unsettled_shown")),
            "{phase}: RETRYABLE must use idx_download_tasks_unsettled_shown: {retryable:?}"
        );
        assert!(
            retryable
                .iter()
                .any(|d| d.contains("idx_download_tasks_ask")),
            "{phase}: RETRYABLE must seek n via idx_download_tasks_ask: {retryable:?}"
        );
        assert!(
            retryable.iter().all(|d| !d.contains("TEMP B-TREE")),
            "{phase}: RETRYABLE must not use temp B-tree: {retryable:?}"
        );

        let newest_unsettled = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::downloads::sql::NEWEST_UNSETTLED")
                .expect("NEWEST_UNSETTLED"),
        );
        assert!(
            newest_unsettled
                .iter()
                .any(|d| d.contains("idx_download_tasks_unsettled_shown")),
            "{phase}: NEWEST_UNSETTLED must use idx_download_tasks_unsettled_shown: {newest_unsettled:?}"
        );
        assert!(
            newest_unsettled
                .iter()
                .any(|d| d.contains("idx_download_tasks_ask")),
            "{phase}: NEWEST_UNSETTLED must seek n via idx_download_tasks_ask: {newest_unsettled:?}"
        );

        let shown_settled_sql = statements
            .get("droppedneedle_acquire::downloads::sql::SHOWN_SETTLED_TASK_IDS")
            .expect("SHOWN_SETTLED_TASK_IDS");
        let shown_settled = plan_of(&app, shown_settled_sql);
        assert!(
            shown_settled.iter().any(|d| {
                d.contains("SCAN download_tasks USING INDEX idx_download_tasks_shown_settled")
            }),
            "{phase}: SHOWN_SETTLED_TASK_IDS must use idx_download_tasks_shown_settled: {shown_settled:?}"
        );
        assert!(
            shown_settled.iter().all(|d| !d.contains("TEMP B-TREE")),
            "{phase}: SHOWN_SETTLED_TASK_IDS must not use temp B-tree: {shown_settled:?}"
        );
        assert_eq!(
            table_col_reads(&app, shown_settled_sql),
            0,
            "{phase}: SHOWN_SETTLED_TASK_IDS must execute with 0 table column reads via trailing id"
        );

        let upgrade_history = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::flows::sql::UPGRADE_HISTORY")
                .expect("UPGRADE_HISTORY"),
        );
        assert!(
            upgrade_history
                .iter()
                .any(|d| d.contains("idx_download_tasks_upgrade_created")),
            "{phase}: UPGRADE_HISTORY must use idx_download_tasks_upgrade_created: {upgrade_history:?}"
        );

        let newest_upgrade = plan_of(
            &app,
            statements
                .get("droppedneedle_acquire::flows::sql::NEWEST_UPGRADE")
                .expect("NEWEST_UPGRADE"),
        );
        assert!(
            newest_upgrade.iter().any(|d| d.contains(
                "SEARCH download_tasks USING COVERING INDEX idx_download_tasks_upgrade_created"
            )),
            "{phase}: NEWEST_UPGRADE must seek covering idx_download_tasks_upgrade_created: {newest_upgrade:?}"
        );
        assert!(
            newest_upgrade.iter().all(|d| !d.contains("TEMP B-TREE")),
            "{phase}: NEWEST_UPGRADE must not use temp B-tree: {newest_upgrade:?}"
        );

        // 3. Radio & Daily Mix embedded artist / album MBID lookups.
        for family_name in [
            "droppedneedle_catalog::discover::radio::sql::RADIO_TRACKS_BY_ARTISTS",
            "droppedneedle_catalog::discover::sql::MIX_ARTIST_TRACKS",
        ] {
            for (label, text) in families.get(family_name).expect(family_name) {
                let plan = plan_of(&app, text);
                assert!(
                    plan.iter()
                        .any(|d| d.contains("idx_local_tracks_embedded_artist_lower (<expr>=?)")),
                    "{phase}: {family_name} [{label}] must seek idx_local_tracks_embedded_artist_lower: {plan:?}"
                );
                assert!(
                    plan.iter().any(|d| {
                        d.contains("idx_local_tracks_embedded_album_artist_lower (<expr>=?)")
                    }),
                    "{phase}: {family_name} [{label}] must seek idx_local_tracks_embedded_album_artist_lower: {plan:?}"
                );
                assert!(
                    plan.iter()
                        .all(|d| !d.contains("SCAN t") && !d.contains("(availability=?)")),
                    "{phase}: {family_name} [{label}] must not walk local_tracks: {plan:?}"
                );
            }
        }

        for (label, text) in families
            .get("droppedneedle_catalog::discover::radio::sql::RADIO_TRACKS_OF_ALBUMS")
            .expect("RADIO_TRACKS_OF_ALBUMS")
        {
            let plan = plan_of(&app, text);
            assert!(
                plan.iter()
                    .any(|d| d.contains("idx_local_album_identity_rg_lower (<expr>=?)")),
                "{phase}: RADIO_TRACKS_OF_ALBUMS [{label}] must seek idx_local_album_identity_rg_lower: {plan:?}"
            );
            assert!(
                plan.iter()
                    .any(|d| d.contains("idx_local_tracks_release_group_lower (<expr>=?)")),
                "{phase}: RADIO_TRACKS_OF_ALBUMS [{label}] must seek idx_local_tracks_release_group_lower: {plan:?}"
            );
            assert!(
                plan.iter()
                    .all(|d| !d.contains("SCAN t") && !d.contains("(availability=?)")),
                "{phase}: RADIO_TRACKS_OF_ALBUMS [{label}] must not walk local_tracks: {plan:?}"
            );
        }

        // 4. Finished identify jobs cursor.
        let newest_id_sql = statements
            .get("droppedneedle_library::repairs::sql::NEWEST_IDENTIFIED")
            .expect("NEWEST_IDENTIFIED");
        let newest_id = plan_of(&app, newest_id_sql);
        assert!(
            newest_id.iter().any(|d| {
                d.contains("SEARCH library_identify_jobs USING INDEX idx_identify_jobs_finished_updated (updated_at>?)")
            }),
            "{phase}: NEWEST_IDENTIFIED must seek idx_identify_jobs_finished_updated: {newest_id:?}"
        );
        assert!(
            newest_id.iter().all(|d| !d.contains("TEMP B-TREE")),
            "{phase}: NEWEST_IDENTIFIED must not use temp B-tree: {newest_id:?}"
        );
        assert_eq!(
            table_col_reads(&app, newest_id_sql),
            0,
            "{phase}: NEWEST_IDENTIFIED must execute with 0 table column reads"
        );

        let id_after = plan_of(
            &app,
            statements
                .get("droppedneedle_library::repairs::sql::IDENTIFIED_AFTER")
                .expect("IDENTIFIED_AFTER"),
        );
        assert!(
            id_after
                .iter()
                .any(|d| { d.contains("SEARCH j USING INDEX idx_identify_jobs_finished_updated") }),
            "{phase}: IDENTIFIED_AFTER must seek idx_identify_jobs_finished_updated: {id_after:?}"
        );
        assert!(
            id_after.iter().all(|d| !d.contains("TEMP B-TREE")),
            "{phase}: IDENTIFIED_AFTER must not use temp B-tree: {id_after:?}"
        );

        // 5. Publish import-source range, publish-ops retention, playlist local cover clear.
        let placed_sql = statements
            .get("droppedneedle_library::publish::sql::STAGING_PLACED_SOURCES")
            .expect("STAGING_PLACED_SOURCES");
        let placed = plan_of(&app, placed_sql);
        assert!(
            placed.iter().any(|d| {
                d.contains("SEARCH library_publish_journal USING INDEX idx_library_publish_journal_import_source (source_rel>? AND source_rel<?)")
            }),
            "{phase}: STAGING_PLACED_SOURCES must seek idx_library_publish_journal_import_source: {placed:?}"
        );
        assert_eq!(
            table_col_reads(&app, placed_sql),
            0,
            "{phase}: STAGING_PLACED_SOURCES must execute with 0 table column reads"
        );

        let ops_prune = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sql::PUBLISH_OPERATIONS_CANDIDATES")
                .expect("PUBLISH_OPERATIONS_CANDIDATES"),
        );
        assert!(
            ops_prune.iter().any(|d| {
                d.contains("SEARCH o USING COVERING INDEX idx_library_publish_operations_created (created_at<?)")
                    || d.contains("SEARCH o USING INDEX idx_library_publish_operations_created (created_at<?)")
            }),
            "{phase}: PUBLISH_OPERATIONS_CANDIDATES must seek idx_library_publish_operations_created: {ops_prune:?}"
        );

        let journal_prune = plan_of(
            &app,
            statements
                .get("droppedneedle_library::sql::PUBLISH_JOURNAL_CANDIDATES")
                .expect("PUBLISH_JOURNAL_CANDIDATES"),
        );
        assert!(
            journal_prune
                .iter()
                .any(|d| { d.contains("idx_library_publish_operations_created (created_at<?)") }),
            "{phase}: PUBLISH_JOURNAL_CANDIDATES must drive from idx_library_publish_operations_created: {journal_prune:?}"
        );
        assert!(
            journal_prune
                .iter()
                .any(|d| d.contains("idx_library_publish_journal_bundle (bundle_id=?)")),
            "{phase}: PUBLISH_JOURNAL_CANDIDATES must join j via idx_library_publish_journal_bundle: {journal_prune:?}"
        );

        let clear_covers = plan_of(
            &app,
            statements
                .get("droppedneedle_library::removal::sql::CLEAR_PLAYLIST_ALBUM_COVERS")
                .expect("CLEAR_PLAYLIST_ALBUM_COVERS"),
        );
        assert!(
            clear_covers.iter().any(|d| {
                d.contains("SEARCH t USING COVERING INDEX idx_catalog_playlist_tracks_local_cover (cover_url>? AND cover_url<?)")
            }),
            "{phase}: CLEAR_PLAYLIST_ALBUM_COVERS must seek covering idx_catalog_playlist_tracks_local_cover: {clear_covers:?}"
        );
        assert!(
            clear_covers.iter().any(|d| {
                d.contains("SEARCH catalog_playlist_tracks USING INTEGER PRIMARY KEY (rowid=?)")
            }),
            "{phase}: CLEAR_PLAYLIST_ALBUM_COVERS must update by rowid PK: {clear_covers:?}"
        );
        assert!(
            clear_covers.iter().all(|d| !d.contains("TEMP B-TREE")),
            "{phase}: CLEAR_PLAYLIST_ALBUM_COVERS must not use temp B-tree: {clear_covers:?}"
        );

        // 6. Dropped raw-MBID indexes -> active _lower twins.
        let by_rec = plan_of(
            &app,
            statements
                .get("droppedneedle_library::repairs::sql::BY_RECORDING")
                .expect("BY_RECORDING"),
        );
        assert!(
            by_rec
                .iter()
                .any(|d| d.contains("idx_local_track_identity_recording_lower (<expr>=?)")),
            "{phase}: BY_RECORDING must seek idx_local_track_identity_recording_lower: {by_rec:?}"
        );
        assert!(
            by_rec
                .iter()
                .any(|d| d.contains("idx_local_tracks_recording_lower (<expr>=?)")),
            "{phase}: BY_RECORDING must seek idx_local_tracks_recording_lower: {by_rec:?}"
        );

        let moved_rec = plan_of(
            &app,
            statements
                .get("droppedneedle_library::scan::sql::FIND_MOVED_BY_RECORDING")
                .expect("FIND_MOVED_BY_RECORDING"),
        );
        assert!(
            moved_rec
                .iter()
                .any(|d| d.contains("idx_local_tracks_recording_lower (<expr>=?)")),
            "{phase}: FIND_MOVED_BY_RECORDING must seek idx_local_tracks_recording_lower: {moved_rec:?}"
        );

        let art_group = plan_of(
            &app,
            statements
                .get("droppedneedle_catalog::artwork::sql::ART_OF_GROUP")
                .expect("ART_OF_GROUP"),
        );
        assert!(
            art_group
                .iter()
                .any(|d| d.contains("idx_local_album_identity_rg_lower (<expr>=?)")),
            "{phase}: ART_OF_GROUP must seek idx_local_album_identity_rg_lower: {art_group:?}"
        );

        let art_release = plan_of(
            &app,
            statements
                .get("droppedneedle_catalog::artwork::sql::ART_OF_RELEASE")
                .expect("ART_OF_RELEASE"),
        );
        assert!(
            art_release
                .iter()
                .any(|d| d.contains("idx_local_album_identity_release_lower (<expr>=?)")),
            "{phase}: ART_OF_RELEASE must seek idx_local_album_identity_release_lower: {art_release:?}"
        );

        for (label, text) in families
            .get("droppedneedle_catalog::local::sql::GROUP_ART_IN")
            .expect("GROUP_ART_IN")
        {
            let plan = plan_of(&app, text);
            assert!(
                plan.iter()
                    .any(|d| d.contains("idx_local_album_identity_rg_lower (<expr>=?)")),
                "{phase}: GROUP_ART_IN [{label}] must seek idx_local_album_identity_rg_lower: {plan:?}"
            );
            assert!(
                plan.iter().all(|d| !d.contains("SCAN ae")),
                "{phase}: GROUP_ART_IN [{label}] must not scan ae: {plan:?}"
            );
        }
    };

    // Mode 1: NO_STAT1 (fresh install, no sqlite_stat1 rows).
    check_all("NO_STAT1");

    // Mode 2: STAT1_TRANSITIONAL (pre-0245 indexes have 100k stats; new 0245
    // indexes do not have sqlite_stat1 entries yet).
    app.execute_batch(
        "ANALYZE; \
         DELETE FROM sqlite_stat1; \
         INSERT INTO sqlite_stat1 VALUES \
           ('download_tasks', 'sqlite_autoindex_download_tasks_1', '50000 1'), \
           ('download_tasks', 'idx_download_tasks_status_created', '50000 12500 1'), \
           ('download_tasks', 'idx_download_tasks_status', '50000 12500'), \
           ('download_tasks', 'idx_download_tasks_rgmbid', '50000 2'), \
           ('download_tasks', 'idx_download_tasks_shown', '120 1'), \
           ('download_tasks', 'idx_download_tasks_ask', '50000 25000 25000 2 2 1'), \
           ('download_tasks', 'idx_download_activity_owner_status', '50000 25000 6250'), \
           ('download_import_decisions', 'idx_download_import_decisions_task', '60000 2'), \
           ('download_attempts', 'sqlite_autoindex_download_attempts_1', '60000 1'), \
           ('local_tracks', 'sqlite_autoindex_local_tracks_1', '100000 1'), \
           ('local_tracks', 'idx_local_tracks_availability', '100000 95000 50000 1'), \
           ('local_tracks', 'idx_local_tracks_recent', '100000 95000 1 1'), \
           ('local_tracks', 'idx_local_tracks_album_order_folded', '100000 95000 10 1'), \
           ('local_tracks', 'idx_local_tracks_id_availability_album', '100000 1 1 1'), \
           ('local_tracks', 'idx_local_tracks_album_availability', '100000 10 10'), \
           ('local_tracks', 'idx_local_tracks_recording_lower', '80000 1'), \
           ('local_tracks', 'idx_local_tracks_release_group_lower', '80000 10'), \
           ('local_track_external_identities', 'idx_local_track_identity_recording_lower', '80000 1'), \
           ('local_albums', 'sqlite_autoindex_local_albums_1', '10000 1'), \
           ('local_albums', 'idx_local_albums_artist_id', '10000 5'), \
           ('local_album_external_identities', 'idx_local_album_identity_rg_lower', '10000 1'), \
           ('local_album_external_identities', 'idx_local_album_identity_release_lower', '10000 1'), \
           ('local_album_artwork', 'sqlite_autoindex_local_album_artwork_1', '10000 1'), \
           ('local_track_artists', 'idx_local_track_artists_reverse', '100000 50 1'), \
           ('local_artist_external_identities', 'sqlite_autoindex_local_artist_external_identities_2', '3000 3000 1'), \
           ('local_artist_external_identities', 'idx_local_artist_identity_provider_lower', '3000 1'), \
           ('library_identify_jobs', 'sqlite_autoindex_library_identify_jobs_1', '20000 1'), \
           ('library_identify_jobs', 'idx_identify_jobs_claim', '20000 6667 6667 1 1'), \
           ('library_publish_journal', 'sqlite_autoindex_library_publish_journal_1', '100000 1'), \
           ('library_publish_journal', 'idx_library_publish_journal_state', '100000 50000'), \
           ('library_publish_journal', 'idx_library_publish_journal_bundle', '100000 10'), \
           ('library_publish_operations', 'sqlite_autoindex_library_publish_operations_1', '20000 1'), \
           ('catalog_playlist_tracks', 'idx_catalog_playlist_tracks_playlist_position', '15000 50 1'); \
         ANALYZE sqlite_schema;",
    )
    .expect("transitional stat1 loads");
    check_all("STAT1_TRANSITIONAL");

    // Mode 3: STAT1_FULL (100k skewed stats across both pre-0245 and new 0245 indexes).
    app.execute_batch(
        "INSERT INTO sqlite_stat1 VALUES \
           ('download_tasks', 'idx_download_tasks_rgmbid_lower', '50000 2'), \
           ('download_tasks', 'idx_download_tasks_landed_recent', '40000 1 1 1'), \
           ('download_tasks', 'idx_download_tasks_unsettled_shown', '50 1 1 1 1'), \
           ('download_tasks', 'idx_download_tasks_shown_settled', '120 60 20 1'), \
           ('download_tasks', 'idx_download_tasks_upgrade_created', '2000 1'), \
           ('local_tracks', 'idx_local_tracks_embedded_artist_lower', '80000 25'), \
           ('local_tracks', 'idx_local_tracks_embedded_album_artist_lower', '80000 25'), \
           ('library_identify_jobs', 'idx_identify_jobs_finished_updated', '20000 1 1'), \
           ('library_publish_journal', 'idx_library_publish_journal_import_source', '50000 1 1'), \
           ('library_publish_operations', 'idx_library_publish_operations_created', '20000 1'), \
           ('catalog_playlist_tracks', 'idx_catalog_playlist_tracks_local_cover', '500 2'); \
         ANALYZE sqlite_schema;",
    )
    .expect("full stat1 loads");
    check_all("STAT1_FULL");
}

#[test]
fn audio_health_and_mastering_query_plans_stay_indexed_with_and_without_stat1() {
    let dir = crate::common::ScratchDir::new("audio-health-0247-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template copy opens");

    let mut statements: BTreeMap<&str, String> = BTreeMap::new();
    let mut families: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                match declared {
                    Declared::Statement(one) => {
                        statements.insert(one.name(), one.text().to_owned());
                    }
                    Declared::Family(family) => {
                        families.insert(family.name(), family.combinations().unwrap_or_default());
                    }
                    Declared::Fragment(_) | Declared::Row(_) => {}
                }
            }
        }
    }

    let plan_of = |conn: &rusqlite::Connection, sql_text: &str| -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql_text}"))
            .expect("statement prepares");
        let mut rows = stmt.raw_query();
        let mut details = Vec::new();
        while let Some(row) = rows.next().expect("plan row reads") {
            details.push(row.get::<_, String>(3).expect("plan detail reads"));
        }
        details
    };

    let check_all = |phase: &str| {
        for (name, expected_idx) in [
            (
                "droppedneedle_library::audio_health::sql::MEASURED_V3",
                "USING COVERING INDEX idx_loudness_version_outcome",
            ),
            (
                "droppedneedle_library::audio_health::sql::COUNT_CORRUPT_MD5",
                "idx_loudness_issues_corrupt_md5",
            ),
            (
                "droppedneedle_library::audio_health::sql::COUNT_UNMEASURABLE",
                "idx_loudness_issues_unmeasurable",
            ),
            (
                "droppedneedle_library::audio_health::sql::COUNT_SUSPECT_TRANSCODE",
                "idx_loudness_issues_transcode",
            ),
            (
                "droppedneedle_library::audio_health::sql::COUNT_PADDED_BIT_DEPTH",
                "idx_loudness_issues_padded",
            ),
            (
                "droppedneedle_library::audio_health::sql::COUNT_PLAYBACK_FAILED",
                "idx_media_playback_events_failed_track",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_CORRUPT_MD5_FIRST",
                "idx_loudness_issues_corrupt_md5",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_CORRUPT_MD5_CURSOR",
                "idx_loudness_issues_corrupt_md5",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_UNMEASURABLE_FIRST",
                "idx_loudness_issues_unmeasurable",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_UNMEASURABLE_CURSOR",
                "idx_loudness_issues_unmeasurable",
            ),
            (
                "droppedneedle_library::loudness::sql::UNMEASURABLE_IDS_BATCH",
                "idx_loudness_issues_unmeasurable",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_SUSPECT_TRANSCODE_FIRST",
                "idx_loudness_issues_transcode",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_SUSPECT_TRANSCODE_CURSOR",
                "idx_loudness_issues_transcode",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_SUSPECT_TRANSCODE_ALL_FIRST",
                "idx_loudness_issues_transcode",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_SUSPECT_TRANSCODE_ALL_CURSOR",
                "idx_loudness_issues_transcode",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_PADDED_BIT_DEPTH_FIRST",
                "idx_loudness_issues_padded",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_PADDED_BIT_DEPTH_CURSOR",
                "idx_loudness_issues_padded",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_PADDED_BIT_DEPTH_ALL_FIRST",
                "idx_loudness_issues_padded",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_PADDED_BIT_DEPTH_ALL_CURSOR",
                "idx_loudness_issues_padded",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_PLAYBACK_FAILED_FIRST",
                "idx_media_playback_events_failed_track",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_PLAYBACK_FAILED_CURSOR",
                "idx_media_playback_events_failed_track",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_PLAYBACK_FAILED_ALL_FIRST",
                "idx_media_playback_events_failed_track",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_PLAYBACK_FAILED_ALL_CURSOR",
                "idx_media_playback_events_failed_track",
            ),
            (
                "droppedneedle_library::audio_health::sql::COUNT_UPSAMPLED_HIRES",
                "idx_loudness_issues_upsampled",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_UPSAMPLED_HIRES_FIRST",
                "idx_loudness_issues_upsampled",
            ),
            (
                "droppedneedle_library::audio_health::sql::LIST_UPSAMPLED_HIRES_CURSOR",
                "idx_loudness_issues_upsampled",
            ),
            (
                "droppedneedle_library::audio_health::sql::COUNT_PLAYBACK_FAILED_ATTENTION",
                "idx_media_playback_events_failed_track",
            ),
            (
                "droppedneedle_library::loudness::sql::DUE_UPGRADE",
                "idx_loudness_version_outcome",
            ),
        ] {
            let text = statements
                .get(name)
                .unwrap_or_else(|| panic!("missing statement {name}"));
            let plan = plan_of(&app, text);
            assert!(
                plan.iter().any(|d| d.contains(expected_idx)),
                "[{phase}] {name} must use {expected_idx}: {plan:?}"
            );
            assert!(
                plan.iter().all(|d| {
                    let raw_scan =
                        d.contains("SCAN local_tracks") || d.contains("SCAN local_albums");
                    !raw_scan || d.contains("USING COVERING INDEX")
                }),
                "[{phase}] {name} must not table-scan local_tracks or local_albums: {plan:?}"
            );
            if !name.contains("PLAYBACK_FAILED") {
                assert!(
                    plan.iter().all(|d| !d.contains("TEMP B-TREE")),
                    "[{phase}] {name} must not use a TEMP B-TREE: {plan:?}"
                );
            }
        }

        // Mastering Smart Playlist covering-index seed probes (0248 indexes).
        let seed_probes = families
            .get("droppedneedle_catalog::local::rules::sql::TRACK_SEED_PROBE")
            .expect("TRACK_SEED_PROBE family registered");
        for (variant, expected_idx) in [
            ("DynamicRange", "idx_loudness_dr"),
            ("LoudnessRange", "idx_loudness_lra"),
            ("TruePeak", "idx_loudness_true_peak"),
            ("Plr", "idx_loudness_plr"),
            ("CorruptMd5", "idx_loudness_issues_corrupt_md5"),
            ("SuspectTranscode", "idx_loudness_issues_transcode"),
            ("PaddedBitDepth", "idx_loudness_issues_padded"),
        ] {
            let text = seed_probes
                .iter()
                .find_map(|(label, sql_text)| label.contains(variant).then_some(sql_text.as_str()))
                .unwrap_or_else(|| {
                    let labels: Vec<&str> = seed_probes.iter().map(|(l, _)| l.as_str()).collect();
                    panic!("missing TRACK_SEED_PROBE variant {variant} in {labels:?}")
                });
            let plan = plan_of(&app, text);
            assert!(
                plan.iter()
                    .any(|d| d.contains(&format!("USING COVERING INDEX {expected_idx}"))),
                "[{phase}] TRACK_SEED_PROBE::{variant} must use USING COVERING INDEX {expected_idx}: {plan:?}"
            );
            assert!(
                plan.iter().all(|d| {
                    let raw_scan =
                        d.contains("SCAN library_loudness_measurements") || d.contains("SCAN lm");
                    !raw_scan || d.contains("USING COVERING INDEX") || d.contains("USING INDEX")
                }),
                "[{phase}] TRACK_SEED_PROBE::{variant} must not table-scan loudness: {plan:?}"
            );
        }

        // Catalog & duplicates hydration joins library_loudness_measurements by PK.
        for name in [
            "droppedneedle_catalog::local::sql::ALBUM_BY_ID",
            "droppedneedle_catalog::local::sql::TRACK_BY_ID",
            "droppedneedle_catalog::local::sql::ALBUM_TRACKS",
            "droppedneedle_library::duplicates::sql::DUPLICATE_ALBUMS",
            "droppedneedle_library::duplicates::sql::REPEATED_RECORDINGS",
        ] {
            let text = statements
                .get(name)
                .unwrap_or_else(|| panic!("missing statement {name}"));
            let plan = plan_of(&app, text);
            assert!(
                plan.iter()
                    .all(|d| !d.contains("SCAN lm")
                        && !d.contains("SCAN library_loudness_measurements")),
                "[{phase}] {name} must seek library_loudness_measurements by PK: {plan:?}"
            );
        }

        // Audio Health replacement overlay and post-page enrichment stay
        // indexed with zero table scans and zero TEMP B-TREE.
        let overlay = statements
            .get("droppedneedle_acquire::downloads::sql::ACTIVE_TASKS_OVERLAY")
            .unwrap_or_else(|| panic!("missing statement ACTIVE_TASKS_OVERLAY"));
        let plan = plan_of(&app, overlay);
        assert!(
            plan.iter()
                .any(|d| d.contains("USING INDEX idx_download_tasks_status")),
            "[{phase}] ACTIVE_TASKS_OVERLAY must use idx_download_tasks_status: {plan:?}"
        );
        assert!(
            plan.iter()
                .all(|d| !d.starts_with("SCAN ") && !d.contains("TEMP B-TREE")),
            "[{phase}] ACTIVE_TASKS_OVERLAY must not scan or sort: {plan:?}"
        );
        for (family_name, expected_idx) in [
            (
                "droppedneedle_library::audio_health::sql::ALBUM_IDENTITIES_BY_IDS",
                "sqlite_autoindex_local_album_external_identities_1",
            ),
            (
                "droppedneedle_library::audio_health::sql::TRACK_REPLACE_META_BY_IDS",
                "sqlite_autoindex_local_tracks_1",
            ),
            (
                "droppedneedle_library::audio_health::sql::ALBUM_IDS_BY_GROUPS",
                "idx_local_album_identity_rg_lower",
            ),
        ] {
            let combos = families
                .get(family_name)
                .unwrap_or_else(|| panic!("missing family {family_name}"));
            for (label, text) in combos {
                let plan = plan_of(&app, text);
                assert!(
                    plan.iter().any(|d| d.contains(expected_idx)),
                    "[{phase}] {family_name} {label} must use {expected_idx}: {plan:?}"
                );
                assert!(
                    plan.iter()
                        .all(|d| !d.starts_with("SCAN ") && !d.contains("TEMP B-TREE")),
                    "[{phase}] {family_name} {label} must not scan or sort: {plan:?}"
                );
            }
        }
    };

    check_all("NO_STAT1");

    app.execute_batch(
        "ANALYZE; \
         DELETE FROM sqlite_stat1; \
         INSERT INTO sqlite_stat1 VALUES \
           ('local_tracks', 'sqlite_autoindex_local_tracks_1', '100000 1'), \
           ('local_tracks', 'idx_local_tracks_album_availability', '100000 10 10'), \
           ('local_tracks', 'idx_local_tracks_non_indexed', '15 1'), \
           ('local_albums', 'sqlite_autoindex_local_albums_1', '10000 1'), \
           ('library_loudness_measurements', 'sqlite_autoindex_library_loudness_measurements_1', '100000 1'), \
           ('library_loudness_measurements', 'idx_loudness_version_outcome', '100000 50000 50000'), \
           ('library_loudness_measurements', 'idx_loudness_issues_corrupt_md5', '25 1 1 1'), \
           ('library_loudness_measurements', 'idx_loudness_issues_unmeasurable', '40 1 1 1'), \
           ('library_loudness_measurements', 'idx_loudness_issues_transcode', '150 1 1 1'), \
           ('library_loudness_measurements', 'idx_loudness_issues_padded', '300 1 1 1'), \
           ('library_loudness_measurements', 'idx_loudness_issues_upsampled', '500 1 1 1'), \
           ('library_loudness_measurements', 'idx_loudness_dr', '100000 1000 1 1 1 1'), \
           ('library_loudness_measurements', 'idx_loudness_lra', '100000 1000 1 1 1 1'), \
           ('library_loudness_measurements', 'idx_loudness_true_peak', '100000 1000 1 1 1 1'), \
           ('library_loudness_measurements', 'idx_loudness_plr', '100000 1000 1 1 1 1'), \
           ('media_playback_events', 'idx_media_playback_events_failed_track', '120 3 1'), \
           ('media_playback_events', 'idx_media_playback_events_finished_track', '500000 5 1'); \
         ANALYZE sqlite_schema;",
    )
    .expect("100k stat1 loads");
    check_all("STAT1_100K");
}

/// Loose import-folder cursor (`FOLDER_NEXT_PROCESSING`) and batched owned-album
/// lookups (`OWNED_ALBUMS_BY_RELEASES`, `OWNED_ALBUMS_BY_RECORDINGS`) stay
/// indexed with zero table scans on `drop_import_items`,
/// `local_album_external_identities`, `library_track_recordings`,
/// `local_tracks`, and `local_albums`, both before `ANALYZE` and under 100k
/// `sqlite_stat1`.
#[test]
fn loose_import_and_owned_album_queries_use_indexes_with_and_without_sqlite_stat1() {
    let dir = crate::common::ScratchDir::new("loose-import-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template opens");

    let plan_of = |conn: &rusqlite::Connection, sql_text: &str| -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql_text}"))
            .expect("statement prepares");
        let mut rows = stmt.raw_query();
        let mut details = Vec::new();
        while let Some(row) = rows.next().expect("plan row reads") {
            details.push(row.get::<_, String>(3).expect("plan detail reads"));
        }
        details
    };

    let check = |phase: &str| {
        let next_plan = plan_of(
            &app,
            droppedneedle_acquire::drop_import::store::folder_next_processing_sql(),
        );
        assert!(
            next_plan
                .iter()
                .any(|d| d.contains("USING INDEX idx_drop_import_items_job")),
            "[{phase}] FOLDER_NEXT_PROCESSING must use idx_drop_import_items_job: {next_plan:?}"
        );
        assert!(
            next_plan
                .iter()
                .all(|d| !d.contains("SCAN drop_import_items") && !d.contains("SCAN i")),
            "[{phase}] FOLDER_NEXT_PROCESSING must not table-scan drop_import_items: {next_plan:?}"
        );

        let by_rel_plan = plan_of(
            &app,
            droppedneedle_library::identity::reads::owned_albums_by_releases_sql(),
        );
        assert!(
            by_rel_plan
                .iter()
                .any(|d| d.contains("USING INDEX idx_local_album_identity_release_lower")),
            "[{phase}] OWNED_ALBUMS_BY_RELEASES must use idx_local_album_identity_release_lower: {by_rel_plan:?}"
        );
        assert!(
            by_rel_plan
                .iter()
                .any(|d| d.contains("SEARCH a USING INDEX sqlite_autoindex_local_albums_1")),
            "[{phase}] OWNED_ALBUMS_BY_RELEASES must seek local_albums by PK: {by_rel_plan:?}"
        );
        assert!(
            by_rel_plan.iter().all(|d| !d.contains("SCAN ai")
                && !d.contains("SCAN a ")
                && !d.contains("SCAN local_albums")
                && !d.contains("SCAN local_album_external_identities")),
            "[{phase}] OWNED_ALBUMS_BY_RELEASES must not table-scan: {by_rel_plan:?}"
        );

        let by_rec_plan = plan_of(
            &app,
            droppedneedle_library::identity::reads::owned_albums_by_recordings_sql(),
        );
        assert!(
            by_rec_plan
                .iter()
                .any(|d| d.contains("idx_library_track_recordings_recording")),
            "[{phase}] OWNED_ALBUMS_BY_RECORDINGS must use idx_library_track_recordings_recording: {by_rec_plan:?}"
        );
        assert!(
            by_rec_plan
                .iter()
                .any(|d| d.contains("SEARCH t USING INDEX sqlite_autoindex_local_tracks_1")),
            "[{phase}] OWNED_ALBUMS_BY_RECORDINGS must seek local_tracks by PK: {by_rec_plan:?}"
        );
        assert!(
            by_rec_plan
                .iter()
                .any(|d| d.contains("SEARCH a USING INDEX sqlite_autoindex_local_albums_1")),
            "[{phase}] OWNED_ALBUMS_BY_RECORDINGS must seek local_albums by PK: {by_rec_plan:?}"
        );
        assert!(
            by_rec_plan.iter().all(|d| !d.contains("SCAN tr")
                && !d.contains("SCAN t ")
                && !d.contains("SCAN a ")
                && !d.contains("SCAN ai")
                && !d.contains("SCAN local_tracks")
                && !d.contains("SCAN local_albums")),
            "[{phase}] OWNED_ALBUMS_BY_RECORDINGS must not table-scan: {by_rec_plan:?}"
        );
    };

    check("NO_STAT1");

    app.execute_batch(
        "ANALYZE; \
         DELETE FROM sqlite_stat1; \
         INSERT INTO sqlite_stat1 VALUES \
           ('drop_import_jobs', 'sqlite_autoindex_drop_import_jobs_1', '500 1'), \
           ('drop_import_items', 'idx_drop_import_items_job', '50000 100'), \
           ('local_tracks', 'sqlite_autoindex_local_tracks_1', '100000 1'), \
           ('local_albums', 'sqlite_autoindex_local_albums_1', '10000 1'), \
           ('local_album_external_identities', 'sqlite_autoindex_local_album_external_identities_1', '10000 1 1'), \
           ('local_album_external_identities', 'idx_local_album_identity_release_lower', '10000 1'), \
           ('library_track_recordings', 'idx_library_track_recordings_recording', '100000 1'); \
         ANALYZE sqlite_schema;",
    )
    .expect("stat1 loads");

    check("STAT1_100K");
}

/// Unheld-song discovery, protection checks, due-track selection, and preview
/// queries stay indexed with zero table scans across all ten involved tables
/// and zero `TEMP B-TREE` on `TAKEN_OUT_BY_ALL` and `DUE_UNHELD_TRACKS`, both
/// before `ANALYZE` and under synthetic 100k `sqlite_stat1`.
#[test]
fn unheld_songs_queries_use_indexes_with_and_without_sqlite_stat1() {
    let dir = crate::common::ScratchDir::new("unheld-plans");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let app = rusqlite::Connection::open(&path).expect("template opens");

    let mut statements: BTreeMap<&str, String> = BTreeMap::new();
    for file in droppedneedle_library::test_support::statement_files()
        .into_iter()
        .chain(droppedneedle_acquire::test_support::statement_files())
    {
        for declared in file.declared {
            if let Declared::Statement(one) = declared {
                statements.insert(one.name(), one.text().to_owned());
            }
        }
    }

    let plan_of = |name: &str| -> Vec<String> {
        let text = statements
            .get(name)
            .unwrap_or_else(|| panic!("{name} not registered"));
        let mut stmt = app
            .prepare(&format!("EXPLAIN QUERY PLAN {text}"))
            .expect("statement prepares");
        let mut rows = stmt.raw_query();
        let mut details = Vec::new();
        while let Some(row) = rows.next().expect("plan row reads") {
            details.push(row.get::<_, String>(3).expect("plan detail reads"));
        }
        details
    };

    // Guarded table aliases and bare table names that must never suffer a
    // full table SCAN. Note `u` is `auth_users` inside `ANYONE_HOLDS_TRACK`
    // (small user table) and `acquire_unheld_songs` in `DUE_UNHELD_*` /
    // `PREVIEW_TRACK_STATS`; only `TAKEN_OUT_BY_ALL` may drive from its
    // partial covering index on `library_user_track_marks`.
    let table_scan_re = Regex::new(
        r"^SCAN (?:local_tracks|t|library_user_track_marks|k|r|library_user_albums|m|compat_share_tracks|f|catalog_jam_songs|js|catalog_playlist_tracks|e|catalog_playlists|p|local_track_aliases|a|wanted_watches|ww|acquire_album_waits|w|acquire_unheld_songs)(?:$| )",
    )
    .unwrap();
    let unheld_alias_scan_re = Regex::new(r"^SCAN u(?:$| )").unwrap();
    let plain_table_scan = |stmt_name: &str, detail: &str| -> bool {
        if stmt_name.ends_with("::TAKEN_OUT_BY_ALL")
            && detail == "SCAN r USING COVERING INDEX idx_library_user_track_marks_removed"
        {
            return false;
        }
        if table_scan_re.is_match(detail) {
            return true;
        }
        stmt_name.contains("acquire::flows::sql::") && unheld_alias_scan_re.is_match(detail)
    };

    let targets = [
        "droppedneedle_library::holdings::sql::TAKEN_OUT_BY_ALL",
        "droppedneedle_library::holdings::sql::UNHELD_AMONG",
        "droppedneedle_library::holdings::sql::ANYONE_HOLDS_AMONG",
        "droppedneedle_acquire::flows::sql::KEPT_SONGS",
        "droppedneedle_acquire::flows::sql::DUE_UNHELD_TRACKS",
        "droppedneedle_acquire::flows::sql::DUE_UNHELD_FOR_ALBUM",
        "droppedneedle_acquire::flows::sql::ALBUM_INDEXED_TRACK_COUNT",
        "droppedneedle_acquire::flows::sql::PREVIEW_TRACK_STATS",
    ];

    let check_all = |phase: &str| {
        for name in targets {
            let plan = plan_of(name);
            for detail in &plan {
                assert!(
                    !plain_table_scan(name, detail),
                    "[{phase}] {name} must not table-scan guarded tables: {plan:?}"
                );
                assert!(
                    !detail.contains("AUTOMATIC"),
                    "[{phase}] {name} must not build an automatic index: {plan:?}"
                );
            }
        }

        let taken = plan_of("droppedneedle_library::holdings::sql::TAKEN_OUT_BY_ALL");
        assert!(
            taken.iter().any(|d| {
                d.contains("USING COVERING INDEX idx_library_user_track_marks_removed")
            }),
            "[{phase}] TAKEN_OUT_BY_ALL must drive from idx_library_user_track_marks_removed: {taken:?}"
        );
        assert!(
            taken.iter().all(|d| !d.contains("TEMP B-TREE")),
            "[{phase}] TAKEN_OUT_BY_ALL must have zero TEMP B-TREE: {taken:?}"
        );

        let unheld = plan_of("droppedneedle_library::holdings::sql::UNHELD_AMONG");
        assert!(
            unheld
                .iter()
                .any(|d| d.contains("idx_library_user_track_marks_removed")),
            "[{phase}] UNHELD_AMONG must use idx_library_user_track_marks_removed: {unheld:?}"
        );

        let due = plan_of("droppedneedle_acquire::flows::sql::DUE_UNHELD_TRACKS");
        assert!(
            due.iter()
                .any(|d| d.contains("INDEX idx_acquire_unheld_songs_since")),
            "[{phase}] DUE_UNHELD_TRACKS must use idx_acquire_unheld_songs_since: {due:?}"
        );
        assert!(
            due.iter().all(|d| !d.contains("TEMP B-TREE")),
            "[{phase}] DUE_UNHELD_TRACKS must have zero TEMP B-TREE: {due:?}"
        );

        let kept = plan_of("droppedneedle_acquire::flows::sql::KEPT_SONGS");
        for idx in [
            "idx_catalog_playlist_tracks_library_file",
            "idx_catalog_playlist_tracks_local_source",
            "idx_compat_share_tracks_file",
            "idx_catalog_jam_songs_track",
            "idx_local_track_aliases_track",
        ] {
            assert!(
                kept.iter().any(|d| d.contains(idx)),
                "[{phase}] KEPT_SONGS must use {idx}: {kept:?}"
            );
        }
    };

    check_all("NO_STAT1");

    app.execute_batch(
        "ANALYZE; \
         DELETE FROM sqlite_stat1; \
         INSERT INTO sqlite_stat1 VALUES \
           ('auth_users', 'sqlite_autoindex_auth_users_1', '10 1'), \
           ('local_tracks', 'sqlite_autoindex_local_tracks_1', '100000 1'), \
           ('local_tracks', 'idx_local_tracks_album_availability', '100000 10 10'), \
           ('local_tracks', 'idx_local_tracks_availability', '100000 100000 1000 1'), \
           ('library_user_track_marks', 'sqlite_autoindex_library_user_track_marks_1', '50000 5000 1'), \
           ('library_user_track_marks', 'idx_library_user_track_marks_removed', '2000 2 1'), \
           ('library_user_albums', 'sqlite_autoindex_library_user_albums_1', '30000 3000 1'), \
           ('library_user_partial_albums', 'sqlite_autoindex_library_user_partial_albums_1', '5000 500 1'), \
           ('compat_share_tracks', 'idx_compat_share_tracks_file', '10000 2 1'), \
           ('compat_shares', 'sqlite_autoindex_compat_shares_1', '500 1'), \
           ('catalog_jam_songs', 'idx_catalog_jam_songs_track', '10000 2 1'), \
           ('catalog_jams', 'sqlite_autoindex_catalog_jams_1', '200 1'), \
           ('catalog_playlist_tracks', 'idx_catalog_playlist_tracks_library_file', '50000 2'), \
           ('catalog_playlist_tracks', 'idx_catalog_playlist_tracks_local_source', '5000 2 1'), \
           ('local_track_aliases', 'idx_local_track_aliases_track', '20000 2'), \
           ('wanted_watches', 'sqlite_autoindex_wanted_watches_1', '5000 1'), \
           ('acquire_album_waits', 'sqlite_autoindex_acquire_album_waits_1', '2000 1 1'), \
           ('acquire_unheld_songs', 'acquire_unheld_songs', '5000 1'), \
           ('acquire_unheld_songs', 'idx_acquire_unheld_songs_since', '5000 10 1'); \
         ANALYZE sqlite_schema;",
    )
    .expect("100k stat1 loads");

    check_all("STAT1_100K");
}

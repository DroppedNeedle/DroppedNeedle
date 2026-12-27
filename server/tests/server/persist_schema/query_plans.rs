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
/// Discover's five: radio's two track reads and the Daily Mixes' tracks by
/// a taste's artists (once a day for each active person, in the
/// background), which filter on ids worked out per track over the whole
/// library, the check for any local file, which stops at the first row, and
/// the owned groups with their album artist links, which read every tagged
/// track for albums owned through their tags.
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
    "droppedneedle_library::loudness::sql::DUE",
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
    "droppedneedle_catalog::local::view::tracks::sql::VIEW_TRACK_MARKS",
    "droppedneedle_catalog::local::sql::PLAYER_TRACK_COUNT",
    "droppedneedle_catalog::local::sql::PLAYER_TRACKS_UNPLAYED",
    "droppedneedle_catalog::local::sql::PLAYER_TRACKS_UNPLAYED_COUNT",
    "droppedneedle_compat::jellyfin::ids::sql::NEW_TRACKS",
    "droppedneedle_acquire::flows::sql::CUTOFF_UNMET",
    "droppedneedle_acquire::flows::sql::FLAGGED_GROUPS",
    "droppedneedle_catalog::local::sql::OWNED_GROUPS",
    "droppedneedle_catalog::discover::radio::sql::RADIO_TRACKS_BY_ARTISTS",
    "droppedneedle_catalog::discover::radio::sql::RADIO_TRACKS_OF_ALBUMS",
    "droppedneedle_catalog::discover::sql::HAS_LOCAL_FILES",
    "droppedneedle_catalog::discover::sql::MIX_ARTIST_TRACKS",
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
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_PAGE [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_KEY_AT [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_LETTERS [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_SCOPE_COUNT [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_CATALOG_TOTALS [RestAlbums|LessRestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_COUNT [RestAlbums]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_LETTERS [RestAlbums]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FEW_REMOVED_OFFSET_PAGE [WalkWholeNotIn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FILTERED_COUNT [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FILTERED_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_FORMAT_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_Q_PAGE [WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|RestOwn]",
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_ALBUM_FORMATS [Everything|RestAlbums|Nobody]",
    "droppedneedle_catalog::local::view::albums::sql::VIEW_ALBUM_OVERFETCH_PAGE [Everything|WalkOwn|WalkOwnIn|WalkWhole|WalkWholeNotIn|NotMineOwn|NotMineWhole|NotMine|Nobody]",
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

/// The genres' `Everything` combination, which is `GENRES`, plus the lean
/// narrowed track walks (`Walk*|Rest`) that stop at a full page on their sort index.
const VIEW_TRACK_WALKS: &[&str] = &[
    "droppedneedle_catalog::local::view::tallies::sql::VIEW_GENRES [Everything]",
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
/// counts, and Library Management's overview and activation sample over
/// the roots its rules cover. An admin opens these by hand.
const TRACK_ROOT_ADMIN_READS: &[&str] = &[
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

/// Intentional scans of `download_tasks`: queue page/count, shown settled
/// task listing (for Clear history's `read_long` candidate read), and activity
/// counts over their dedicated partial/covering indexes, plus admin reason-code
/// audit.
const DOWNLOAD_TASK_WALKS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::ACTIVITY_COUNTS",
    "droppedneedle_acquire::downloads::sql::QUEUE_COUNT",
    "droppedneedle_acquire::downloads::sql::QUEUE_PAGE",
    "droppedneedle_acquire::downloads::sql::SHOWN_SETTLED_TASK_IDS",
    "droppedneedle_acquire::downloads::sql::STORED_REASONS",
];

/// Reads of live download tasks (queued, downloading, processing), a set
/// bounded by open work: the worker's queue and live view with their
/// attempts, startup recovery, and the one-download-per-album checks. The
/// retry steps also ask for a live twin inside their writes.
const DOWNLOAD_LIVE_TASK_READS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::QUEUED_FOR_WORKER",
    "droppedneedle_acquire::downloads::sql::TASKS_IN",
    "droppedneedle_acquire::downloads::sql::ATTEMPTS_OF_TASKS_IN",
    "droppedneedle_acquire::downloads::sql::LIVE_TWIN",
    "droppedneedle_acquire::downloads::sql::LIVE_IN_GROUP",
];

/// Pooled reads over settled tasks by status, which grow with history
/// (rows are never deleted): the retry and settle passes' candidates, the
/// bulk retry and stop actions' newest failed tasks, the removed-album
/// pre-read of failed/partial task ids on `read_long`, the Downloads
/// summary's recently landed albums (every completed task ever, logged to
/// fix) and the upgrade sweep's history, a background read.
const DOWNLOAD_SETTLED_TASK_READS: &[&str] = &[
    "droppedneedle_acquire::downloads::sql::PURGE_ALBUM_TASK_IDS",
    "droppedneedle_acquire::downloads::sql::RETRYABLE",
    "droppedneedle_acquire::downloads::sql::SETTLEABLE",
    "droppedneedle_acquire::downloads::sql::NEWEST_UNSETTLED",
    "droppedneedle_acquire::downloads::sql::LANDED_ALBUMS",
    "droppedneedle_acquire::flows::sql::UPGRADE_HISTORY",
];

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

/// The hygiene follow-up's pooled reads of finished jobs after its
/// watermark: with no `updated_at` index each page reads and sorts every
/// finished job (logged to fix).
const IDENTIFY_FINISHED_JOB_READS: &[&str] = &[
    "droppedneedle_library::repairs::sql::NEWEST_IDENTIFIED",
    "droppedneedle_library::repairs::sql::IDENTIFIED_AFTER",
];

/// Intentional scans of `catalog_playlist_tracks`: background playlist-to-local
/// relinking and album-cover cleanup on removal.
const PLAYLIST_TRACK_WALKS: &[&str] = &[
    "droppedneedle_catalog::collections::sql::PLAYLISTS_TO_LINK",
    "droppedneedle_library::removal::sql::CLEAR_PLAYLIST_ALBUM_COVERS",
];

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
            shown.iter().any(
                |(_, d)| d.contains("SCAN download_tasks USING INDEX idx_download_tasks_shown")
            ),
            "{phase}: SHOWN_SETTLED_TASK_IDS must use idx_download_tasks_shown: {shown:?}"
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

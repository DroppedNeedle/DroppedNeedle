# Database, Schema, Migrations and Caching Guide

Read before editing `server/kernel/src/db/**`, `server/migrations/**`, any
`**/sql.rs`, triggers/read models, `metadata-cache.db`, or Forget.
(`source_gates.rs`, `raw_sql.rs`, and `persist_schema.rs` enforce SQL location,
single DB open, `rusqlite`-only, `STRICT`, FK indexes, `spelled!` checks, no
`REPLACE` on trigger tables, and writer allowlists.)

## Runtime, writer lane and read pools

- **Pool and compile budgets**: `library.db` runs WAL mode with 1 writer, 7
  request readers, 2 long readers, `cache_size = -2048` (2 MiB/conn),
  `mmap_size = 64 MiB`, and `SQLITE_DEFAULT_MEMSTATUS=0` without
  `SQLITE_ENABLE_STAT4` (keeps `sqlite_stat1` without re-prepare storms). Boot
  holds `DataLock::server` (exclusive per data dir; `server_only` while waiting
  on v2 Continue).
- **Writer lane**: one transaction per atomic change (foreground soft 250 ms /
  hard 2 s; background soft 1 s / hard 5 s; chunked bulk <= 500 rows/turn where
  every prefix is valid). Never run network or slow non-DB work inside a write
  closure (sole exception: offline `tool` with server stopped).
- **Bounded writes**: background/bulk writes never scan rows proportional to a
  table or run (low-cardinality leading keys like `state=?`, `root_id=?`,
  `run_id=?` on big tables count as scans). Read counts/lists first via
  `read_long`, then write or re-check only the listed rows.
- **Durable journals**: use `Lane::Durable` before moving any file so a crash
  cannot place a file ahead of its row. Branch on typed `DbError` / caller
  error variants, never DB error message text.
- **Read pools**: keep one statement per request read closure; share a closure
  across statements only when they need one WAL snapshot (with a comment). Use
  `read_long` for long reads; never re-enter `Db` or wait inside a read closure.

## Query performance, SQL and schema

- **100k budgets (`tests/perf/main.rs`)**: keep warm 100k reads < 10 ms p95 and cold
  reads < 100 ms p95. Check `EXPLAIN QUERY PLAN` both **without** `sqlite_stat1`
  (fresh install) and **with** `sqlite_stat1` (post-`ANALYZE`), avoiding table
  `SCAN` and `USE TEMP B-TREE FOR ORDER BY` on hot pages.
- **Avoid write amplification**: do not add redundant indexes (each index slows
  100k scan writes and grows DB size), skip no-op `UPDATE`s on idle/unchanged
  rows, and guard triggers with `OLD IS NOT NEW`. Keep
  `local_albums.indexed_track_count` and `has_indexed_track` updated via split
  `UPDATE`s inside `trg_user_album_plays_track_{insert,delete,update}` so
  `idx_local_albums_owned_leader` and `local_albums` triggers stay untouched on
  tracks 2..N.
- **Conventions**: SQL lives in area `sql.rs` via `sql!` (multi-column reads
  declare a `row`; v2 export reads start with `schema = V2;`). `_at` columns
  store integer milliseconds (`kernel/src/db/time.rs` `Millis` +
  `clock::at_secs`). Every table is `STRICT` with one owner in
  `server/table-owners.txt`; every `*user_id` table cascades/registers in
  `server/forget-coverage.txt`.

## Migrations

- Numbered, forward-only from the v3 baseline in `server/migrations/`; hashes
  are pinned once on `main` (unexpected `user_version` stamps are refused
  before writing anything, including pre-upgrade backups). Every schema change
  gets a new number, an upgrade test, and lands on `main` strictly in number
  order.
- **Table rebuilds** referenced by other tables: start with `-- no-transaction`,
  disable foreign keys around one transaction, preserve `rowid`/indexes/triggers,
  refuse commit if `foreign_key_check` worsens, and re-enable foreign keys.
  Never rename the old table first.
- **Trigger-dependent rebuilds**: rebuilding `local_tracks`, `local_albums`,
  either identity table, `library_album_match_state`, or
  `library_custom_edition_active` must recreate `library_track_recordings`
  views/triggers (`trg_track_recordings_*`). Rebuilding `local_tracks` must
  also recreate `trg_library_track_arrives` and `trg_library_track_moves`
  (0249) and `trg_acquire_unheld_songs_availability` (0250). Rebuilding those or
  `catalog_user_ratings` also recreates rating-sharing views/triggers;
  rebuilding `library_user_albums` recreates `trg_library_user_stats_*` and
  re-backfills `library_user_stats`; rebuilding `library_user_track_marks`
  recreates `trg_library_user_track_marks_{insert,update,delete}`.

## Single-owner read models and special stores

Read the owning module's `//!` before changing any of these:

- **Derived read models**: kept by triggers in the migration that defines them,
  sharing one refresh rule with backfill (tested against recomputed values).
  - `library_track_recordings`: omits availability; playable readers filter
    `t.availability = 'indexed'` (`+t.availability` if needed to keep the track
    key plan).
  - Rating sharing hybrid (`catalog_recording_ratings` / `catalog_user_ratings`):
    owned by `server/catalog/src/collections/rating_sharing/mod.rs`.
  - Per-person library (`library_user_albums` + `library_user_stats`): written
    only via `server/library/src/holdings/`; non-merge track moves call
    `holdings::follow_moved_albums`, merges call `holdings::follow_album`.
  - Album-artist ownership (`library_artist_counts` / `library_artist_album_credits`):
    trigger-kept union of `local_albums.album_artist_id` and `local_album_artists`.
  - `acquire_album_waits`: owned by `server/acquire/src/requests/waits.rs`.
    `acquire_wait_origins` (0249) carries the sole `ON UPDATE CASCADE` FK
    exception to `acquire_album_waits(request_key, user_id)` so wait-origin
    rows follow `request_key` rewrites atomically.
- **Discover outputs**: not trigger-kept; rebuilt whole by `engine/taste_store.rs`,
  `engine/pool_store.rs`, `weekly_store::keep` (write-once per week), and
  `discover/mixes/store.rs::keep` (once per UTC day). Discover provider facts
  are owned by `server/catalog/src/discover/facts/` (band links are job-only;
  outages never mean "no links"). Rotation lists are owned by
  `server/catalog/src/collections/rotation/`.
- **`metadata-cache.db`**: sole separate SQLite file (`kernel/src/db/cache/`),
  throwaway provider cache capped at 512 MiB, no migrations (bump
  `CACHE_VERSION` to invalidate), never backed up, never stores failed lookups.
- **History and Forget**: `media_playback_events` (`media/src/playback/events.rs`)
  and `media_imported_listens` (`media/src/history/`) never count as plays
  (except Your Year opt-in for imported listens). "Forget my history" is owned
  by `server/catalog/src/discover/forget.rs` (preserves plays, library,
  requests, and explicit Discover choices).

## Hard boundaries

- Never copy a live SQLite file; always use the SQLite backup API - WAL safety.
- Never edit, renumber, or remove a migration once on `main` - upgrade safety.
- Never delete `download_tasks` rows except on account removal (Clear sets
  `cleared_at`; only Downloads list, failed count, bulk retry, and retry-pass
  candidates skip cleared rows - quotas, rejected copies, upgrade spacing, and
  newest-task checks still read them) - acquisition memory.

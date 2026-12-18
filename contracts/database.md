# Database, Schema, Migrations and Caching Contract

Triggered by: `server/kernel/src/db/**`, `server/migrations/**`, any `**/sql.rs`,
triggers/read models, `metadata-cache.db`, Discover facts, Forget, or
`catalog_revision`. Read `AGENTS.md` first.

## Connection, locking and SQLite runtime

- One SQLite file, WAL mode, local filesystem, opened only in
  `server/kernel/src/db/` (allowed exceptions listed in
  `server/gates/tests/gates/source_gates.rs`: boot stamp probe, backup checks,
  offline tool, test template). The same gate keeps hand-run transactions,
  pragmas, connection hooks, `ATTACH`/`VACUUM`, leaked values inside `db/`, and
  `Lane::Bulk` inside `db/` and scan (whose writes may wait out a WAL hold).
- `rusqlite` is the only SQLite library (`source_gates.rs` enforces it).
- SQLite builds with `SQLITE_DEFAULT_MEMSTATUS=0` and without
  `SQLITE_ENABLE_STAT4` (`.cargo/config.toml` and `Dockerfile`; verified by
  `persist_schema.rs`) to avoid a global mutex per allocation and to keep
  `ANALYZE` on `sqlite_stat1` without forcing cached statements to re-prepare
  on every non-unique indexed bind.
- One server process per data directory: boot takes an exclusive lock
  (`DataLock::server`) so a second server refuses to start. A server started on
  v2 data holds only `DataLock::server_only` until Continue takes the shared
  lock.
- Back up strictly with the SQLite backup API, never a raw copy of the live
  file (which misses WAL frames).

## Writer lane and read pools

- All writes go through the single writer lane, one transaction per atomic
  change. Never perform network calls or slow non-DB work inside a write
  closure (writes serialize, so slow work stalls everything). The offline
  upgrade tool is the sole exception (runs with the server stopped and the data
  lock held because it attaches the export).
- A background or bulk write never reads rows in proportion to a table, a
  library or a whole run: a key seek, a short indexed range, or a set bounded
  by open work. A count or list over a run or table is read first
  (`read_long`), and the write stores the result or re-checks only the listed
  rows; a check the write itself must make (a cap) gets an index. An index
  range led by a low-cardinality column (`state=?`, `root_id=?`, `run_id=?` on
  a big table) counts as a table read.
- A journal write before a file moves uses `Durable`, so a publish step cannot
  place a file ahead of its row.
- Write closures fail with the caller's own error type (`E: From<DbError>`);
  branch on typed error variants, never DB error message text.
- A chunked write commits chunk by chunk: use it only where every prefix is a
  valid complete change. Its error reports committed count so callers resume
  from there.
- Reads go through `Db`'s read pools. A read closure holds one connection and
  one WAL snapshot for its whole length: run one statement on the request path,
  and share a closure across statements only when they must agree (library
  background read, export), with a comment explaining why. Long reads use
  `read_long`. A read closure calls nothing on `Db` and waits on nothing.

## SQL statements and schema conventions

- SQL text lives in the area's `sql.rs`, declared through `sql!` (statements,
  fragments, and families whose builders take only `sql_choice!`, `bool`, or
  `ListLen`). `every_registered_statement_prepares` verifies every statement
  against the schema; `raw_sql.rs` keeps raw SQL out of other files (sole
  permanent exception: v2 export's dynamic bundle builder). A `sql!` block
  reading a v2 DB starts with `schema = V2;` and prepares against the v2
  fixture.
- Multi-column queries read through a `row` in their `sql!` block (for
  families: `row Name for family [builder]`), verified against the statement's
  columns.
- `db::time` (`kernel/src/db/time.rs`): `_at` columns store integer
  milliseconds, decoded as `Millis` (fails on non-integer) and converted via
  `clock::at_secs`.
- Table conventions (checked by `persist_schema.rs`):
  - Named `<prefix>_<plural noun>` with the owning area's prefix.
  - Every table is `STRICT`, has one owner in `server/table-owners.txt` (only
    the owner writes and migrates it).
  - Foreign keys cascade for owned data, set null for "who did this", restrict
    for what must outlive its parent, and are indexed
    (`every_foreign_key_is_indexed`).
  - State columns use a Rust enum declared through `spelled!` with a `CHECK`
    listing its exact values.
  - New per-person tables cascade on `auth_users` delete (`library_play_history`
    pattern) and register in `server/forget-coverage.txt`.

## Migrations

- Numbered and forward-only from the v3 baseline in `server/migrations/`. One
  runner keyed on `user_version` applies each file in order in one transaction
  with its stamp; files starting with `-- no-transaction` run as written. An
  unexpected stamp is refused before writing anything (including pre-upgrade
  backups).
- Never edit, renumber, or remove a migration once on `main` (hashes are pinned
  in `persist_schema.rs`). Every schema change is a new number with an upgrade
  test.
- Land migrations on `main` strictly in number order (the runner skips numbers
  below `user_version`).
- Table rebuilds referenced by other tables: start with `-- no-transaction`,
  turn foreign keys off around one transaction, preserve `rowid`, indexes, and
  triggers, refuse commit if `foreign_key_check` reports more rows than before,
  and re-enable foreign keys. Never rename the old table first.

## Derived read models and triggers

- Derived read models (summary tables or denormalized columns) are maintained
  by triggers in the migration that creates them, never writer code. Triggers
  and backfill share one refresh rule, tested against recomputed source values
  after every write kind.
- Trigger guards compare `OLD` and `NEW` with `IS NOT` and fire only when a
  referenced value changed (guards may also skip refreshes that cannot add a
  new reason, and delete triggers may skip when the parent account is already
  gone because SQLite runs parent cascades before `AFTER DELETE`). Never write
  trigger-followed tables with `REPLACE` (`source_gates.rs` enforces this).
- `library_track_recordings` leaves availability out (a root outage writes
  nothing). Readers that list or warn about playable copies add
  `t.availability = 'indexed'` (as `+t.availability` where the column would
  pull the planner off the track key). A rebuild of `local_tracks`,
  `local_albums`, either identity table, `library_album_match_state` or
  `library_custom_edition_active` drops and recreates its rule view, refresh
  view and `trg_track_recordings_*` triggers (migration recipe step 4).
- Rating sharing is the one deliberate hybrid of trigger and code upkeep:
  `catalog_user_ratings.shared = 1` holds only on verified copies
  (`library_track_recordings`) of a person with a `catalog_rating_sharing`
  row. Triggers spread `catalog_recording_ratings` (which lives only under
  that row) onto copies and put displaced direct ratings (`own_*`) back;
  `collections/rating_sharing` writes beside them, and the rating-writer
  gate in `source_gates.rs` lists every writer. Opt-out keeps current stars
  as direct (`shared = 0`, `own_* = NULL`) and drops the recording rows. A
  rebuild of any table the verified-recordings objects read, or of
  `catalog_user_ratings`, also drops and recreates the rating share,
  unshare and converge views and triggers. Accepted quirks: a missing track
  that continued into a new row keeps its map row (never listed or
  played), and a continuation onto another recording lands as a direct
  rating (`COPY_RATINGS_TO_ITEM`, no converge).
- Each person's library (`library_user_albums`) is written only by library
  code through `library/src/holdings/` (`state_for` decides `added` or
  `asked`). The holdings-writer gate in `source_gates.rs` lists every
  caller, the playlist file-link gate in `persist_schema.rs` every
  statement linking a playlist entry to a file, and the track-album-move
  gates (`only_listed_code_moves_track_albums` in `source_gates.rs` and
  `every_track_album_move_is_listed` in `persist_schema.rs`) every
  statement that changes `local_tracks.local_album_id`. Non-merge movers
  (scan regrouping, split/move, reset grouping, continuation, fold/copy
  undo) call `holdings::follow_moved_albums` once per deduplicated
  `(old_album, new_album)` pair; merges call `holdings::follow_album`
  through `retarget_references`. Automatic writes only fill missing rows,
  so nothing brings back a `removed`, except a merge (`follow_album`): the
  retired album's row replaces the survivor's older `removed`, and its
  `added` the survivor's `asked`. That turns an ask into an add, and an
  Undo of the merge leaves it added. `removed` never spreads. Accepted
  over-carry: a manual move, split or continuation into a live album gives
  the source's `added` holders the whole destination, restricted people
  included. Per-person row counts and monotonic change revisions live in
  `library_user_stats`, kept by three triggers on `library_user_albums`
  (`trg_library_user_stats_insert`, `_update`, `_delete`); a rebuild of
  `library_user_albums` must recreate those triggers and re-backfill
  `library_user_stats`. Each album's indexed track count lives on
  `local_albums.indexed_track_count`, maintained alongside `has_indexed_track`
  inside `trg_user_album_plays_track_{insert,delete,update}` via split
  `UPDATE`s so `idx_local_albums_owned_leader` and `local_albums` triggers
  stay untouched on tracks 2..N.
- `acquire_album_waits` is the only record of who a landing is for: one row
  per person and request key, written by that person's ask and never by a
  retry or a wanted dispatch (`acquire/src/requests/waits.rs`). A whole
  landing ends the waits; a partial one and a held import land people and
  keep them; a cancelled or rejected request ends its listeners' waits in
  the write that moves it. Stopping a download, or stopping, removing or
  clearing a watch, ends the person's wait only while no request of theirs
  for the key is under way.
- Album-artist ownership is `local_albums.album_artist_id` union
  `local_album_artists.local_artist_id` (deduplicated per owned live album),
  kept in `library_artist_counts` and `library_artist_album_credits` by
  triggers; `local_albums.album_artist_id` remains the position-0 primary
  artist for single-slot fields and sorting.
- Per-person Discover outputs are NOT trigger read models: taste builds and
  candidate pools rebuild whole via `rebuild` in `engine/taste_store.rs` and
  `engine/pool_store.rs`; weekly sets write once via `weekly_store::keep`
  (never replacing a week's set); Daily Mixes rebuild once a UTC day via
  `discover.mixes` (`discover/mixes/store.rs::keep`). Outside those writers,
  only Forget deletes them.

## Special stores, history tables and Forget

- **`metadata-cache.db`** (sole separate SQLite file): throwaway provider cache
  in `CACHE_DIR` (or beside `library.db`), opened only in
  `kernel/src/db/cache/` under its own lock, held only by the providers cache
  store. No migrations (schema/version mismatch or unreadable file is deleted
  and rebuilt on boot; bump `CACHE_VERSION` to clear stale answers), decode
  errors read as misses, never backed up or exported, capped under 512 MB,
  holds nothing unrecoverable. Keys start with source and include every input
  affecting the answer (so settings saves never wipe it); lookups that met any
  failure store nothing.
- **Discover provider facts**: `catalog_artist_neighbours`,
  `catalog_artist_listeners`, `catalog_artist_albums`, `catalog_band_links`,
  and `catalog_fact_fetches` live in `library.db`, written only by
  `catalog/src/discover/facts/`. Background readers read stored rows only and
  record missing rows as wanted; background fetches run only via
  `discover.facts`. Interactive readers may fetch uncached rows except band
  links (job-only, identity-critical: MB outage is failure, never "no links").
  Failed reads keep existing rows; Clear provider data empties them while
  keeping the daily read counter.
- **`media_playback_events`**: written only by `media/src/playback/events.rs`
  (web player + compat stops). Never counts as a play (no play count, scrobble,
  or stat reads it).
- **`media_imported_listens`**: written only by `media/src/history/` (ZIP
  upload, LB export API, or `listens.sync`, deduplicated by time/names and
  skipping listens in the same second as a local play). Never writes
  `library_play_history` and never counts as a play/scrobble/stat (except Your
  Year when the user opts into "Include my ListenBrainz listens"). Every import
  write verifies `media_history_imports` still references the same file so
  Forget halts in-flight imports.
- **"Forget my history"** (`catalog/src/discover/forget.rs`): idempotently
  deletes a user's pick record, playback end events, imported LB listens
  (marking import `forgotten` and cancelling its jobs in the same write),
  Discover activity, taste/pool, weekly sets (and wait timestamp), Daily Mixes,
  Discover app playlists, and saved pages. Preserves plays, library, requests,
  and user choices (Discover feedback, tunings, Later pile, stated artists, set
  day, depth). Every `*user_id` table must be classified in
  `server/forget-coverage.txt`.
- **Rotation lists**: `catalog_playlists` rows named by
  `catalog_rotation_lists`, written only by `catalog/src/collections/rotation/`,
  read-only on web/apps, reading only the person's own data.
- **`download_tasks` is memory**: rejected copies, storage quotas, upgrade
  spacing, and newest-task checks read it. Nothing deletes rows except account
  removal; Clear sets `cleared_at`, and only Downloads list, failed count, bulk
  retry, and retry-pass candidates skip hidden rows.

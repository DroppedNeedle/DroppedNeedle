# DroppedNeedle v3 - working contract

Rules for all work on `main`, which holds v3. v2 is frozen; its last
release is `v2.15.0`.

DroppedNeedle is a self-hosted, multi-user music request and discovery app:
one Rust server (Axum, tokio, SQLite) that manages a library, acquires music
(slskd, SABnzbd with Newznab, Lidarr import, plugins) and emulates
the Subsonic and Jellyfin APIs, plus the SvelteKit web UI it serves.

Maintainers may keep a gitignored local file that adds to this one.

## Where things are

- `server/` is a Cargo workspace. Each area is a crate in `server/<name>`,
  from the bottom: `kernel`, `providers`, `auth`, `library`, `plugins`,
  `media`, `catalog`, `acquire`, `compat`. Then the migration tool in
  `server/tool`, the sound analysis engine in `server/sound` (the ONNX
  model, kept out of the tool), the server crate in `server/src` (router,
  startup, state, admin and settings routes, the API document, the web
  UI) on top, and the mock servers in `server/testkit`. Integration tests
  are in `server/tests/<binary>/`, sharing `server/tests/common`; the
  gates that read the source as text are the test-only crate
  `server/gates`.
  `frontend/` is the SvelteKit SPA, `sdk/python/` and `examples/plugins/`
  the plugin helper and examples.
- User-facing docs: `README.md`, `PLUGINS.md`, `docs/`, `CONTRIBUTING.md`.

## Ground rules

- **Total rewrite.** Breaking changes are fine. No back-compat shims.
- **Never remove working functionality** without the maintainer saying so.
- **Finish what's in scope.** Everything in a change is done, reviewed and
  improved. Outside findings go in a change of their own, never widen this
  one.
- **Tests outrank review.** Executable specs, then golden tests, then static
  analysis, then peer review.
- **Simplicity first.** The least code that solves the problem. A setting
  nothing reads, a route nothing calls and an option nothing honours are
  removed, not implemented, once the maintainer has seen the list.
- **It just works.** The app decides and acts by itself. Asking the user
  (a prompt, a card, a "try again") is a last resort, kept for when the app
  cannot tell and a wrong guess would cost data. What it did by itself is
  visible and can be undone, never silent.
- **One best default, with an override.** Automatic choices that could be
  wrong get a user-reachable override.

In every change:

- Architecture, removing a feature and risky deletions are the maintainer's
  call. Decide the rest by these rules and say what you decided.
- User-facing changes update the user-facing docs in the same branch.
- Report honestly: what was done, what was checked, what's still open.

## Commits

- **House style.** Subject `type(scope): imperative subject`, 72 characters at
  most. Types: feat, fix, perf, refactor, test, docs, chore, style, ci. Body:
  2-6 plain lines on what changed and why. One piece of work per commit
  series, nothing unrelated in a commit.
- **Before every commit and push**, read the diff and message as a stranger
  browsing the public repo would, and fix what you find. The Writing rules
  apply. No leftovers: plans, summaries, reports or notes files, narration
  comments, commented-out code, debug prints. Nothing private: review notes,
  local config, credentials, test output.
- Stage files by name. Never `git add -A` or `git add -f`: they sweep in stray
  and gitignored private files.

## Commands

Run from the repo root. `make help` lists every target.

- `make check` (the local gates), `make server-test`, `make contract-write`,
  `make frontend-check` (svelte-check, the only frontend typecheck),
  `make frontend-test-client` (browser suite), and `make image` and
  `make rebuild`, which build `droppedneedle:local` and recreate the dev
  container.
- Focused run: `cd server && cargo test --test <binary> <module>`. The
  binaries are `library`, `acquire`, `compat`, `catalog`, `media` and
  `server` (everything else); the tool's are
  `cargo test -p droppedneedle-tool --test tool <module>`; the source-text
  gates run with `cargo test -p droppedneedle-gates [<module>]`, which
  builds none of the server.
- A crate's unit tests: `cargo test -p droppedneedle-<crate>`;
  `cargo test --lib` runs only the server crate's.
- CI is path-filtered: `v3-ci.yml` runs on code changes and adds
  `cargo audit`, `cargo deny check` and a container boot test of a quicker
  build of the same code (the `ci-e2e` profile); the release workflow boots
  the shipping build before it publishes, and the dev image is built only
  after CI passes on main. `frontend-ci.yml` runs on `frontend/` changes.
  Green locally never excuses red CI.
- The Rust version is `rust-toolchain.toml`'s channel; the image's AlmaLinux
  8 builder installs it through rustup, `e2e-mocks.Dockerfile`'s `FROM rust:`
  line and `rust-version` match it, and CI's pin check holds them equal. The
  shipped binaries need glibc 2.28 at most; `server/scripts/glibc-floor.sh`
  checks it in the image build.
- Clippy rejects `unwrap`, `expect` and `panic!` outside tests. Eslint rejects
  raw `fetch` and hand-built `/api/v3` strings.
- `make contract-check` and `make contract-write` take the document from the
  test binary; CI checks it against the shipping build.
- pnpm, never npm. Format only the files you touched.

## Backend (Rust)

**Shape and API**
- Thin handlers call services, which reach outside through trait ports and
  adapters. No layer-skips. Services return typed errors. Only handlers map
  them to HTTP status.
- Areas are given one `Db` and hold no other database handle; `WriteLane` is
  private to `kernel/src/db/`.
- No global singletons. Long-lived things are built once, by one builder that
  production and tests share, and passed in through constructors. Nothing is
  attached after construction. The kernel's shared parts (config, `Db`,
  settings store, crypto, HTTP client factory, ids, clock, event hub,
  supervisor) form one `Platform` (`kernel/src/platform.rs`), opened once by
  `bootstrap::open_platform` and in tests by `TestPlatform` over the same
  constructor. Areas borrow `&Platform` at build time and keep only what
  they use; `source_gates.rs` refuses a stored `Platform`, and
  `wiring_gate.rs` refuses a late-binding slot (a `OnceLock`/`OnceCell`
  port, a `*Slot` type, a setter that takes a port after construction).
- Only things outside the process sit behind a trait: HTTP services, the
  clock, ffmpeg. Stores and services are concrete types. A trait with one
  implementation needs a reason beside it; cutting a dependency between two
  areas is one.
- Wall time comes from the one kernel clock (`kernel/src/clock.rs`, passed
  in), never `SystemTime::now()` in an area; tests use the kernel's
  `test_support::ManualClock`. Files that still read the system clock are
  listed with a reason in `server/clock-outside-kernel.txt`;
  `source_gates.rs` fails on any other read and on a listed file that no
  longer reads it.
- Every route is registered through the mount API in
  `server/kernel/src/mount.rs`: documented routes with `routes!` over their
  `#[utoipa::path]`, one path per call, in a posture group (public, user,
  curator, admin, own credential); compat routes through the compat mount
  (`CompatRoutes::at`). The top of `server/src/app.rs` describes the
  pre-routing service and the layer order. `route_gate.rs` and
  `route_walk.rs` enforce it.
- Areas are crates, from the bottom: kernel, providers, auth, library,
  plugins, media, catalog, acquire, compat, then the tool, sound and the
  server crate. A crate uses only crates below it, and Cargo refuses an
  upward import. A new `droppedneedle-*` dependency in a crate's
  `Cargo.toml` is an architecture change and the maintainer's call. Two
  test-only crates sit outside the layers: the mock servers (`testkit`)
  and the source-text gates (`gates`), which depend on no
  `droppedneedle-*` crate.
- `/api/v3` is snake_case with no duty to v2 shapes. Types are generated,
  never hand-copied: after a route or type change run `make contract-write`,
  commit both generated files and update the frontend query hooks in the same
  change. A field with a closed set of values is a Rust enum with `ToSchema`
  in the document, never a plain string; operation ids are unique
  (`contract.rs` checks it).
- Third-party shapes are serde structs in the provider's models file, never
  walked as raw JSON. Unknown fields are tolerated. Identity fields are
  required: a missing one fails decoding, never defaults to something that
  looks real. Never guess a shape: probe it, note beside the code what you
  verified against which version, and re-verify before removing a quirk
  handler.

**Errors**
- `None` or empty means absence, never failure.
- Error JSON is `{"error": {code, message, details}}` with SCREAMING_SNAKE
  codes. 5xx bodies are fixed strings plus an error id, never error text,
  hosts or paths.
- Never swallow an error in a loop without a log line.
- No handler's message survives at 5xx. Handlers return `ApiError`
  (`server/kernel/src/error.rs`), and the boundary in
  `server/src/middleware.rs` is the only place a 5xx body is written and
  logged. A 5xx answers the fixed internal error with the request id, except
  the closed list in `Unavailable` (server busy, media server down, GitHub
  refusing, limiting or failing a plugin install, the server waiting for its
  upgrade from v2, a full disk, or an admin's named card feed not answering:
  `CardFeed`, 502 `CARD_FEED_UNAVAILABLE`), each with a fixed sentence. A
  compat 5xx gets its protocol's failure shape. A message a user must read
  needs an honest 4xx or a new `Unavailable` row.
- A full disk is `DISK_FULL` (507, no `Retry-After`): the boundary, upgrade
  mode's included, gives it instead of the fixed internal error while the
  data or temp folder has under 64 MiB free. It reads that space through the
  free-space probe it is built with, never from the error's text.
- Request bodies and query strings are read through `ValidJson` and
  `ValidQuery` from `server/kernel/src/extract.rs`, never an area's own
  copy.
- The app connect token step (`POST /api/v3/auth/app-connect/token`) is
  OAuth 2.0 (RFC 6749): a form body read by its own parser and the RFC's
  `{"error"}` shape at 400; its 5xx still go through the boundary.
- A route an outside service sends the browser back to (the single
  sign-on, Spotify and MusicBrainz callbacks) answers what its handler
  decides with a redirect into the web UI, never a JSON body. The address
  is the base path plus fixed text: a failure carries only a fixed code the
  page turns into a sentence, never a value from the request or the outside
  answer. The single sign-on callback's redirects are `no-store`, its codes
  are `OidcFailure`, and its busy and internal faults still go to the
  boundary.
- A paged list answers the kernel's `Page<T>` (`server/kernel/src/page.rs`):
  an opaque cursor read through `PageRequest` (one that does not decode
  is a 400), a limit clamped to the list's maximum, `next_cursor` null on
  the last page, and a `total` only where the list counts rows. The
  library's lists use it; other areas move to it when they are next
  touched.
- `server/gates/tests/gates/http_gate.rs` holds the one way in for errors
  and extractors; an allowlist entry needs a reason beside it and is the
  maintainer's call.

**Auth**
- `/api/v3` is deny-by-default: every route is mounted in one posture group
  (public, user, curator, admin or its own credential), and the session
  gate covers the user, curator and admin groups. The public and
  own-credential operations are pinned by name in `auth_e2e.rs`, so adding
  one is a reviewed edit there. The API document's `security` states each
  operation's posture, `auth_e2e` derives the role matrix from it, and
  `auth_ownership.rs` holds the two-user table. Roles: `user`, `trusted`,
  `admin`. Trusted and admin auto-approve and skip quotas.
- Browsers use session cookies, devices and scripts bearer tokens. The design
  is settled, at the top of `server/auth/src/session/mod.rs`.
- Admin-managed API keys (`auth_api_keys`, `dnk_` prefix) authenticate through
  the session gate via `X-Api-Key` or `Authorization: Bearer`, require the
  owning account to still be `admin`, and have their `ApiKeyScope` enforced
  centrally (fail-closed on missing `MatchedPath`) in
  `server/auth/src/session/scope.rs`; new credential, security or mutating
  `GET` routes join its policy there.
- One principal: the session gate reads the token and its user in one query
  and puts one `droppedneedle_auth::Principal` in the request; nothing else
  puts one there, and nothing re-reads the user row per request. A handler
  says who may call it by taking `User`, `Curator` (admin or trusted) or
  `Admin`; no other extractor, layer or role enum says who is calling. A
  service that needs an admin takes an `&Admin`, which only an admin
  principal from a request can make. A role check written as an `if` is a
  bug unless it depends on the request body or a setting; a check that a
  resource belongs to the caller stays in the service (`Principal::is_admin`
  for owner-or-admin). Auto-approve and quota skips read `principal.role()`
  and are not access checks. Work done for a user with no request builds its
  principal only through `Principal::acting_for`, in the service doing the
  work, from the stored row; it never proves a role and never signs a
  request in. `caller_shapes.rs` in the gates crate and
  `server/tests/server/caller_groups.rs` enforce this.
- Compat APIs and the wrapped routes have their own credentials outside that
  gate. Never assume `/api` auth covers them.
- A locked-out admin recovers from the host: stop the server, run
  `droppedneedle-tool recovery-code <user>`, start it again. No route is the
  only way back in.
- While a v2 backup is kept and no account exists, first-admin setup needs
  the code from the server log, and federated sign-ins refuse to create the
  first admin until setup runs.

**Database**
- One SQLite file, WAL mode, local filesystem, opened only in
  `server/kernel/src/db/`; outside it only where
  `server/gates/tests/gates/source_gates.rs` lists: the boot stamp probe,
  backup checks, the offline tool and the test template. The same gate keeps
  hand-run transactions, pragmas, connection hooks, ATTACH/VACUUM and leaked
  values inside `db/`, and `Lane::Bulk` inside `db/` and the scan, whose
  writes may wait out a WAL hold. A journal write before a file moves is a
  durable write (`Durable`), so a publish step cannot place a file ahead of
  its row. One server process per data directory, always: the writer lane
  only orders writes within one process, so boot takes an exclusive lock
  (`DataLock::server`) and a second server on the folder refuses to start. A
  server started on v2 data holds only the server lock
  (`DataLock::server_only`) until Continue takes the shared lock. rusqlite
  is the only SQLite library (`source_gates.rs` refuses another in the
  lock).
- One exception: provider answers are cached in `metadata-cache.db` (in
  `CACHE_DIR`, or beside `library.db` when that folder is refused), a
  throwaway file opened in `kernel/src/db/cache/` under a lock of its own,
  with its own writer and readers that only the providers' cache store
  holds. It has no migrations (a file of another schema or cache version, or
  one that does not read, is deleted and rebuilt at start; rows otherwise
  carry across releases, and a release that must clear stale answers bumps
  `CACHE_VERSION`), a row that does not decode reads as a miss, it is never
  backed up or exported, keeps its rows under 512 MB, and holds nothing that
  cannot be fetched again. A cache key starts with its source and carries
  every value that changes the answer, so no settings save clears it, and a
  lookup that met any failure stores nothing.
- A second exception: the provider facts Discover keeps (similar artists,
  listener counts, album lists and band links, in
  `catalog_artist_neighbours`, `catalog_artist_listeners`,
  `catalog_artist_albums` and `catalog_band_links` with their
  `catalog_fact_fetches` rows) live in `library.db`, written only by
  `catalog/src/discover/facts/`. A reader at background priority reads their
  rows only and records what is missing as wanted; background reads for them
  go only through one job (`discover.facts`), and a reader a person waits on
  may read one nobody has asked about and keep it, except band links, which
  only that job reads. A band-link read is identity-critical: a MusicBrainz
  that does not answer is a failure, never "no links". A failed read keeps
  the rows. Clear provider data empties them; the read counter stays.
- All writes go through the single writer lane, one transaction per atomic
  change. No network calls inside one: writes run one at a time, so a slow
  one stalls the rest. The offline upgrade tool is the one exception: with
  the server stopped and the data lock held, the importer writes on one
  connection, because it attaches the export (which a transaction refuses)
  and a large section outlasts the lane's time limit.
- Reads go through the `Db`'s read pools. A read closure holds one
  connection and one snapshot for its whole length: on the request path it
  runs one statement, and statements share a closure only when they must
  agree (a library background read, an export), with a comment saying why.
  A read that may run long uses `read_long`. A read closure calls nothing on
  `Db` and waits on nothing.
- A write closure fails with the caller's own error type
  (`E: From<DbError>`); an outcome a caller branches on is a variant of that
  type, never the text of a database error. A chunked write commits chunk by
  chunk: any prefix may be all that lands, so use it only where each chunk
  is a complete change. Its error says how many rows committed, and a caller
  resumes from there.
- SQL text lives in the area's `sql.rs`, declared through `sql!`
  (statements, fragments, and families whose builders take only
  `sql_choice!`, `bool` or `ListLen` values);
  `every_registered_statement_prepares` prepares each against the schema. A
  crate with a `sql.rs` lists it and has a row in that test. A gate
  (`raw_sql_stays_in_sql_files`) keeps raw SQL out of every other file; its
  one permanent exception is the v2 export's bundle builder, which builds
  each statement at run time from the columns the v2 database has. A `sql!`
  block whose statements read a v2 database starts with `schema = V2;` and
  is prepared against the v2 fixture.
- A statement that answers more than one column is read through a `row` in its
  `sql!` block, whose fields the schema test holds to the statement's columns.
  A family's row names its builders (`row Name for family [builder]`).
- `db::time` (`kernel/src/db/time.rs`) says what a stored time is: a row reads
  an `_at` column it turns into seconds as `Millis`, whose decode fails on
  anything but an integer, and the library converts it with `clock::at_secs`.
- SQLite is built with its memory counters off
  (`SQLITE_DEFAULT_MEMSTATUS=0`), in `.cargo/config.toml` and the
  Dockerfile: on every allocation they take one process-wide mutex.
  `persist_schema` holds it.
- Migrations are numbered and forward-only, starting from the v3 baseline
  in `server/migrations/`. One runner, keyed on `user_version`, applies each
  listed file above the stamp in number order, each in one transaction with
  its own stamp; a file whose first line is `-- no-transaction` runs as
  written. A stamp the runner does not expect is refused before anything is
  written, the pre-upgrade backup included. Never edit, renumber or remove a
  migration once it is on `main`, the baseline included (a test pins each
  file's hash): a schema change is a new number. Each new one ships an
  upgrade test. They land on `main` in number order: the runner skips any
  migration below the database's version, so a later number landing first
  loses the earlier one on every database that boots in between.
- A migration that rebuilds a table other tables reference starts with
  `-- no-transaction`, turns foreign keys off around one transaction, keeps
  `rowid`, indexes and triggers, refuses to commit when `foreign_key_check`
  finds more rows than before, and turns foreign keys back on. It never
  renames the old table first.
- Back up with the SQLite backup API, never a copy of the live file, which can
  miss what is still in the WAL.
- New tables follow the schema conventions: a point in time is integer
  milliseconds in a column ending `_at`; a table is `<prefix>_<plural noun>`
  with its owning area's prefix; every table is `STRICT`; a foreign key
  cascades for owned data, sets null for "who did this" and restricts for
  what must outlive its parent, and is indexed (`every_foreign_key_is_indexed`
  checks it); a state column is backed by a Rust enum declared through the
  kernel's `spelled!`, with a CHECK listing exactly its values
  (`every_state_column_lists_exactly_its_enums_values`).
- A person's plays go with their account: `library_play_history.user_id`
  cascades from `auth_users`, and a new per-person table cascades the same
  way.
- How a playback ended lives in `media_playback_events`, written only
  through `media/src/playback/events.rs` (the web player's
  `POST /api/v3/playback/events` and compat stop reports). It sits beside
  `library_play_history` and never counts as a play: no play count,
  scrobble or statistic reads it.
- A person's ListenBrainz history lives in `media_imported_listens`, written
  only by `media/src/history/`: from an export ZIP they upload or, with a
  ListenBrainz link and their opt-in, one asked for through ListenBrainz's
  export API (`export.rs`), then kept current by `listens.sync`, each listen
  once by its time and names. An imported listen is never a play: nothing
  writes `library_play_history` from it, no play count, scrobble or statistic
  reads it (except Your year, only while the person turns on "Include my
  ListenBrainz listens"), and a listen in the same second as one of their
  plays here is not
  kept. Every import write checks the person's `media_history_imports` row
  still reads the same file, so a forget stops an import already under way.
- "Forget my history" (`catalog/src/discover/forget.rs`) deletes a person's
  pick record, how their plays ended, their imported ListenBrainz history
  (its import marked `forgotten` and its jobs cancelled in the same write),
  their Discover activity, their taste and candidate pool, their weekly sets
  (and when their first set began waiting), their Daily Mixes, the playlists
  Discover keeps for their apps and their saved pages, by user id and safe
  to run again. It keeps plays, the library, requests and what the
  person chose themselves: their answers to Discover, their tunings, their
  Later pile, the artists they named, their set day and how far their picks
  go. Every table with a column ending `user_id` is listed in
  `server/forget-coverage.txt` as forgotten, kept (with its reason) or not
  personal, and `persist_schema.rs` fails on one left out.
- A list on rotation is a `catalog_playlists` row named by its row in
  `catalog_rotation_lists`; only its refresh
  (`catalog/src/collections/rotation/`) writes its songs, it is read-only
  on the web and in apps, and it reads only the person's own data.
- A download task row is memory: the copies its landings turned down, the
  storage quota, the upgrade sweep's spacing and which task is newest for
  its ask all read it. Nothing deletes `download_tasks` rows but an
  account's removal; Clear hides them through `cleared_at`, and only the
  Downloads list, its failed count, the bulk retry and the retry pass's
  candidates skip hidden rows.
- Every table has one owning area, listed in `server/table-owners.txt` and
  checked by a test. Only the owner writes and migrates it.
- A read model derived from other tables (a summary table or a column) is
  kept by triggers in the migration that creates it, never by writer code.
  A rule it recomputes lives in one refresh that the triggers and the
  backfill share. A test compares it with the value worked out from the
  source rows after each kind of write. Trigger guards compare OLD and NEW
  with `IS NOT` and fire only when a value the rule reads changed; a guard
  may also skip a refresh that can only add a reason the kept row already
  has, and a delete trigger may skip its refresh while the row's account
  is gone, when a trigger on the account's delete removes all of that
  account's kept rows (SQLite runs a parent's cascades after removing its
  row and before its AFTER DELETE trigger). The tables it follows are
  never written with REPLACE, which removes rows without firing their
  delete triggers.
- Album-artist ownership is `local_albums.album_artist_id` union
  `local_album_artists.local_artist_id` (deduplicated per album, owned live
  albums only), kept in `library_artist_counts` and
  `library_artist_album_credits` by triggers; `local_albums.album_artist_id`
  stays the position-0 primary artist for single-slot fields and sorting.
- A result Discover computes per person is not a read model, and the trigger
  rule above does not apply to it. The taste build and the candidate pool
  are rebuilt whole by their job and written only by `rebuild` in
  `engine/taste_store.rs` and `engine/pool_store.rs`; the weekly set is
  computed once and written only by `weekly_store::keep`, which never
  replaces a week's set; each person's Daily Mixes are rebuilt whole once a
  UTC day by the `discover.mixes` job and written only by `keep` in
  `discover/mixes/store.rs`. Besides these, only Forget deletes their rows.

**Background work and outbound HTTP**
- Loops are cancellable, back off with jitter and re-read settings each
  iteration. A spawned task nobody awaits logs its own failure.
- Every loop runs on the one loop supervisor (`kernel/src/jobs/supervisor.rs`)
  and appears in the admin jobs view. A spawn outside it is listed, with
  its reason, in `server/gates/tests/gates/source_gates.rs`.
- Discover's background work is queued only from
  `catalog/src/discover/due.rs`: `clock_pass` from the demand tick (nothing
  while `DISCOVER_WARMER_ENABLED` is off), `visit` where the page records a
  person's activity, and `queue_now` inside another write. A person's
  Daily Mixes (`discover.mixes`) and the playlists Discover keeps for their
  apps (`discover.app_lists`) are queued there too: the mixes once a UTC day
  and again the day their first pool lands, the app lists after the mixes,
  the weekly set and a section switch save. Who is due a
  taste build, a pool build or a weekly set is decided in
  `engine/schedule.rs`, which only those first two ask. A person's
  ListenBrainz history jobs (`listens.import`, `listens.sync`) are queued
  only by media's own due rule (`media/src/history/due.rs`), which
  `clock_pass`, `visit` and the Profile's history routes call, and by an
  upload or a running step.
- Spotify sync (`acquire/src/spotify_sync/`) is one job kind keyed per
  playlist, queued only by its due tick, its switch, a grant decision, a
  Spotify reconnect, the import route and a kept album (below). It reads a
  playlist's songs only when its `snapshot_id` changed or once a day (Liked
  Songs: newest first, to the first page holding a song already taken),
  adds what is new in one write with its row in
  `catalog_playlist_source_songs` (at the end; Liked Songs at the top), and
  never removes, reorders or adds a song twice. A plain user's sync
  requests nothing until an admin approves that playlist's grant, though
  it still looks for its songs' albums; a pass requests at most 25 songs,
  looks for at most 25 albums and reads MusicBrainz to file at most 25
  songs, waits on a full quota, and never asks again for a song it
  followed up. It does not read Discover's feedback:
  the songs are a person's own choice.
- A worker that hears a busy database puts its job back and tries again
  later. Busy never spends an attempt or marks work failed.
- Durable operations are SQLite state machines with idempotency keys and
  startup recovery. A restart neither forgets work nor repeats destructive
  work.
- A queue or outbox is a job kind on the kernel's jobs table
  (`kernel/src/jobs/queue/`), claimed and recovered by its one module. A new
  queue never writes its own lease code. A job runs at least once: its
  handler is safe to repeat.
- HTTP clients come only from the factory in `server/kernel/src/http_client.rs`.
- One way out to the internet. Every call to a service the user does not
  run (metadata providers, Spotify, plex.tv, HIBP, OIDC discovery, GitHub,
  Newznab indexers, anything new) goes through its client in
  `server/providers/`, whose executor owns pacing, retries and
  `Retry-After`, with a row in `rates.rs`. No area builds its own request
  to the internet. Services the user runs keep one client each, built from
  the factory, with no rate limiter: media servers through
  `ConnectionResolver` (below), and slskd, SABnzbd, NZBGet, Lidarr, Prowlarr and
  Deemix through their client in acquire, sharing `acquire/src/http.rs` for URL
  joining, retries, capped reads, status mapping and JSON decode. The caller always states its priority
  (a person waiting is user priority, background work is background);
  there is no default. slskd, Prowlarr and Newznab API calls follow a
  redirect only on the same host and port and never from https to http
  (the factory's `same_host_redirects` and `same_host_redirect`), so their
  keys go nowhere else; an NZB link and its redirects follow the grab hop
  rules (`check_web_url`, `web_hop`, no credentials, no https-to-http
  downgrade, no public-to-private hop, and never handed to `addurl` when
  refused).
  Deemix has no sign-in of its own and some of its routes crash it: its
  client (`acquire/src/deemix/client.rs`) calls only the routes listed
  there, follows no redirect, and never stores a Deezer sign-in, only
  reusing the one Deemix saved.
- Keep 401/403, 404 and 400 distinct. Raw transport errors never reach a
  response.
- A client for a user's media server (Jellyfin, Navidrome, Plex) is built
  only by `ConnectionResolver::client` in `media/src/remotes/`, over the one
  resolver bootstrap builds, and talks through `RemoteHttp`. API reads a
  person starts share a small per-source bound; images, streams and
  background work stay outside it.
- LAN services (slskd, SABnzbd) get no rate limiter. Public APIs follow the
  one rate table in `server/providers/src/rates.rs`, which the limiters are
  built from; each row carries the date and source it was verified against.
  `server/gates/tests/gates/providers_gate.rs` refuses a rate written
  anywhere else, an HTTP client in a provider file and a priority nobody
  chose.
  Change a limit only after re-verifying it against the provider's docs.
- Pace per install is not enough. MetaBrainz counts the total across every
  install, so ListenBrainz and MusicBrainz reads are cached for as long as the
  data allows, background work never refetches what a kept row can answer, and
  a user's chosen source is asked first, the other only when it cannot answer.
  A change that adds calls to them says how many a day, for one active install.
- Background reads to ListenBrainz and the official MusicBrainz service made
  for Discover, a person's history import and sync included (through media's
  `ReadBudget` port, which catalog's `KeptFacts` implements), are counted by
  day in `catalog_background_read_days`, only when a request goes out, and
  stop once the day reaches `facts::plan::ceiling`: 60 plus 30 for each
  person seen in seven days, at most 300, and none while nobody was seen.
  "Is this person active" is `droppedneedle_auth::sqlite::seen_since`, and
  nothing else reads those columns for it.
- New releases from a person's artists are cut from one install-wide feed:
  ListenBrainz's sitewide fresh releases of the last 90 days, read with no
  token by the `discover.fresh_feed` job
  (`catalog/src/discover/listening/fresh.rs`) at most twice a UTC day and
  kept in the provider cache under one key. Nothing reads fresh releases per
  person, and readers never dial out.
- Every "similar to" list reads one answer per artist from
  `catalog/src/discover/listening/similar.rs`: ListenBrainz labs'
  co-listening list, kept in `catalog_artist_neighbours` with each
  neighbour's count in `catalog_artist_listeners`, ordered by score over the
  neighbour's listener count to `FAME_EXPONENT`. No list is ordered or cut by listen counts
  alone. A failed labs read rests labs in the ListenBrainz client, so a pass
  stops at its first failure.
- The User-Agent is `DroppedNeedleApp/v<version> (<contact>; <site>)`, the form
  MetaBrainz's gateway matches. Never change it, or send another name to get
  past a refusal, without asking the provider first.
- The limits, from `rates.rs`, with the day each was last read at its source
  ("theirs" is a published limit we must keep, "ours" a pace we chose where none
  is published). `server/tests/server/providers_rates.rs` holds this table
  to `rates.rs`:

  | Source | Keep to | Basis | Last read |
  |---|---|---|---|
  | `musicbrainz` | 1 a second, no burst | theirs: about 1 a second per address, 503 past it | 2026-10-18 |
  | `brainzmash` | 10 a second, one in flight | ours: no published number, cools down on 429 | 2026-10-18 |
  | `musicbrainz-mirror` | set by the admin; a public host uses the `musicbrainz` row | ours | 2026-10-18 |
  | `listenbrainz` | 1 a second, no burst | theirs: at most 1 a second, 429 past it | 2026-10-18 |
  | `lastfm` | 1.5 a second, burst 3 | theirs: 2 a second average over 5 minutes and 50000 a month; held at 1.5 a second | 2026-12-01 |
  | `audiodb` | 30 a minute, held at 0.48 a second | theirs: the shared key is banned if over-used, never raise it | 2026-10-18 |
  | `audiodb-premium` | 100 a minute, held at 1.6 a second | theirs | 2026-10-18 |
  | `audiodb-media` | 5 a second, burst 2 | ours: no published number | 2026-10-18 |
  | `acoustid` | 3 a second, no burst | theirs | 2026-10-18 |
  | `coverartarchive` | 10 a second, no burst | ours: no published number, 503 past it | 2026-10-18 |
  | `wikimedia-api` | 4 a second, one in flight | theirs: below 5 a second, one in flight | 2026-10-18 |
  | `wikimedia-media` | 5 a second, two in flight | theirs: two in flight; the pace is ours | 2026-10-18 |
  | `discogs` | 25 a minute, one every 2.4 seconds | copies of their spec: the official page refused the fetch | 2026-10-18 |
  | `itunes` | 20 a minute, held at 0.3 a second, burst 2 | theirs: approximate | 2026-10-18 |
  | `deezer` | 5 a second, burst 5 | ours: half the 50 per 5 seconds a third party cites | 2026-10-18 |
  | `lrclib` | 1 a second, no burst | ours: a volunteer service | 2026-10-18 |
  | `youtube` | 1 a second, burst 2 | theirs: 100 searches a day; the pace is ours | 2026-10-18 |
  | `github` | 50 an hour, burst 10 | theirs: 60 an hour unauthenticated | 2026-10-18 |
  | `spotify` | 2 a second, burst 5 | ours: no published number, 429 past it | 2026-10-30 |
  | `plextv` | 1 a second, burst 5 | ours: no published limit | 2026-10-30 |
  | `newznab` | 1 a second, burst 5, per indexer | ours: each indexer also reports its own daily caps, which the client holds to | 2026-10-30 |
  | `hibp` | 5 a second, four in flight | ours: no limit on Pwned Passwords | 2026-10-30 |
  | `oidc` | 10 a second, burst 20 | ours: no published number | 2026-10-30 |
  | `ticketmaster` | 2 a second, no burst | theirs: 5 a second and 5000 a day | 2026-10-18 |
  | `skiddle` | 1 a second, no burst | ours: no published number | 2026-10-18 |
  | `open-meteo` | 2 a second, no burst | theirs: under 600 a minute | 2026-10-18 |
- Addresses of outside services that are fixed in code live in
  `bootstrap::Outbound`. `Outbound::live()` is the only production source:
  never read one from the environment or from settings.
- The setup guide (`/settings/setup`) only suggests. It asks only the names
  and ports in `bootstrap::Outbound`, through the factory's `lan_probe`
  client: one fixed GET each with no key, cookie or sign-in, no redirect,
  three seconds in all, read through `read_capped` into typed shapes, and
  only to private or loopback addresses. It reads folder listings without
  opening files or following links, and checks each suggestion with the code
  the save uses. Nothing from an answer becomes an address or a setting: it
  fills in the forms Settings shows, and only each form's Save writes.
- Treat every outside server as hostile, the user's own media server and
  download client included. Read a response body only through
  `http_client::read_capped`, or `read_capped_to` for a file too large to
  hold in memory (the provider executor's `download`, which streams it to
  disk under a cap). Never join a value from a request or from a
  server's answer into an outbound URL as text: validate it and build the URL
  from the parsed base. Relay a server's bytes only under a content type of
  ours from a short allowlist, with `nosniff` and a sandbox policy. A path a
  download client or plugin reports is read only from inside that client's
  folder, and a file in the import folder only from inside it: a
  downloaded or import-folder file is copied or removed only through
  `acquire/src/landing/confine.rs`, which opens it beneath the folder's
  real path one component at a time and never follows a link. That
  opener is the kernel's one no-follow opener (`kernel/src/beneath.rs`),
  which local cover art and the scan's folder images also read through.
- Response security headers are added in one place,
  `server/src/security_headers.rs`: the web UI's content-security policy, a
  "nothing runs here" policy and `nosniff` on every other native response,
  and `Cache-Control: no-store` on any `/api/v3` JSON answer that sets no
  cache rule of its own. A route sets its own policy only to be stricter.
  Compat responses are left alone.
- Any user-supplied cover address that other users' browsers load (playlist
  entries, now-playing presence and shared YouTube links) is kept only
  through `entry_cover` (`kernel/src/entry_cover.rs`): one of
  DroppedNeedle's own image routes, cut to start at `/api/v3/`, or https on
  its short list of art hosts. The playlist and YouTube stores apply it on
  every write and read of stored rows, and `PresenceRegistry` applies it on
  every presence write; anything else becomes no cover. A host goes on that
  list only as an exact name or a suffix only that service owns.
- Custom Home cards (`app_custom_cards`, `app_custom_card_state`,
  `app_card_feeds`) are reusable rows owned by `[app]`; a shared house layout
  may reference only `scope = 'house'` snapshots, never a user's mutable
  personal card.
- Code cards run only inside the sealed runtime page
  (`/api/v3/custom-cards/runtime`, `sandbox="allow-scripts"`, never
  `allow-same-origin`, `connect-src 'none'`, fixed-height plates with zero
  iframe self-resizing) over a per-card `MessageChannel` enforcing declared
  manifest capabilities, user click gestures on actions, parent CSP
  enforcement, and `custom_cards.code_cards_policy` (default `admins_only`:
  admins author, everyone sees `scope = 'house'` cards, `off` stops all).
  That page (`server/src/cards/runtime.rs`) and the plugin panel page
  (`plugins/src/panel.rs`) are the two routes that set their own policy with
  `script-src 'unsafe-inline'`: each is sandboxed to an opaque origin with
  nothing to connect to, so neither runs as the app.
- External data for cards comes only through admin-allowed `publisher`
  plugin routes (`[[route]] cards = true`) or admin-configured named
  read-only feeds (`app_card_feeds`, slug-only lookup, encrypted secret
  header via `Crypto`, explicit `allow_lan` split blocking cloud metadata
  and public-to-LAN bounces, 5 s deadline, 256 KiB cap, server-side JSON/RSS
  parsing via `quick-xml`, `Unavailable::CardFeed`, in-memory singleflight
  TTL cache `>= 60 s`). A feed is fetched only by the factory's
  `card_feed_public()` (`allow_lan` off) or `card_feed()` (`allow_lan` on)
  client, both with redirects off and `.no_proxy()`, and
  `providers_gate.rs` lists the feed files that may call them.

**Config and dependencies**
- Deployment values come from the environment only through `AppConfig::load`,
  except `PATH` and the proxy and certificate variables passed through to
  child processes (plugins, ffmpeg).
- Runtime-editable settings are typed sections stored in SQLite
  (`config_sections`, through `runtime_config`), never new env vars. The
  server reads `config.json` once, at its first start on v3, and never
  again. A start never mints an encryption key over a database that holds
  settings or accounts.
- A service holds a live handle (`Live<S>`) to its settings section, never
  a copied value; `server/gates/tests/gates/source_gates.rs` keeps the store
  itself to the composition roots and the settings writers. A setting
  nothing reads is a bug (`settings_readers.rs` checks every stored field
  has a reader). A section's get and put routes come from one table,
  `server/src/settings/registry.rs`; only bespoke routes are hand-written.
- A section that cannot be read never acts as its defaults where that would
  change what is downloaded, approved, kept, deleted, identified, placed,
  streamed or which outside server is called: the work it controls waits
  (a loop skips its pass, a request answers an honest error, a landing
  holds), logs once per revision through `Live::read`, and resumes when the
  section is saved again.
- Secrets are masked by default, saved with mask-means-keep, never logged.
  A decrypted section is a `Plain` value, which cannot be serialized, and a
  secret the store opened refuses to serialize at run time. One mask,
  `SECRET_MASK`, on the server and in the web UI. Each settings section is
  listed once in `runtime_config/registry.rs` and declares its save effects
  there.
- The audio stack is decided: lofty behind its save wrapper, symphonia,
  rusty-chromaprint, ffmpeg for transcoding, tract-onnx for sound analysis
  (`MSD_musicnn`, our own export of musicnn's ISC-licensed checkpoint, built
  into the binary, checked by its SHA-256 and never downloaded), no WMA.
  The image's ffmpeg is a slim LGPL-only build: a new codec goes on its
  lists in the Dockerfile with a transcode in
  `server/scripts/e2e-container.sh`. Unrelated tags survive every mutation.
- Prefer a healthy, maintained crate over home-made parser, crypto or retry
  code. New licenses and advisory ignores are reviewed edits to
  `server/deny.toml`, with the reason beside them.
- The image carries `LICENSE` and notices written at build time for every
  crate the two binaries link (`server/about.toml`) and every package in the
  web UI build (`frontend/scripts/notices.mjs`), in
  `/usr/share/doc/droppedneedle/`. A license `deny.toml` allows also goes on
  `about.toml`'s accepted list, and a crate whose package holds no license
  text gets a clarification there.

**Library management** (product rules, not up for debate)
- Scanning and identification never write music files.
- Every file mutation (tags, artwork, names, paths, Undo) goes through the
  staged publisher in `server/library/src/publish/`. No shortcuts.
  `server/scripts/library-file-gate.sh` (in `make check` and CI) refuses a
  rename, copy, link or remove in `library/src` outside `publish/`, except
  the lines it lists with their reasons.
- Single-write import coordination: `TypedLibrary` keeps independent per-aspect
  import switches (`import_write_tags`, `import_embed_artwork`,
  `import_external_cover`, `import_move_sidecars`) separate from the import
  naming script and decoupled from `LocalMetadata`, and coordinates with
  automatic Library Management so imports write once.
- Existing-ancestor folder casing: imports and library management canonicalize
  destination ancestor directories through the single shared helper
  `publish::paths::canonicalize_existing_ancestors` (adopting unambiguous
  existing case- or Unicode-folded plain directories, failing closed on
  symlinks, non-directories, forbidden `.recycle`/`.droppedneedle-*` folders
  and twin folders, and preserving single-album case-only directory renames in
  management), while `InFlightRegistry::try_claim_with_ancestors` serializes
  conflicting concurrent ancestor casings.
- Unmatched local-tag management: manual organization and the tag editor
  operate on unmatched albums through the synthetic `local:<album_id>` manifest
  in `library/src/management/custom.rs` without minting fake MusicBrainz IDs;
  automatic runs skip unmatched albums unless `unmatched_albums` is
  `local_tags`.
- `already_organized` tracks scanned folder covers via
  `library_track_management_state.applied_folder_artwork_hash` (recorded from
  written external cover `blob_sha256` or current folder hash, and advanced on
  zero-artwork wide previews only when the profile matches and tracks local
  folder art); unmatched (`local:`) albums load scanned folder covers strictly
  through `kernel/src/beneath.rs` (`open_file_beneath`) after validating
  track-folder membership and rejecting recycle bins.
- Inline publish freshness and cache carry-forward: `commit_bundle` refreshes
  `local_tracks` inline, updates `library_folder_digests` and live
  `WatcherState` after cleanup, and carries forward
  `library_loudness_measurements` and `library_sound_analyses` across pure
  moves and `AudioDigest`-verified tag writes.
- Safe tag healing and swap placement: intra-album track swaps and shifts stage
  through `.swap-bak` / `SwapSource` before `RENAME_NOREPLACE`; opt-in
  `normalize_tags` requires `AudioDigest` verification and stores header-only
  raw bytes in `UndoDir`.
- Pure ID3v2.3 MP3s stay ID3v2.3 on single-valued writes (`Isrc`/`TSRC` and
  `IPLS` people credits included), and upgrade automatically to ID3v2.4 with a
  preview warning whenever the existing tag is mixed or a write sets more than
  one value on a text or `TXXX` frame other than `TSRC` (refusing cleanly if
  unmovable `LINK`/chapter frames block upgrade).
- Manual Apply uses the exact sealed preview and rejects stale state.
- A preview that was never applied loses its plan items a day after it
  expires; its job, snapshot and History stay.
- A publish is checked against its own rows: each track's root, path,
  availability, stat revision and album, and the album's and track's
  identity (revision and ids), before staging and again inside its commit.
  The catalog revision is a change counter, bumped by every commit that
  changes catalog rows and never compared (a plugin's added file or its
  take-back changes none, so it skips the bump). A write that changes
  catalog rows bumps it inside its own transaction through
  `catalog_revision::bump_catalog`. It is also the high-water mark album
  match revisions start above: a new or moved match row takes one past it,
  and a removal first raises it to the row's revision (`raise_catalog`,
  never lowered), so an album never sees one of its revisions twice. Event
  loops wait on the lane's commit counter (`Db::commits`), never a timer.
- The web UI lists an album only while it is live and has files: one
  definition, `owned_album!` in `library/src/identity/sql.rs`, which every
  list, count, Check albums and Copies read. A removed album leaves the
  lists at once and comes back through Put back; every album still opens
  by its id.
- An admin may forget a live album with no indexed files once nothing of
  it can still be put back from the recycle bin and no scan, unsettled
  publish write, live work or surviving album's custom edition references
  it, through `library/src/removal/forget.rs`: album hearts and ratings
  move when both are accepted on the same release group as a live copy,
  plays stay unlinked from the forgotten rows, playlist entries are
  unlinked and keep their song details so they can link to a live copy,
  disk is never touched, and the album and track rows are deleted. The
  repairs loop prunes empty duplicate copies the same way when both are
  accepted on the same release group, none of its tracks are excluded and
  no retag is open, after a day missing or once its library folder was
  removed.
- Automatic work needs an enabled root, the matching trigger, an accepted
  exact MusicBrainz release or a custom edition a curator chose for the
  album where the folder's settings allow it, and a track mapping for every
  affected file.
- Never overwrite an occupied destination automatically, never follow a
  symlink inside a library folder or a bin (a link can lead outside it),
  never treat Undo as a rollback of later external edits. The paths an admin
  sets (a library folder, the recycle bin path) may themselves go through
  links; only what lies below them is checked for links. A library folder
  that is not there takes no file changes (work a restart left unfinished
  there waits until it is back), and neither does one reached through a
  link whose real folder is, holds or sits inside another library folder.
  The one other link followed is a library folder's `.recycle`, and only
  once its target is checked to lie outside every library and download
  folder.
- One exception to "never overwrite", opt-in per profile: with "Use the
  edition's archive cover" on, a run may replace the single `cover.*` in an
  album's own folder with the Cover Art Archive's front for an accepted
  exact release not marked "Looks wrong". It does so only through the
  publisher's replace, never in a folder shared with another album. The
  old file goes to the recycle bin, and Undo and Restore originals put it
  back.
- A configured recycle bin that cannot be reached makes removals and
  upgrades wait; files never fall back to a library folder's `.recycle`
  while it is down.
- The configured recycle bin is known by the marker file the app leaves
  in it on first use. A bin path with a record but no marker in its
  folder (a share not mounted leaves an empty folder) is not there, and,
  before it is marked, neither is a folder holding no entry folder while
  the journal has copies in it or v2 used the path (the upgrade records
  it): removals and upgrades wait, and only an admin accepting the folder
  marks it.
- A removal sends the sidecars matching the folder's Library Management
  patterns (the default list while none is set up) to the recycle bin
  with the music, and Put back brings them home. One named like a removed
  file goes only while no other music file of that name stays in the
  folder, on disk or in the catalog; the folder's others go only once no
  music is left below it. Folders a removal leaves empty are removed up
  to the library folder, each only while empty, never through a link,
  never one holding other music and never under a library folder that is
  not there; Put back makes them again. A put-back that is not done holds
  only the bin copies of the removal rows it puts back, or, where its
  plan can't tell, the copies it might use.
- "Never overwrite" is enforced by the operating system call that places the
  file, not by a check made before it. A library on a filesystem that offers
  no such call still works and shows a warning.
- A managed write keeps the file's permission bits, and its journal row is on
  disk before the file moves.
- A recycle bin copy is deleted only when the identity recorded when it
  landed in the bin (device, inode, size, mtime, ctime) still matches, or its
  bytes match the plan hash. Anything else is kept. The one exception is an
  entry folder no journal row names (every entry v2 left): it is deleted by
  the date in its name once the retention is up or an admin empties the
  bin, as v2 did, only at the top of a library folder's `.recycle` or of a
  marked configured bin, and only while the folder holds nothing but plain
  files.
- A scan judges a track gone (walked past) in one place, `walked_past!` in
  `library/src/scan/sqlite_store/`, and never under a folder the run refused
  as a link (`refused_scope!`, a rule's scope or a link the walk met with
  rows under it: a folder replaced by a link keeps its tracks and they do
  not count toward the mass-missing guard), and never while a publish
  journal row naming it is open, needs attention and is not marked handled,
  or was written after its scope's walk began (marking one handled counts as
  a write). A scan writes no row for a file whose track such a row names
  (open or written after the walk began), whose path such a row moved a file
  away from, or whose path an open row, or a move that needs attention and
  is not marked handled, is placing a file at. A trigger on the journal
  stamps that revision, so no write can skip it.
- A track a scan judged gone continues into a track an earlier scan read
  only in the run end's late pass (`scan_end_continue_moved`): the match
  `find_moved_track` makes, unambiguous both ways and timed by
  `release_join::judge`. It reads rows already missing and never judges a
  track gone.
- A publish records each folder it makes, durably, right after making it and
  before anything is written into it. An unwind, forward or after a crash,
  removes exactly those folders, deepest first and only while empty, and
  never a folder that existed before. A completed removal is not an
  unwind: it does remove the empty folders it leaves, ones that existed
  before included.
- An empty Vorbis comment (`NAME=`) is not kept: it reads as absent and a
  write drops it. It is the one exception to "unrelated tags survive".
- A file with no album artist tag is filed under "Various Artists" when it
  is flagged as a compilation, else under its artist without a
  "feat."/"ft."/"featuring" part (`untagged_album_artist` in
  `library/src/scan/naming.rs`). A file whose stored row already holds its
  plain artist tag as the album artist (filed by the earlier rule, v2's
  rows included) keeps that rule, so no album splits or rekeys when its
  files are read again.
- Publisher phases keep their crash-injection tests. Archive extraction
  rejects traversal and links, and enforces size limits.
- Acquire replaces no file on an album tagging would refuse (the same
  check), or on an album with no match whose files' tags name different
  groups. The new file is held and the old stays. Only a person importing
  that held file passes the check; the quality comparison still runs.
- An upload or an import-folder album that identification cannot place on
  a release (no album found, or tags naming an album the files don't fit)
  goes in as a local-only album. It goes in only when every file names
  one album and album artist by the scan's rules, from the tags or else an
  `Artist - Album` folder, and the library has no live album of that
  name, release or release group (the tags'); otherwise it is held. It is
  filed by the import naming script from those names, keeps its tags as
  they came, replaces and joins nothing, and has no match and no flag;
  the commit that adds it offers it to identification. A download that
  does not fit its request is never placed this way.
- A download's edition mode is explicit (`EditionMode::AnyOfGroup` vs
  `EditionMode::Pinned` on `TaskPlan` and `JobPayload`). Default 1-click
  album downloads, non-upgrade downloads over an automatic `BestFit` library
  match, and upgrades of a copy with no settled release run in `AnyOfGroup`:
  the chosen release is tried first as a preference, any official release of
  the same release group is accepted, and another group is refused. `Pinned`
  applies when a person explicitly picked an edition, when the library holds
  a copy whose edition a person chose (`Manual`, including v2 pins), or when
  the download fetches for or upgrades a copy with a settled release ("Get
  missing tracks", upgrades). When a `Pinned` album download lands tagged as
  another pressing of the same release group whose MusicBrainz tracklist has
  the exact same track count and canonical recordings as the pinned edition,
  landing accepts and retags it to the pinned edition (holding if
  `import_write_tags` is off, the format is not writable, or the destination
  folder keeps its own tags under `EffectivePolicy::LocalMetadata`); genuine
  tracklist or recording mismatches hold when the attempt was picked by a
  person (`picked_by_person && attempt_pinned`) and fail over without
  quarantine when automatic. Legacy `plan_json` rows without `edition_mode`
  preserve `planned_album` and `is_for` pin guards and fall back to
  `release_preferred` (absent = pin).
- Files that land for a release the library holds join its copy when
  acquire names no copy and none of the files replaces a track, chosen
  once in library import planning whichever way they came: a live copy on
  that release whose match is accepted or a person's, holding none of
  their tracks, first a person's choice and then the oldest. A copy on
  another edition, a guess, a custom edition, or a copy with no files is
  not joined.
- The import folder (`acquire/src/import_folder/`) is one admin-set folder
  that is not, holds no and sits in no library, recycle bin, download or
  app folder; a pass that finds it overlapping one, not writable, or
  cannot tell, does nothing. It takes an album folder only once nothing in
  it has changed for 3 minutes (names starting with `.` are never taken),
  one album at a time, never while a scan runs, through drop import's
  steps; an album identification cannot place goes in local-only. A file
  (music or sidecar) leaves the folder only once the publish journal
  holds its exact bytes for its item, hashed beneath the folder and
  unchanged up to the unlink. Its work belongs to no user: its jobs and
  held entries have no owner, only admins see and act on them, and only
  while that folder is still the import folder.
- Loudness the server measured lives in `library_loudness_measurements`,
  written only by the library's loudness loop (`library/src/loudness/`),
  which reads files beneath their library folder, never writes them and
  gives way to scans. A row counts only while its stat revision equals its
  track's. The web player gets levelling numbers only from
  `GET /api/v3/library/tracks/{id}/loudness`, measured first, tags second,
  and an album's loudness is worked out there from its tracks' rows, never
  stored.
- Sound analysis (`library/src/sound/`: storage, the loop and search;
  `sound/src/`: the audio preparation and the ONNX model) is an admin's
  opt-in, off by default. It reads only the library's own files, beneath
  their library folder through the no-follow opener, never a preview, a
  stream or other music the library does not hold, and never writes a
  file. Its rows live in `library_sound_analyses`, written only by
  `library/src/sound/`: a row counts only while its stat revision is its
  track's, and carries its analysis version, bumped when the model or the
  audio preparation changes; a new version's rows replace the old only
  once they cover every indexed track under a library folder, and a read
  takes one version. It gives way to scans, to the loudness loop while it
  has files due that it can read, and to anyone playing through a
  transcode. A sound vector is never a track's identity: nothing merges,
  links or de-duplicates tracks by it (a list of similar tracks may still
  leave out a near copy), and only `library/src/sound/` reads its table
  (`source_gates.rs`, `nothing_joins_tracks_on_a_sound_vector`).

**Identity** (product rules, not up for debate)
- An edition a person chose is the album's identity; a v2 pin carries as
  one. Reads of identity have two tiers. Usable (a row exists) serves pages,
  playback and compat. Accepted (a release, no match flag, no custom
  edition) serves proof, merges and retag joins. Ownership is one
  definition, `owns_group!` in `library/src/identity/`, which the catalog
  and acquire share. An album owns a group through its row, unless the row
  is a guess flagged `NAMED_GROUP_DIFFERS`. It owns one through its files'
  tags only when it has no row and no match flag, or holds such a guess, and
  no file names another group. A match taken off, withdrawn or undone, or a
  finished identification that found nothing, is never brought back by tags.
  A landing never clears a person's detach or a `NAMED_GROUP_DIFFERS` flag.
  The accepted tier, the match flags and a track's recording id (its row's,
  else its tags') are named once in `library/src/identity/sql.rs`.
  `source_gates.rs` holds these reads.
- Manual and imported identities survive rescans and moves. An imported
  match that names a release group but no edition may gain one edition of
  that group, at most once, when identification confirms the files fit
  it; it keeps its source and its group, never takes a guess, and is
  listed in the album's history with an Undo. Automatic ones stay
  revisable and retract on contradiction.
- A match a person took off, or an automatic edition an admin undid with
  nothing to go back to, stays off: the album keeps its `DETACHED_BY_PERSON`
  or `AUTOMATIC_EDITION_UNDONE` flag (`declined_flag!`), and identification
  leaves it alone, whatever its files do, until a person picks an edition or
  asks it to look again (a `manual` job). An undo that leaves no match marks
  the album `AUTOMATIC_EDITION_UNDONE`, whatever flag it puts back.
- An album whose last identification found nothing, or only guessed, is
  looked at again by itself: 1, 3, 7 and 14 days after its last look, then
  every 30 days, as backlog work. At most 20 backlog looks are queued in
  any 24 hours, restarts included, so a large library waits at that
  ceiling. A person's choice, a declined album, a custom edition and an
  album with a job in Attention are left alone.
- Automatic artist reconciliation needs provider proof, never name
  similarity alone, with one rule for the same name. Two live records whose
  names have the same `artist_name_key` (`library/src/scan/naming.rs`:
  capitals, spacing and the accents of Latin letters, nothing else) are one
  artist unless something says otherwise: two MusicBrainz ids among them (a
  link, the files' ids or a current proof), a record whose own ids
  disagree, or an admin's distinct mark. A credit with no id goes to the
  record its exact name and sort name key to, else to its same-name
  record, and never makes a second one. Same-name records join at scan end:
  plays, favourites and ratings move, the old id stays an alias, and the
  join is in the merge history with an Undo that puts back what has not
  changed since and marks the records distinct. Sentinels, Various Artists
  rows and the names "Unknown Artist" and "Various Artists" are left out.
  Records MusicBrainz says are different stay apart, and the web UI shows
  each one's MusicBrainz disambiguation where they share a name.
- One exception: proof for the album (an accepted MusicBrainz release ID or
  a stored album-level provider-proof row) may stand in for proof on every
  credit when no provider proof contradicts it and the credits are not
  composite or ambiguous.
- Any other record a scan empties without provider proof is never merged by
  itself; when a scan recorded the move and it holds a favourite, rating or
  play, it is listed in Duplicate artists.
- A second exception: at the upgrade, a carried v2 row named exactly "Unknown
  Artist" merges into the built-in one when it has no MusicBrainz link other
  than a special-purpose id and no source link, nothing names a real id at any
  of its credits or proofs, every credit it holds is under that name, and an
  admin has not marked them distinct. Any other such row stays, and the
  upgrade report names it.
- Retired IDs stay as aliases.
- Every artist merge goes through `retire_artist` with a `MergeBasis`
  built in `corrections/merge_basis.rs` from rows read in the same
  transaction; the merge history shows each basis. Only a same-name join
  keeps an undo record.
- Setting or clearing an artist's link by hand never starts a merge; when
  it would, it is refused and the records are merged by an admin.
- MusicBrainz's special-purpose artist ids (Various Artists, unknown and
  the like) are never proof and never key an artist row.
- A release group that every file's tags name, or that a revisable match
  names without a release, is searched first and wins a close call. A
  release outside it is only ever an unconfirmed guess, and stays one
  until a person confirms it or the files' tags name its group. An
  automatic match withdrawn on contradiction keeps an undo.
- A song request takes the song from any edition of its album: a file
  tagged with the album's group and carrying its own recording id, in a
  format whose tags the import writes. It adds the song and never changes
  the album's identity. An upgrade still needs the album's edition; in a
  folder that keeps its own tags the song keeps its edition's tags and
  joins the album's copy on the album's edition.
- A 1-track single album download (`download_type == "album"` whose release
  group has a 1-track release) ranks standalone single folders ahead of tracks
  sitting inside a parent album or EP folder, while keeping parent-album copies
  eligible (fetching only the paired file). Landing accepts that single track
  from a non-compilation parent album or EP by the same artist when artist,
  title, and proof (matching recording MBID, matching ISRC with length within
  10 s, AcoustID confirmation, or clean untagged title + artist + length within
  10 s with no conflicting recording MBID) agree, and retags it as the single;
  it holds as `AlbumVersionOnly` if `import_write_tags` is off, the format is
  not writable, or the destination folder keeps its own tags
  (`EffectivePolicy::LocalMetadata`). Single-track requests
  (`download_type == "track"`, including a song resolving to a multi-track
  single) keep the existing `AlbumVersionOnly` hold.
- Two live copies whose accepted match names the same release, sharing no
  release track or recording, every file of both placed on a release
  track, neither grouped by hand (a manual merge locks its moved files
  without marking the receiving album grouped by hand, unlike a split or
  track move), kept apart by a person or by an undo, or hands-off unless
  both are, join immediately when an accepted edition is chosen, confirmed,
  placed or automatically sealed (with a scan's end as the backstop), the
  joined files locked to the album that keeps them.
  Catalog only, listed in the album's history with an Undo that brings the
  copy, its files and its match back and keeps it apart; hearts, ratings,
  plays and playlist entries stay. A locked file whose tags now give the
  key its album's other files were retagged to counts as retagged with
  them: it stays on its album, and the album follows the retag.
- Edition tie-breaking within the cohort prefers a complementary live
  accepted sibling copy in the same release group (loaded strictly from
  local SQLite, 0 extra MusicBrainz calls) when the files fit cleanly with
  no overlapping tracks or recordings, no contradicting tags and every
  known track length within 2 s, and applies a 2 s mean track-length grace
  band (max 3 s per track) before saved edition preferences.
- A file whose release id names a release, but whose recording and track
  ids are on none of its tracks, is matched by its ISRC when a track of
  that release carries it, the title fits, and the length is within 10 s
  (the track number when a length is unknown). Its ids are treated as a
  tagging mistake, as a wrong track id is, and such a match is accepted. On
  any other release they still veto, a track id on the release keeps its
  veto, and the ISRC never stands in as proof for the name gate or a live
  or compilation edition. It is tried only when no release fits without
  it, so an album that matches without it matches the same way.
- A release MusicBrainz will not give in a readable form is never
  evidence: identification waits and retries rather than marking an
  album unmatched, and an unreadable tagged release leaves only an
  unconfirmed guess.
- An AcoustID answer that could not be had is never "heard nothing":
  identification and landings wait.
- A curator may use an edition no file fits ("Use anyway"). It becomes the
  album's edition as the person's choice and owns its group, but places no
  file: the files lose any guessed track, and a file reaches a track only by
  a person's match by hand or by its own MusicBrainz ids. Disc and track
  numbers, then file order, only suggest a match; nothing applies a
  suggestion by itself. The album stays flagged
  `CHOSEN_EDITION_FITS_NO_FILE`, not accepted and replaced by no upgrade,
  until its first match, and again when its only match is undone. Automatic
  management waits until every file has its track. The edition's undo takes
  the choice back with every match made on it; files the app wrote meanwhile
  are undone through Library management.
- A person's album hearts and ratings on an album with no files move to
  the copy its release group opens, when both are accepted, that copy has
  files and nothing of the album can still be put back; a rating on both
  keeps the copy's. Plays stay, local-only albums keep theirs, and the
  album's history shows the move.
- Album and track identities, match state and their undo rows are written
  only through `library/src/identity/`; a source gate holds it.
- A playlist entry a file import kept gets an album only by proof, from
  the identify job (`acquire/src/imports/playlist_identify.rs`) through
  the cached `AlbumResolver::resolve_file_album`
  (`acquire/src/imports/spotify_albums.rs`). Names alone are never proof.
  When the file gives an ISRC for one of the album's songs, the album is
  the release group of a release under one of its title forms carrying a
  recording with that ISRC, with no type or track count to break a tie;
  ISRCs that prove two groups leave the album unknown. With no ISRC, or
  ISRCs that prove no group, it is the one group where each song filed
  under that album name and first artist (at most five, in file order)
  has a recording of its title, credited by exact name to the entry's
  artist or its first credit, on an official release of two or more
  tracks under one of the album's title forms; a recording MusicBrainz
  lists under ISRCs none of which is the song's file ISRC never counts.
  In that listing proof, one-track releases, bootlegs, music videos, a
  search that counts more than it shows and a credit that only contains
  the artist's name never count. A found album is written as the entry's
  album and cover only while it still has no source, no file and no album,
  with the recording when only one on that group has the song's title.
- A Spotify sync gets a song's album only by proof through the cached
  `AlbumResolver`; a song nothing proves shows "No album found yet" and is
  looked for again 1, 3, 7, 14 and 30 days after each look, then every 30
  days. It is never requested by name.
- A song a Spotify sync asks for whose album Spotify files as a
  compilation (its type, a "Various Artists" album artist, or MusicBrainz
  groups under that title all typed Compilation or Soundtrack) is asked
  for on the artist's own album when MusicBrainz shows a recording with its
  ISRC there: an official release credited first to the recording's first
  artist with an id that is not special-purpose, in a group typed Album, EP
  or Single with no secondary type. Album beats EP beats Single, then the
  earliest release; a tie, artists that disagree or a credit that can't be
  read leave the song as Spotify files it. It is worked out in
  `acquire/src/imports/spotify_albums.rs` (`pick_own_group`) and written
  onto the playlist entry, whose source row keeps Spotify's album. The
  playlist owner's "Use Spotify's album" puts it back there for good and
  withdraws, as the owner's own ask, what the sync filed for that song
  while it still waits and nobody else asked for it.
  Names never decide it.

**Discover**
- Discover's seed artists come from one function, `weighted_seeds`
  (`catalog/src/discover/queue/seeds.rs`), weighed by `weigh` over the
  person's own plays and imported listens, hearts, ratings, follows,
  playlists, requests, Later pile (each artist as a follow), the albums they
  said they know already (as a heart), the artists they named as ones they
  love (`catalog_stated_artists`) and the accounts they linked themselves
  (ListenBrainz's top artists only while their imported history is not
  current), and read from their taste build once it exists; the library only
  tops up a short list. An artist they said was a phase (a `phase` tuning)
  gets nothing in `weigh` from its plays, imported listens or linked
  accounts' listens; what they chose (hearts, ratings, follows, playlists,
  requests, Later, naming it) still counts, and it stays an artist they
  know. An artist is a seed at `MIN_WEIGHT`, or with `SEED_PLAYS` plays and
  listens while its ratings do not count against it (`Tally::is_seed`). A
  play the person also scrobbled to ListenBrainz counts once, as the play
  (`SAME_PLAY_MS` in `engine/history.rs`). Discover reads a media server
  only through the person's own link (`source_gates.rs`,
  `discover_never_resolves_a_shared_media_server_account`).
- What a person tells Discover (No, Know it already, Not this artist, Not
  now) is one row per person and target in `catalog_discover_feedback`,
  read through the one filter in `catalog/src/discover/feedback.rs` on every
  recommending surface, the Weekly Mix's top-up and auto-requests included,
  which request nothing while it cannot be read. Charts, the library, a
  person's own history, search and an artist's own lists are not filtered.
- The candidate pool (`catalog/src/discover/engine/`) holds only albums the
  album gate offers (below) that the library does not hold and is not
  fetching, and that the person has not played, said no to, marked known or
  put off. A candidate that only sources the person turned off found ("Not
  this source": ListenBrainz's picks) is left out; labs'
  co-listening, the library and MusicBrainz cannot be turned off. A
  new-artist candidate's artist is not one they know (their taste rows, or
  any library artist with a MusicBrainz id, an album of theirs held or not),
  not one they turned down and not a special-purpose id; its album may
  credit a known artist beside it. Owned, fetching, the Later pile and what
  they told Discover are checked again as the pool is read
  (`pool_store::ranked`). A selection (`engine/select.rs`) takes one album
  an artist and is never padded: a short one says why.
- The pool's order (`engine/rank.rs`) is support tilted by the person's
  depth, then artist id: nothing random and no date. A candidate's support
  is the sum, over the person's seeds whose kept similar-artists list names
  its artist, of the seed's weight times the link's strength (co-listening
  with fame divided out, the best 1.0). With two taste groups
  or more, an artist under `HUB_SHARE` of whose support comes from one group
  is left out. The depth (`catalog_discover_prefs.depth`: home ground, next
  door by default, or far out) tilts support by the artist's listeners only
  in the ranking's sort and the pool's order (`rank::tilted`, by
  `HOME_GROUND_TILT` or `FAR_OUT_TILT`; next door is support itself) and
  sets the selection's floors (`Floors::for_depth`). It never changes
  stored support, a reason, a link's strength or `FAME_EXPONENT`. A new
  depth queues the person's pool build in the write that saves it.
- A band-link candidate (kind `thread`, `engine/sources/band_links.rs`) is
  an album by an artist new to the person that one of their seeds' kept
  band links leads to: a member, a band of theirs, another name, or a band
  sharing a member. Band links join the pool after the cut, so they never
  push a co-listening candidate out, and a band link counts toward its seed
  in `strongest_seed`, so `SEED_PICKS` caps a seed across both kinds.
- What may be offered as an artist's album is one gate, `may_offer` in
  `catalog/src/discover/listening/gate.rs`, which every Discover read of an
  artist's albums passes (the pool and its sources, Discover's and Home's
  shelves, radio, the album page's similar albums): an album or EP credited
  to the artist, with none of the secondary types Live, Demo, Compilation,
  Soundtrack, Remix, DJ-mix, Spokenword, Interview, Audiobook or Audio drama
  where its types are known. New from your artists shows every type but the
  last seven (`never_offered`). The library's own lists, search and artist
  pages are not filtered by it.
- A pick's reason is built in one place, `reason` in
  `catalog/src/discover/engine/reason.rs`, from the pick's stored paths
  only: no score, share or rank is in a line or its evidence, and a pick
  whose line would name an artist no longer among the person's seeds is not
  offered. "Why this?"
  (`GET /api/v3/discover/picks/{release_group_mbid}/why`) reads stored rows
  only; `discover_reasons.rs` audits twenty picks against their source rows.
- Each person's weekly set (`catalog/src/discover/engine/weekly.rs`) is
  built from stored rows only by the `discover.weekly_set` job, once a week:
  on their set day (Friday unless they chose another, from 00:00 server
  time) for anyone seen in 30 days, else on their first visit after it. It
  holds up to eight picks from the pool by artists new to the person, which
  their own artists lead to through co-listening or a band link, never a
  service's pick: short, with its reason, when the pool is complete, and
  nothing is written while the pool waits for facts. A pool missing, older
  than the taste build or ordered at another depth than the person's is
  never dealt from; for someone unseen in seven days it is rebuilt only by
  their visit, and an incomplete one counts as final (`not_checked`). A
  linked person's first set waits while their history import is in flight,
  at most six hours from their first Discover visit while it runs. A kept set
  is a record: nothing rebuilds or changes it, a pick's state is read from
  requests, the library, Later and feedback, and a new set day counts from
  the next week.
  A set that cannot be built leaves last week's, and the week answer says
  why.
- A Discover build never drops a section that was good: a section whose own
  reads failed keeps the one the saved page showed (same variant, under a
  week old) and says so in `section_states`.
- Each person's Daily Mixes (`catalog/src/discover/mixes/`) are one mix per
  taste group, built from stored rows by their job and read by the page,
  which builds none. A track found by sound is always a library track; a
  new track is a song from an album the person's pool proposed for that
  group, taken only while a source an admin set up plays what the library
  lacks and the person's own ListenBrainz link answers, and the read of its
  artist's songs is counted in `catalog_background_read_days`.

**Compat, plugins, upgrade, readiness**
- Compat support means the tested matrix and its golden traces, for the apps
  the README lists only, not "parity". Streaming keeps its explicit tests:
  ranges, HEAD, lengths, auth.
- Which Jellyfin routes are public is the one route table in
  `compat/src/jellyfin/router.rs`; every other row is signed in by its
  layer before the handler runs, and the limiter reads the same table.
- `/share/` is the public compat prefix for signed share links
  (`compat/src/shares.rs`, `compat/src/subsonic/share.rs`), open while
  share links are on, whether or not the OpenSubsonic API is. The link's
  HMAC is checked in constant time before any database read, and every
  refusal is the same empty 404.
- The apps' similar songs and instant mix (Subsonic `getSimilarSongs`,
  `sonicSimilarity`, Jellyfin `Similar` and `InstantMix`) answer from the
  library's sound search, library tracks only, with no provider call and
  nothing recorded as wanted, while sound analysis covers nine in ten
  indexed tracks; otherwise, and for a seed with no sound, the album
  artist's tracks as before. The playlists Discover keeps for apps carry the
  `discover-list:` source, are read-only, hidden on the web, and written
  only by `collections/discover_lists.rs`.
- A Jellyfin id is stored in `compat_jellyfin_ids` by compat's fill loop, or
  carried from v2 by the upgrade, and never minted again, a data-key reset
  included. A request resolves ids from that table and never lists the
  catalog.
- A plugin is trusted, unsandboxed code. Nothing runs until an admin enables
  it. `PLUGINS.md` is the public contract: change the manifest, protocol or
  limits and update it in the same branch.
- v2 exports use stable keys (MusicBrainz IDs), never v2 integer keys, and
  never hold plaintext secrets. Rolling back to v2 restores the app and
  database, not files v3 renamed or retagged.
- Never gate "can acquire" on slskd alone: acquisition health is slskd,
  Usenet, Deemix or an enabled plugin download source, answered by one readiness
  value in acquire (`readiness.rs`) that requests, search, the download
  queue and Discover all read. A source counts once it is turned on,
  whether or not it answers right now. A request made while no source is
  ready is held and starts by itself when one is saved. It is never
  refused or lost.
- A request batch (`acquire/src/requests/batches/`) has a source:
  Discover's "Download all" or a playlist's Request missing
  (`acquire/src/playlist_requests/`). Discover's batch list, detail and
  remove read only Discover's. A plain user's playlist press is one
  approval card: one decide call approves the albums ticked and rejects
  the rest in the same write, and the Approvals count counts a card as
  one.
- Every file kept for a person's decision (a held download, an upload
  waiting for review, a file the import folder could not place) is an
  entry in acquire's one held list (`acquire/src/held/`). Copies in the
  app's own folders are kept 90 days and then removed by its prune. A file
  left in the import folder is the person's own copy: it has no expiry,
  the prune never touches it, and it leaves the folder only when a person
  discards it or once the library holds its exact bytes. An entry a
  person is acting on is never removed under them, and a held file is
  only judged gone when the filesystem says it is absent, never on a read
  error. A held file the library could not take is retried by itself
  (`Gate::HeldRetry`); an upload or import-folder entry held with no file
  on a track is placed local-only again instead, from its tags and with
  no identification. That retry never places a file on an album a person
  moved it away from and never adds a second copy. It replaces a library
  copy only to finish an upgrade already decided (`UpgradeBlocked`: held
  because the old copy could not be taken away, such as while the
  recycle bin is down). The rest wait for a person.
- A source outside the download settings, or a format or step the quality
  recipe doesn't list, is never taken by automatic work (picks, failover,
  the search review, the wanted watcher); such a landing is held, one set
  per user and album, discarded once a complete copy imports. A person
  may pick it behind a confirm the server enforces, and only that pinned
  attempt's files skip the range and the recipe (`quality_waived` in the plan
  and `pinned` on the handle); every other landing check still runs.

## Frontend (SvelteKit, Svelte 5, TypeScript)

- SPA only: `ssr = false`, adapter-static, thin load functions.
- Svelte 5 runes only: `$props()`, `$state`, `$derived`, callback props. No
  `export let`, `$:`, `createEventDispatcher` or `any`.
- Code lives by feature in `src/lib/features/<name>/` (`components/`,
  `queries/`, `state/`). Another feature imports only the modules that
  feature lists in `src/lib/features/public.json`; eslint refuses any other
  path into it, and a spec holds the list to the folders and files. Shared
  pieces live in `lib/ui` (the kit), `lib/media` and `lib/shell`, and the
  query core (client, keys, effects, events, persister) in `lib/queries`.
- Data fetching is TanStack Query only, in each feature's `queries/` with
  `get<Thing>Query` hooks. Calls go through the `api` client with URL
  builders and forward the abort signal. Types come from the generated
  contract. Query parameters and DELETE bodies are typed from the contract;
  the client has no untyped request methods.
- Query keys come from factory helpers built on `lib/queries/keys.ts`,
  never inline arrays: `[scope, feature, ...parts]`, with the scope
  (`user:<id>`, `signed-out`, `shared` or `admin`) always first, so a
  user's keys never leak to another. A query is saved to the browser only
  when its `meta.persist` says so, and a query whose answer depends on the
  metadata source carries `meta.provider`, so a source switch drops it.
- An effect that seeds a form from `query.data` guards itself: any change to
  the query re-runs it.
- A small feature's queries are one file in its `queries/` folder; a
  hook names its route, with no alias file. The keys `effects.ts` sweeps live
  in `lib/queries/featureKeys.ts`, so it imports no hooks.
- Change the cache only through `setQueryDataWithPersister` and
  `invalidateQueriesWithPersister`. Mutations invalidate every affected
  prefix, including other features'.
- Mutation hooks are `create<Action>Mutation`; lint refuses another shape.
- What a change invalidates is a named effect in `lib/queries/effects.ts`;
  only that module invalidates. Mutations are built with `createAppMutation`
  and declare their `effects` (`() => []` when they change nothing cached);
  other callers apply effects, never hand-listed prefixes. Server events
  reach the app through one dispatcher (`lib/queries/events/dispatcher.ts`)
  keyed by the contract's event union, so a missing or extra event name does
  not compile.
- A settings form is a `createSettingsSection`
  (`src/lib/ui/settingsSection.svelte.ts`): draft, dirty, save, test and
  mask-means-keep in one place, with the unsaved-changes guard; a tab never
  hand-writes that state.
- Stores hold client and session state only.
- UI: Tailwind v4 with the daisyUI themes and the named colours (muted,
  title, action, paper, focus, edge, line) in `src/theme.css`, no new hex
  colors elsewhere. Build on `src/lib/ui` (`Button`, `IconButton`, `Card`,
  `Input`, `Modal` (a `text-xs`, `text-sm` or `text-base` heading inside
  it reads as a plain Inter label, not an Anton title; `size="full"` is an
  almost-fullscreen workspace sheet on desktop for dense editors like Card
  Studio and the Code card editor; `size="story"` fills
  the viewport borderless with no chrome or `data-part`), `CardTitle`,
  `CardActions`, `ConfirmDialog` (`phrase` for
  typed confirmation, `paper` stock for file-write confirms), `Field`,
  `TextField`, `NumberField`, `SecretField`, `PasswordField`, `SelectField`,
  `TextAreaField`, `CodeField` (a CSS editor, or `language="html"` for a
  code card's file; CodeMirror and its grammar loaded on first use, `onrun`
  for Cmd+Enter), `ToggleRow` (`leading` puts the switch before its label,
  for a slim row; `control` and `reserveControl` place a dependent control
  under the label without shifting vertical rhythm), `ToggleSection` (a bordered
  section with its switch in the header and its body mounted only while on,
  for one saved switch that gates three or more controls, with `fix`
  linking a disabled reason to where it is put right; one or two use
  `ToggleRow`'s `control`, and never a setup-first connection card or a
  preset-linked group), `RadioCards`, `SegmentedChoice`
  (two or three short options side by side, one radio group, 44px tall on
  a phone or touch screen; `look="caps"` in mono capitals, for a page
  header; `size="sm"` as tall as a small button beside it; an option
  `disabled` on its own, with its reason as `title`),
  `SelectionBar` (a flat bar for bulk actions on a ticked list: the count,
  Clear and right-aligned actions, a working state with progress; sticky
  under the list's toolbar on a desktop and docked at the foot of a phone,
  clear of the bottom bar and the player), `Board` (a grid a person
  arranges freely: each widget at its own desktop column and row, gaps kept
  and nothing stretched, dropped into free tracks or onto a new row between
  two others; its editor loaded only while arranging; `tapeTag` and
  `tapeNote` put a widget's kind and a note on its tape while arranging) and
  `ArrangeBar` (the pinned bar while arranging: the change count, Add
  widgets, Reset, Cancel and Done), `WidgetShelf` (a Board widget's shelf:
  a numbered list of `ShelfRow`s in the narrow look, a strip of tiles, or a
  grid of 2 or 3 rows), `StatusChip`,
  `SectionHead` (a shelf's title row), `ColumnHeading` (a table's column
  heading; with `onsort` a 44px button that sorts by it, its arrow and
  `aria-sort` showing the order), `ListPageHeader` (a browse page's
  title, count, lede or a hub's tagline, ticket and record, with an optional
  brush stroke after the title; `backStyle="link"` puts a mono caps back
  link over the title, `compact` suits a working page, `facts` puts a figure
  and two lines on the ticket, which a phone leaves out), `SaveBar` (`tone`
  for primary or warning actions, `sticky` pin to the foot of the scroll
  view while dirty), `AsyncButton`, `QueryBoundary`, `RatingStars` (`quiet`
  in list rows), `StatRow` (counts split by rules, an `accent` one in the
  title colour, an `href` one a link to where those items are listed),
  `JumpTabs` (a page's sticky section strip; `look="pills"` fills the
  current link, `actions` sit at its end, `look="rail"` stands it in a left
  column with icons, `onjump` opens a folded section first),
  `PageTabs` (a strip of links between sibling pages, the current one
  filled, scrolling sideways on a narrow screen), `HalftonePhoto` (a photo
  printed as a fading halftone; `fade="vertical"` fades both top and bottom
  into stock when placed below a top bar), `FillText` (text that fills its flex
  parent's height and fades where it is cut), `Knob` (a rotary slider: a
  dial over a dotted scale), `SideDrawer` (a panel from the right over a
  dimmed page, with `Tabs`' `caps` look for its tabs), `PageShell`,
  `Toaster`, `CoverPlaceholder`, `UnsavedChangesGuard`, `Logo`,
  `PaperPanel` (the light island; `foot` keeps a closing line in view
  under a scrolling body), `Card`'s `torn` paper, `acid` torn sheet
  and `note` callout (a hint beside a page's main actions), `Modal`'s and
  `ConfirmDialog`'s `paper` stock (a confirm that starts a write; a `Modal`
  sheet takes it too, for a decision that ends in one),
  `Button`'s condensed caps sizes (`display`, `display-sm`), `paper` outline
  (a button on a paper card, filled while `active`, a pressed toggle),
  `danger-outline` (a red outline beside outline buttons), `AuthFrame` and
  `AuthCard` (a signed-out page's frame and its torn paper card with folder
  tabs), the `dn-toolbar` and `dn-list-grid` classes for a list's controls
  and grid, and the decoration `FritFrame` (the page's dot frame, mounted
  once by the shell and once by `AuthFrame`), `FritEdge`, `VinylSleeve`,
  `VinylRecord`, `BarcodeOrnament` (`keepOnPhone` keeps it under 480px on a
  ticket), `BarcodeTicket`, `Illustration`
  (turntable, dripping heart, folder sticker, and the halftone prints record
  crate, tag boxes and fingerprint),
  `HalftoneArt` (a record, crowd or map printed in dots, for an empty card's
  corner), the Counter's pieces `Tape` (a torn tape label: `acid`, `ink`,
  `warn` with its warning sign, `embossed` for a pick found by sound,
  `inverse` in the page's text colour for a shared layout's tapes),
  `Panel` (hardware with an edge: `metal` plate with screws, `mat` counter,
  `tray` inset tray), `ReceiptStrip` (`flat` sits flush inside a paper card
  or ticket) and `Receipt` (a till strip of figures;
  the full till sheet as a table), `Bin` with `DividerTab` (a record bin
  filed under name-only tabs, the current row a paper slip pulled forward),
  `Sticker` (a pick's state on a sleeve's corner, in `StatusChip`'s words),
  `RankRule` (a tick strip with one inked, named by its sentence),
  `WeekShelf` (a week's covers on a rule, kept proud and passed low; `tab`
  names the week, `look="paper"` sits on a paper card), `GapShelf` (an
  artist's covers in date order with a slot where the missing album goes),
  `QuietGauge` (a tick a month, hatched since the last play), `NameTag` (a
  paper pill for something a person chose, with its remove button), `Card`'s
  `index` card, `BarcodeTicket`'s facts ticket (given a `figure`),
  `Button`'s `caps-link` (underlined caps), `disc` (a round play face over a
  cover) and `key` (a hardware key, `lamp` lit or not), `Input`'s `paper`
  ink, `Knob`'s `xs` size, `caption` (`beside`, `none`) and `lit="sound"`,
  `VinylSleeve`'s `playing` (the record slides out and its `label` turns),
  `StatRow`'s `phoneRows` and `Tabs`' `scroll` (one line that scrolls
  sideways) and `folder` look (paper divider tabs over a paper panel, the
  current one joined to it); in `src/lib/media` the one album and artist
  tile, `MediaTile` (`wrapName` in a dense artist grid) and
  `MediaTileSkeleton`, and `TrackPopularityBadge` (a tracklist row's flame
  in a fixed slot after the number: filled for widely played, outline for
  an album standout) with `TrackPopularityLegend` for the panel's head): do not
  hand-write a button, a card, a text input, a modal, a confirm, a form row,
  a `<dialog>` or a query's loading, error and empty branches (lint refuses
  a `<dialog>` outside `src/lib/ui` and any `confirm()`). Lint refuses a raw
  `btn` or `card` class (or their DaisyUI modifiers) and a text-like
  `<input>` outside `src/lib/ui`. A look the kit lacks is added to the kit
  as a variant, not to one screen. Lucide icons, `AlbumImage` and
  `ArtistImage`, matching `*Skeleton` loaders. Missing art shows
  `CoverPlaceholder` (a colour pair worked out from the item's id), never a
  grey box or a hand-drawn icon. `app.css` holds tokens, fonts, keyframes
  and `@utility` definitions; a component's styles live in its own `<style>`
  block, or in a stylesheet beside the components that share them. One rule
  in `app.css` stops motion under `prefers-reduced-motion`; motion that
  carries meaning opts out with `motion-keep`, and Svelte transitions come
  from `$lib/ui/motion`.
- Never mark something as selected, current or highlighted with a coloured
  stripe on its left edge (a `border-left` accent or an inset left shadow).
- Library Management containers and confirms: read-only inspection uses
  `SideDrawer`; resolving editions, customizing rules, activation sample
  checks, mixed undo and restore use `Modal size="sheet"`; file-write confirms
  use `ConfirmDialog` with `paper` and `tone="warning"`; typed `CONFIRM` is
  reserved strictly for irreversible deletions (`Purge original backups` and
  `Empty Recycle Bin`).
- In-app links and `goto` go through `withBasePath`; lint refuses a bare root
  path.
- A library view says `art_missing` when the server knows the cover routes
  would answer 404; the web UI asks for no cover a view marks missing.
- Navigation destinations live in `lib/shell/navItems.ts`; the
  sidebar, the bottom bar and the More sheet all render from it.
- Discover's pages are one list, `DISCOVER_PAGES` in
  `lib/features/discover/state/discoverPages.ts`, which `DiscoverTabs` draws
  as one strip under the title on Discover and each of its pages; a new
  Discover page joins that list.
- In the web player, moving from one track to the next goes through
  `player/playback/transition.ts`: it alone starts the next deck, schedules
  gains and ends a tail. The two `<audio>` decks are handed out only by
  `audioElement.ts`, and a fade between tracks is a gain on the audio
  engine, never `element.volume`. The engine claims a `playback` audio
  session (`navigator.audioSession`) where the browser has one, so iOS
  keeps it running with the screen locked.
- A Discover or Home section is one entry in the registry in
  `catalog/src/discover/sections.rs` (its page, zone, settings
  title, the reads it needs, its dedupe); the page build, the section
  settings and the web UI's lookups all read it, and nothing else lists
  sections.
- The UI runs under an enforced content-security policy: no inline script,
  no `eval`, no `<style>` or static `style="..."` in markup (set styles
  through Svelte's style bindings; eslint refuses a static one), and outside
  hosts only from the list in `server/src/security_headers.rs`. Loading a
  script, frame, audio clip or connection from a new host is a reviewed edit
  to that list, with the reason beside it. The browser journeys fail on any
  violation. Besides the code editor's own styles, which `CodeField` keeps
  in its shadow root, the stylesheets made at run time are the site CSS and
  the person's custom CSS (`lib/stores/customCss.svelte.ts`), site first:
  applied per user, removed at sign-out, and refused when one holds a
  backslash, `@import`, `@font-face` or a CSS function off the allowlist in
  `lib/stores/customCssRules.json`. The server's check
  (`server/src/appearance/check.rs`) is the one that counts; both checks
  read that file and pass its cases.
- The style hooks a person's CSS may rely on are the `data-part` names in
  `lib/ui/parts.ts`, each set by one component through `part()`. They are
  a public contract published in `docs/custom-css.md` (`parts.spec.ts`
  holds the source and the docs to the list): renaming or removing one is
  announced in the release notes.
- Text from outside (biographies, album notes, plugin text, release notes)
  renders as text. Markup goes only through `SafeHtml`; eslint rejects a raw
  `{@html}`. A link to an outside address goes through `outsideLink`, which
  passes only http and https.
- A link from the web UI to a guide is built by `docsUrl`
  (`lib/ui/docsUrl.ts`), which points at `https://droppedneedle.com/docs/`,
  and is bound through `outsideLink`: the server serves no docs.

## Testing (brief-first, minimal, fast)

- A test is a short brief saying exactly how one behavior must work.
- A test that reads only the source as text (no app, API document,
  database or value from a workspace crate) is a gate in `server/gates`;
  one that needs any of those stays in an integration binary.
  `crates_depend_only_downward` keeps the gates crate free of
  `droppedneedle-*` dependencies.
- Test-only code lives in the crate's one `test_support` module, or in
  `server/tests/common` when it needs no crate internals; nothing else in
  `src/` names the `test-support` feature except the named sites
  (`source_gates::test_support_stays_in_named_places` lists them).
- Write one only for what would regress silently and cost something: API
  contracts, auth, security, identity, data loss and other destructive paths,
  compat wire shapes, performance budgets. Not fakes or trivial code.
- A test written to prove a bug is deleted once the fix lands unless it meets
  that bar. The suite as a whole gets smaller and faster over time, not
  larger.
- A few end-to-end tests of real user journeys beat dozens of unit tests.
- Watch a new test fail before the fix lands. Never weaken or delete a failing
  test to get green.
- To watch a test fail on the old code, save the change as a patch, reverse
  it on the source files only, run the test, then apply the patch again and
  check the diff matches. Never `git stash`: a stash is shared by every
  worktree.
- Keep the suite fast. A slow suite is a bug in the suite.
- No real network or waits: the in-repo mock servers for download clients,
  mock servers or scripted fakes for metadata providers, virtual time for
  loops. Stores are never faked: tests run on real SQLite from the template
  database. A journey starts the app through the production builder.
- Audio tests use the committed fixtures, never a tagger's own round-trip.
- Routes for user-owned resources join the ownership table in
  `auth_ownership.rs` (owner, other user, admin); the derived matrix covers
  401 and roles.
- Frontend specs sit beside the code and use `render()` with awaited locator
  assertions, not `querySelector`. A new or rewritten browser spec fakes the
  API with `lib/test/api.ts` (fixtures typed from the contract) and renders
  with a real QueryClient (`renderWithQuery`); it never mocks a query
  module, the API client or TanStack.
- Frontend CI runs only when `frontend/` changes, so a frontend change runs
  every spec that mocks a module it changed, not only the specs it edited.
- Journeys use `TestApp` (`server/tests/common/app.rs`): the production
  builder with every outside address closed. Test databases are copies of the
  migrated template. Wait on something observable, never on time.
- Tests clean up after themselves.
- A test on a paused clock that waits for work on blocking threads (any
  store call) bounds that wait in wall-clock time: the paused clock jumps
  ahead while the blocking work runs.

## Writing

- Everything that isn't code reads like a person wrote it: commits, comments,
  docs, UI copy, error messages.
- Plain and direct. No sales language, AI-sounding phrasing or emojis.
  Hyphens, never em-dashes.
- Comments say what and why, briefly. No thinking out loud, no build-process
  words like "stage" or "wave".
- Branding is **DroppedNeedle**: one word, PascalCase.

## Leave these alone

- GitHub URLs point at the `DroppedNeedle/DroppedNeedle` org repo. Never
  create repos under the old names.
- The ignored advisory RUSTSEC-2024-0436 in `deny.toml` is reviewed.
  Re-check it when lofty moves.
- Migrations start from the v3 baseline. Never reuse a lower number.

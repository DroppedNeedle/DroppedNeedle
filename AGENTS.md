# DroppedNeedle v3 - working guide

DroppedNeedle is a self-hosted, multi-user music request and discovery app:
one Rust server (`server/`, Axum, tokio, SQLite) that manages a library,
acquires music, and emulates Subsonic and Jellyfin, plus a SvelteKit SPA
(`frontend/`, `ssr = false`, adapter-static). `CLAUDE.md` imports this file.

## Where things are

- `server/` Cargo workspace, bottom to top: `kernel`, `providers`, `auth`,
  `library`, `plugins`, `media`, `catalog`, `acquire`, `compat`, then `tool`
  (offline upgrade/recovery), `sound` (ONNX engine, kept out of `tool`), and
  the server crate (`server/src`). Crates import only crates below them.
- Test crates: `server/testkit` (mocks) and `server/gates` (zero-compile
  source-text architecture gates). Integration tests live in
  `server/tests/<binary>/` (`library`, `acquire`, `compat`, `catalog`, `media`,
  `server`) sharing `server/tests/common`.
- `sdk/python/`, `examples/plugins/`: plugin helpers and examples.
- User-facing docs: `README.md`, `PLUGINS.md`, `docs/`, `CONTRIBUTING.md`.

## Commands

Run from repo root (`make help` lists targets; use `pnpm`, never `npm`):

- Fast zero-compile gates (~1-2s): `cd server && cargo test -p droppedneedle-gates`
  and `server/scripts/library-file-gate.sh`.
- Focused Rust tests: `cd server && cargo test --test <binary> <module>`,
  `cargo test -p droppedneedle-<crate>`, or
  `cargo test -p droppedneedle-tool --test tool <module>`.
- Regenerate API contract after route/type changes: `make contract-write`
  (commit both `server/openapi/openapi.json` and
  `frontend/src/lib/api/v3/openapi.d.ts`).
- Frontend checks: `make frontend-check`, `make frontend-lint`,
  `make frontend-test-server`, `make frontend-test-client`.
- Full local gate: `make check`. CI adds `cargo deny check`, glibc <= 2.28,
  release size checks, and container E2E. Clippy rejects `unwrap`/`expect`/
  `panic!` outside tests. Format only touched files.

## Engineering principles

- **Ambitious, expressive craft.** Aim for the complete, memorable version
  rather than the smallest patch that passes. Sweat algorithms, edge cases,
  real-data behavior, and visual character (expressive record-shop print UI,
  never generic admin templates). No problem is worth rushing: take extra
  design or review rounds, or bring in a fresh opposing-view critique whenever
  trade-offs or stakes warrant it. Converge when real correctness, craft, and
  efficiency gaps are resolved, not on an arbitrary pass count.
- **Performance and efficiency without hurting UX.** DroppedNeedle targets a
  2-CPU, 1 GB RAM machine with a 100k-track library while feeling instant in
  the browser and apps. Optimize aggressively under the hood and never degrade
  UX (responsiveness, visual craft, accuracy, or helpful feedback) to chase
  micro-benchmarks; achieve both speed and great UX through caching,
  stale-while-revalidate, optimistic UI, streaming, keyset paging, lazy
  loading, and backgrounding:
  - *Container and binary size*: hold `server/size-budget.txt` (183 MB server,
    34 MB tool, 8.5 MB web UI) and keep the Docker runtime lean
    (`--no-install-recommends`, slim LGPL FFmpeg). Prefer
    `default-features = false` on new crates, keep cold size-heavy crates at
    `opt-level = "s"`, and justify any new dependency or embedded asset.
  - *Memory, CPU and idle discipline*: bound caches, queues, and batches;
    stream or paginate catalog-scale responses instead of buffering whole
    tables. Idle servers do near-zero CPU and disk writes: wake on
    `Db::commits` or SSE rather than polling timers, skip no-op DB writes, and
    keep steady-state logs quiet. Borrow over `.clone()` and use
    `spawn_blocking` for sync I/O or heavy CPU work.
  - *SQLite and outbound APIs*: keep 100k reads under 10 ms warm / 100 ms cold
    p95 with indexed plans (checked with and without `sqlite_stat1`), zero N+1
    loops, short writer-lane turns (<= 500-row chunks), and slim paginated
    payloads. Every outbound 3rd-party call justifies its cache key/TTL
    (including negative caching), singleflight dedupe, batching, and calls/day
    budget; never dial out when local DB or cache can answer.
  - *Frontend speed*: hold `frontend/scripts/home-budget.mjs` (<= 100 files,
    <= 292 KB brotli Home, <= 123 KB largest chunk, <= 8.5 MB `build/`),
    lazy-load heavy editors and route code, avoid request waterfalls and
    unnecessary `STALE_LIVE` / `removePersisted` sweeps, and prefer `$derived`
    and `$state.raw` over `$effect`.
- **Root causes, simplicity and reuse.** Fix underlying models instead of
  caller workarounds or fallback flags; avoid global singletons. Search and
  unify existing helpers, queries, routes, and UI kit components before adding
  new ones; delete dead paths and unused options. Keep traits for external
  boundaries or cross-area cuts rather than single-caller indirection, and
  split cohesive modules when a file gets unwieldy. Treat `None`/empty as
  absence (never failure), log errors instead of swallowing them in loops, and
  decode third-party JSON into typed serde structs with required identity
  fields.
- **It just works.** Decide and act automatically with one best default and a
  reachable override. Keep automatic actions visible and undoable; ask the user
  only when a wrong guess costs data. Total v3 rewrite: no v2 back-compat shims.
- **Testing and rule placement.** Write brief-first tests on real SQLite from
  template with committed fixtures and no real network or sleeps. Prove bugs by
  watching a test fail on old code, then keep only tests protecting high-value
  invariants (contracts, auth, security, identity, data loss, compat wire
  shapes, perf budgets) and fold or delete one-off repros. Never weaken or
  delete a kept test to get green. Place rules in the highest layer that fits:
  (1) compiler/Clippy/ESLint -> (2) `server/gates/` or schema tests ->
  (3) module `//!` doc-comments -> (4) `contracts/*.md` -> (5) this file only
  for universal cross-cutting lines.
- **Writing and commits.** Keep commits, comments, docs, UI copy, and errors
  plain and direct: hyphens only (no em-dashes), no emojis or sales tone,
  branding **DroppedNeedle**. Commits use `type(scope): imperative` (<= 72
  chars) plus 2-6 plain lines on what changed and why, staged by name (never
  `git add -A`), with no trailers (except one human `Co-authored-by:` when
  rebuilding an outside PR). Update user-facing docs in the same branch.

## Area guides and ownership

Maintainer calls: crate-layer/architecture changes, migrations, removing
working functionality, new dependencies, and product decisions. If any doc
disagrees with live code or gates, follow the code/gates and flag the drift.

Read the matching guide before editing its area:

| Area / trigger | Guide |
|---|---|
| SQLite, `sql!`, migrations, triggers, read models, `metadata-cache.db`, Forget (`server/kernel/src/db/**`, `server/migrations/**`, `**/sql.rs`) | [contracts/database.md](contracts/database.md) |
| File writes, symlinks, recycle bin, publish, scan, import folder, tags, loudness, sound, `EditionMode` (`server/library/**`, `server/acquire/src/landing/**`, `server/acquire/src/import_folder/**`, `server/sound/**`) | [contracts/files-and-library.md](contracts/files-and-library.md) |
| MBIDs, album/track matching, detach/undo, artist merges, singles, playlist/Spotify proof (`server/library/src/identity/**`, `server/library/src/corrections/**`, `server/acquire/src/imports/**`) | [contracts/identity.md](contracts/identity.md) |
| Outbound HTTP, provider rates, MetaBrainz/ListenBrainz budget, Spotify sync, custom cards/feeds, Discover (`server/providers/**`, `server/catalog/src/discover/**`, `server/src/cards/**`, `server/acquire/src/spotify_sync/**`) | [contracts/http-and-discover.md](contracts/http-and-discover.md) |
| API errors, OAuth/OIDC callbacks, `Page<T>`, auth/API keys, config/audio stack/licenses, compat, plugins, readiness, held queue (`server/auth/**`, `server/compat/**`, `server/plugins/**`, `server/media/**`, `server/acquire/**`, `server/src/**`, `server/tool/**`) | [contracts/auth-and-compat.md](contracts/auth-and-compat.md) |
| SvelteKit SPA, TanStack Query, `effects.ts`, settings forms, UI kit/tokens, player decks, CSP/custom CSS, `data-part`, browser specs (`frontend/**`) | [contracts/frontend.md](contracts/frontend.md) |

## Hard boundaries

- Never remove working functionality without maintainer approval - user trust.
- Never leak upstream errors, hosts, or paths past `server/src/middleware.rs`,
  or weaken auth extractors, CSP, or `server/gates/` - security boundary.
- Never write music files outside `library/src/publish/` or follow symlinks
  under library, recycle bin, download, or import folders - data integrity and
  traversal safety.
- Never edit or renumber a migration once on `main`, copy a live SQLite file
  instead of using the backup API, or delete `download_tasks` rows - database
  integrity and acquisition memory.
- Never dial out to the internet outside `server/providers/` (`rates.rs`,
  explicit `RequestPriority`), spoof MetaBrainz's `User-Agent`, or bypass
  `ReadBudget` - fleet-wide provider rate limits.
- Never resurrect `DETACHED_BY_PERSON` / `AUTOMATIC_EDITION_UNDONE`, count
  `media_playback_events` or `media_imported_listens` as plays, or mint a new
  encryption key over a DB with existing data - identity and user-data safety.
- Leave alone: GitHub URLs (`DroppedNeedle/DroppedNeedle`), reviewed advisory
  `RUSTSEC-2024-0436` in `server/deny.toml` (re-check when `lofty` moves), and
  the v3 migration baseline floor.

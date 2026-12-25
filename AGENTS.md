# DroppedNeedle v3 - working contract

Rules for all work on `main`, which holds v3 (v2 is frozen at `v2.15.0`).
`CLAUDE.md` imports this file (`@AGENTS.md`) so every tool and contributor
reads one canonical root contract. Maintainers may keep a gitignored local file
(`CLAUDE.local.md`) that adds local environment and workflow rules.

DroppedNeedle is a self-hosted, multi-user music request and discovery app: one
Rust server (Axum, tokio, SQLite) that manages a library, acquires music
(slskd, SABnzbd/NZBGet with Newznab/Prowlarr, Deemix, Lidarr import, plugins),
and emulates the Subsonic and Jellyfin APIs, plus the SvelteKit web UI it
serves.

## Where things are

- `server/` is a Cargo workspace. Crate layers from bottom to top: `kernel`,
  `providers`, `auth`, `library`, `plugins`, `media`, `catalog`, `acquire`,
  `compat`, then `tool` (offline migration/recovery), `sound` (ONNX sound
  engine, kept out of `tool`), and the server crate (`server/src`). A crate
  imports only crates below it; adding a `droppedneedle-*` dependency is an
  architecture change and the maintainer's call.
- Test-only crates: `server/testkit` (mock servers) and `server/gates`
  (source-text architecture gates, zero `droppedneedle-*` dependencies).
  Integration tests live in `server/tests/<binary>/` sharing
  `server/tests/common`.
- `frontend/` is the SvelteKit SPA (`ssr = false`, adapter-static).
- `sdk/python/` and `examples/plugins/`: plugin helper and examples.
- User-facing docs: `README.md`, `PLUGINS.md`, `docs/`, `CONTRIBUTING.md`.

## Engineering bar (Ambitious, Lean, Efficient)

- **Ambitious craft.** Aim for the complete, memorable version of what is in
  scope rather than the smallest thing that passes. Sweat the algorithms,
  visual polish, edge cases, and real-data behavior before calling work done;
  never leave obvious loose ends for "later", and never cut corners with
  shortcuts that compromise clarity, speed, or native feel.
- **Fix root causes, not symptoms.** If a fix needs a special-case branch, a
  fallback flag, or a caller-side workaround, fix the underlying model or
  invariant instead.
- **Deletion-first bias.** Before adding a helper, type, route, setting, or
  component, search the repo and reuse or unify what exists. Leave touched
  areas strictly simpler (fewer lines, branches, or concepts). Unused settings,
  uncalled routes, and unhonoured options are removed, not implemented, once
  reviewed by the maintainer.
- **Abstraction budget.** No helper, trait, or indirection layer for a single
  caller (only external-process boundaries - HTTP services, clock, ffmpeg - or
  explicit cross-area cuts sit behind traits). Unify duplicated logic across
  2+ sites in a crate or 3+ across crates. Do not grow a non-test file past
  1,200 lines without splitting by cohesion.
- **Zero wasted work.**
  - New or changed SQL must use indexed plans (no full table `SCAN` on large
    tables) and zero N+1 query loops.
  - Every outbound 3rd-party API call (not just MetaBrainz) must justify its
    cache key/TTL, singleflight/dedupe behavior, and calls-per-action /
    calls-per-day budget. Never dial out when local DB or cache can answer.
  - Prefer borrowing over `.clone()`, streaming over buffering, `spawn_blocking`
    for sync I/O or heavy CPU work, and Svelte `$derived` / callbacks over
    `$effect`. Keep heavy editors off initial frontend route bundles.
- **Test-deletion parity.** Watching a new test fail proves a bug; keeping it
  in the repo requires it to protect a high-value invariant (contract, auth,
  security, identity, data loss/destructive paths, compat wire shapes, or
  performance budgets). Fold assertions into existing journeys or delete
  one-off bug repros before landing. The suite gets smaller and faster over
  time, not larger.
- **Rule-Placement Hierarchy.** Enforce rules in the highest layer that fits:
  (1) compiler / Clippy / ESLint, (2) `server/gates/` or schema tests,
  (3) module `//!` doc-comments next to the code, (4) `contracts/<area>.md`,
  (5) this root file ONLY for cross-cutting never-break invariants (enforced
  size ceiling in `server/gates/`).

## Ground rules

- **Total rewrite.** Breaking changes are fine. No v2 back-compat shims.
- **Never remove working functionality** without the maintainer saying so.
- **Finish what is in scope.** Outside findings go in a change of their own;
  never widen scope silently.
- **Tests outrank review.** Executable specs, golden tests, static analysis,
  then peer review.
- **It just works.** The app decides and acts by itself. Asking the user is a
  last resort for when a wrong guess costs data; automatic actions are visible
  and undoable, never silent. One best default, with a user-reachable override.
- Architecture changes, removing features, risky deletions, migrations, and new
  dependencies are the maintainer's call. User-facing changes update docs in
  the same branch. Report honestly: what was done, checked, and left open.

## Commits and writing

- **House style**: `type(scope): imperative subject` (<= 72 chars; types:
  `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `chore`, `style`, `ci`),
  blank line, 2-6 plain lines on what changed and why. Stage files by name;
  never `git add -A` or `git add -f`. No trailers (except one `Co-authored-by:`
  for an outside contributor whose PR was mostly rebuilt), leftovers, debug
  prints, commented-out code, or private notes.
- **Writing**: commits, comments, docs, UI copy, and errors read like a person
  wrote them - plain, direct, hyphens only (never em-dashes), no sales tone or
  emojis. Comments state what and why briefly. Branding is **DroppedNeedle**.

## Commands

Run from the repo root (`make help` lists all targets; use `pnpm`, never `npm`):

- Fast zero-compile gates (~1-2s, build none of the server):
  `cd server && cargo test -p droppedneedle-gates` and
  `server/scripts/library-file-gate.sh`.
- Focused Rust tests: `cd server && cargo test --test <binary> <module>`
  (binaries: `library`, `acquire`, `compat`, `catalog`, `media`, `server`;
  tool: `cargo test -p droppedneedle-tool --test tool <module>`; crate unit:
  `cargo test -p droppedneedle-<crate>`).
- Contract regen after route/type changes: `make contract-write` (commit both
  `server/openapi/openapi.json` and `frontend/src/lib/api/v3/openapi.d.ts`).
- Frontend checks: `make frontend-check` (svelte-check), `make frontend-lint`,
  `make frontend-test-server`, `make frontend-test-client` (browser specs).
- Full local gate: `make check`. CI (`v3-ci.yml`, `frontend-ci.yml`) adds
  `cargo deny check` (advisories and licenses), glibc <= 2.28 check, release
  contract check, and container E2E. Clippy rejects `unwrap`/`expect`/`panic!`
  outside tests. Format only files you touched.

## Universal never-break invariants

Read these on every task; detailed area rules live in the `contracts/` table
below.

- **Shape & API**: thin handlers -> concrete services -> external trait ports.
  No global singletons; areas borrow `&Platform` at construction and never
  store it or attach late-binding slots. Wall time comes from the kernel clock
  (`kernel/src/clock.rs`). Register every route through `kernel/src/mount.rs`
  (`routes!` / `CompatRoutes::at`). `/api/v3` is snake_case with generated TS
  types (`make contract-write`); closed sets use Rust enums with `ToSchema`.
  Decode third-party JSON into typed serde structs with required identity
  fields.
- **Errors**: `None`/empty means absence, never failure. Never swallow errors
  in loops without logging. Handlers return `ApiError` and read inputs via
  `ValidJson`/`ValidQuery`; `server/src/middleware.rs` is the sole 5xx boundary
  (fixed message + request id, never leaking upstream error text, hosts, or
  paths; `DISK_FULL` 507 via free-space probe).
- **Auth**: `/api/v3` is deny-by-default by posture group (`public`, `user`,
  `curator`, `admin`, `own credential`). One `Principal` per request; handlers
  declare caller role strictly via `User`, `Curator`, or `Admin` extractors
  (never role `if` checks). Compat/wrapped routes sit outside `/api` auth. New
  credential, security, or mutating-GET routes must join `auth/src/session/scope.rs`.
- **Database**: one SQLite file in WAL mode opened only in `kernel/src/db/`.
  All writes go through the single writer lane; no slow or network work inside
  write or read closures. All SQL lives in `sql.rs` via `sql!`. Migrations are
  numbered, forward-only, immutable once on `main`, and landed in number order
  with upgrade tests. Derived read models use triggers (never `REPLACE`). Never
  copy a live SQLite file (use the backup API). `download_tasks` rows are never
  deleted (`cleared_at` only). `media_playback_events` and
  `media_imported_listens` never count as plays. Every `*user_id` table joins
  `server/forget-coverage.txt`; every table has one owner in
  `server/table-owners.txt`.
- **Outbound HTTP & MetaBrainz**: HTTP clients come only from
  `kernel/src/http_client.rs`. Every internet call goes through
  `server/providers/` (`rates.rs`, explicit `RequestPriority`, never a default).
  Treat every outside and LAN server as hostile: read bodies only via
  `read_capped`/`read_capped_to`, validate/build URLs from parsed bases, keep
  safe redirect rules. MetaBrainz counts fleet-wide traffic: keep
  `User-Agent: DroppedNeedleApp/v<version> (<contact>; <site>)`, respect
  `ReadBudget` (`catalog_background_read_days`) and install-wide
  `discover.fresh_feed`, and state calls/day for any new MB/LB call.
- **Settings & secrets**: deployment env vars load only via `AppConfig::load`;
  runtime settings live in SQLite (`Live<S>` handles, never copied values,
  checked by `settings_readers.rs`). Fail closed when unreadable for mutating
  or outbound work (never silently fall back to defaults). Secrets use
  `SECRET_MASK` mask-means-keep and `Plain` wrappers; never mint a new
  encryption key over a DB that holds settings or accounts.
- **Library & files**: scanning and identification never write music files. All
  library file mutations go through `library/src/publish/` with durable journal
  writes before moves and OS-enforced non-overwrite. Never follow symlinks
  under library, recycle bin, download, or import folders (`beneath.rs` /
  `confine.rs`). An unreachable/unmarked recycle bin makes removals and
  upgrades wait (never fall back to `.recycle`). Unrelated audio tags survive
  every mutation.
- **Identity & Discover**: `DETACHED_BY_PERSON` and `AUTOMATIC_EDITION_UNDONE`
  stay off (never resurrected by scans, tags, or landings). Artist auto-merge
  requires provider proof; special-purpose MBIDs are never proof. Unreadable MB
  releases or failed AcoustID answers wait and retry, never mark unmatched.
  Discover filters every recommending surface via `catalog_discover_feedback`
  and `may_offer` (fail closed on auto-requests) and never resolves a shared
  media-server account.
- **Frontend**: Svelte 5 runes only (`$props`, `$state`, `$derived`, callback
  props; no `export let`, `$:`, `createEventDispatcher`, `any`). TanStack Query
  through `api` client with abort signals, factory keys starting with scope
  (`user:<id>`, `signed-out`, `shared`, `admin`), centralized invalidations in
  `lib/queries/effects.ts`, `createSettingsSection` for settings forms, kit
  components from `src/lib/ui` (no hand-written buttons/cards/inputs/dialogs or
  left-edge coloured accent bars), strict CSP (`SafeHtml`, `outsideLink`,
  `withBasePath`, no static `style="..."`).
- **Testing**: brief-first, real SQLite from template, no real network or
  sleeps, committed audio fixtures only. Watch a new test fail on old code
  (patch-reverse without `git stash`). Never weaken or delete a kept test to
  get green.

## Area contracts (MUST read before editing matching code)

Before modifying files in any area below - or crossing any listed trigger -
read the matching tracked contract in full:

| Trigger / paths | Contract |
|---|---|
| SQLite, `sql!`, migrations, triggers, read models, `metadata-cache.db`, Forget, `catalog_revision` (`server/kernel/src/db/**`, `server/migrations/**`, `**/sql.rs`) | [contracts/database.md](contracts/database.md) |
| File writes, symlinks, recycle bin, publish, scan, import folder, tags, loudness, sound analysis, `EditionMode` (`server/library/**`, `server/acquire/src/landing/**`, `server/acquire/src/import_folder/**`, `server/sound/**`) | [contracts/files-and-library.md](contracts/files-and-library.md) |
| MBIDs, album/track matching, detach/undo, artist merges, 1-track singles, playlist/Spotify album proof (`server/library/src/identity/**`, `server/library/src/corrections/**`, `server/acquire/src/imports/**`) | [contracts/identity.md](contracts/identity.md) |
| Outbound HTTP, provider rates, MetaBrainz/ListenBrainz budget, Spotify sync, custom cards/feeds, Discover (`server/providers/**`, `server/catalog/src/discover/**`, `server/src/cards/**`, `server/acquire/src/spotify_sync/**`) | [contracts/http-and-discover.md](contracts/http-and-discover.md) |
| API errors, OAuth/OIDC callbacks, `Page<T>`, auth/API keys, config/audio stack/licenses, compat, plugins, readiness, held queue (`server/auth/**`, `server/compat/**`, `server/plugins/**`, `server/media/**`, `server/acquire/**`, `server/src/**`, `server/tool/**`) | [contracts/auth-and-compat.md](contracts/auth-and-compat.md) |
| SvelteKit SPA, TanStack Query, `effects.ts`, settings forms, UI kit/tokens, player decks, CSP/custom CSS, `data-part`, browser specs (`frontend/**`) | [contracts/frontend.md](contracts/frontend.md) |

## Leave these alone

- GitHub URLs point at `DroppedNeedle/DroppedNeedle`; never create repos under
  old names.
- Ignored advisory `RUSTSEC-2024-0436` in `server/deny.toml` is reviewed;
  re-check when `lofty` moves.
- Migrations start from the v3 baseline; never reuse a lower number.

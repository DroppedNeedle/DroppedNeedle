# API Shape, Errors, Auth, Config, Compat, Plugins and Acquisition Contract

Triggered by: `server/auth/**`, `server/compat/**`, `server/plugins/**`,
`server/media/**`, `server/acquire/**`, `server/src/**`, `server/tool/**`, or
any route, auth, error, pagination, settings, compat, plugin, or acquisition
readiness/held-queue change. Read `AGENTS.md` first.

## API shape, errors, callbacks and pagination

- `server/src/app.rs` documents the pre-routing service and middleware layer
  order (`route_gate.rs` and `route_walk.rs` enforce route mounting).
- Every `/api/v3` operation id is unique (`contract.rs` enforces it). Closed
  value sets are Rust enums with `ToSchema`, never plain strings.
- **Error envelope**: `{"error": {code, message, details}}` with
  `SCREAMING_SNAKE` codes. `server/src/middleware.rs` is the sole 5xx boundary:
  fixed internal message + request id, except the closed `Unavailable` enum
  (server busy, media server down, GitHub plugin failure/limit, upgrade mode,
  full disk, or named `CardFeed` 502 `CARD_FEED_UNAVAILABLE`), each with a
  fixed sentence. Compat 5xx uses its protocol's failure shape.
- **Disk full**: `DISK_FULL` (507, no `Retry-After`) returned by the boundary
  (including upgrade mode) when the free-space probe sees < 64 MiB free on data
  or temp folders - never parsed from error strings.
- **Extractors**: `ValidJson` and `ValidQuery` (`kernel/src/extract.rs`);
  `http_gate.rs` enforces one way in (allowlist changes require maintainer
  approval). Exceptions, exactly two: `POST /api/v3/auth/app-connect/token`
  and `POST /api/v3/auth/app-connect/device` (OAuth 2.0 form bodies, RFC 6749
  and RFC 8628 section 3.1, + `{"error"}` 400; 5xx still hits the boundary).
- **Browser callbacks** (OIDC/SSO, Spotify, MusicBrainz): redirect into the web
  UI (never JSON), base path + fixed failure code only (never echoing request
  or upstream values). SSO redirects are `no-store` with `OidcFailure` codes;
  busy/internal errors still hit the boundary.
- **Pagination**: `Page<T>` + `PageRequest` (`kernel/src/page.rs`): opaque
  cursor (invalid -> 400), clamped limit, `next_cursor: null` on last page,
  `total` only where rows are counted. Library lists use it; adopt in other
  areas when touched.
- **Response security headers**: centralized in `server/src/security_headers.rs`
  (web UI CSP, strict "nothing runs here" + `nosniff` on all other native
  responses, `Cache-Control: no-store` on `/api/v3` JSON without an explicit
  cache rule). Routes override only to be stricter; compat left alone.

## Auth and callers

- Public and own-credential `/api/v3` operations are pinned by name in
  `auth_e2e.rs`; OpenAPI `security` drives the role matrix (`user`, `trusted`,
  `admin`; `trusted`/`admin` auto-approve and skip quotas), and
  `auth_ownership.rs` holds the two-user ownership table.
- Browser sessions use cookies; devices/scripts use bearer tokens (settled
  design at top of `server/auth/src/session/mod.rs`).
- Admin API keys (`auth_api_keys`, `dnk_` prefix) authenticate via `X-Api-Key`
  or `Authorization: Bearer`, require the owning account to remain `admin`, and
  enforce `ApiKeyScope` fail-closed on missing `MatchedPath` in
  `server/auth/src/session/scope.rs`.
- Session gate reads token + user in one query and inserts one `Principal`
  (nothing re-reads the user row per request). Handlers take `User`, `Curator`,
  or `Admin`; admin-only services take `&Admin`. Resource ownership checks stay
  in services (`Principal::is_admin`). Requestless background work for a user
  builds a principal only via `Principal::acting_for` from the stored row
  (never proves a role or signs in). Enforced by `caller_shapes.rs` and
  `caller_groups.rs`.
- Locked-out admin recovery is host-side (`droppedneedle-tool recovery-code <user>`
  with server stopped); no HTTP route is the sole recovery path.
- While a v2 backup exists with no accounts, first-admin setup requires the
  server-log setup code, and federated sign-ins refuse first-admin creation
  until setup finishes.

## Config, secrets, audio stack and dependencies

- Env vars load only via `AppConfig::load` (except `PATH`/proxy/cert vars
  passed to plugins/ffmpeg). `config.json` is read once on first v3 boot only.
- Every settings section registers once in `runtime_config/registry.rs` (with
  save effects) and mounts routes via `server/src/settings/registry.rs` (only
  bespoke routes hand-written).
- `Live<S>` reads log once per revision on error; decrypted secrets stay inside
  non-serializable `Plain` wrappers and refuse serialization at runtime.
- **Audio stack**: `lofty` (behind save wrapper), `symphonia`,
  `rusty-chromaprint`, slim LGPL-only `ffmpeg` (new codecs join Dockerfile
  lists + `server/scripts/e2e-container.sh`), `tract-onnx`, no WMA.
- Prefer maintained crates over home-made parsers/crypto/retry. License &
  advisory changes require reviewed edits to `server/deny.toml` and matching
  `server/about.toml` (notices generated into `/usr/share/doc/droppedneedle/`).
- Shipped binaries target glibc <= 2.28 (`server/scripts/glibc-floor.sh`),
  Rust channel pinned across `rust-toolchain.toml`, `Dockerfile`, and
  `e2e-mocks.Dockerfile`.

## Compat, plugins and v2 upgrade

- Compat scope is the tested matrix and golden traces for README-listed apps
  (not blanket parity). Streaming keeps explicit range, `HEAD`, length, and
  auth tests.
- Public Jellyfin routes live in one table (`compat/src/jellyfin/router.rs`),
  shared by auth layer and limiter. Jellyfin IDs persist in
  `compat_jellyfin_ids` (filled by compat loop or carried from v2, never
  re-minted even on key reset; requests resolve IDs there without listing the
  catalog).
- **Each person's library in the apps.** Every Subsonic and Jellyfin list
  keeps the caller's own library (`LibraryView::of_app`, from the account
  the app password proved); an item opened by id (album, song, playlist
  entry, queue, share) reads `LibraryView::everything()`. Saved smart
  playlists are the exception: their list, detail and served songs all
  evaluate the caller's own library. Subsonic
  `lastModified` is kept per change key (`subsonic/changed.rs`).
- **Playback rule.** A restricted person (an own library whose adds wait)
  plays a local track only when its album is `added` for them, it is in a
  readable playlist of someone who may play it, or it is queued in their
  live Jam: one `MAY_PLAY` read (`media/src/stream/sql.rs`), run before the
  lease and by library downloads, never for anyone else. A refusal is
  `StreamFault::Refused`, answered as an unknown id (native 404, Subsonic 70,
  Jellyfin 404) and never retried as a plugin's; an id that is no local
  track stays `NotFound`, so the apps still try a plugin. Starting a Jam,
  adding to one, and adding to someone else's playlist refuse songs the
  adder may not play, and on a playlist any entry with no library file
  (`catalog/src/local/view/playable.rs`).
- `/share/` signed share links (`compat/src/shares.rs`, `subsonic/share.rs`)
  work whenever share links are enabled (independent of OpenSubsonic toggle).
  Constant-time HMAC check runs BEFORE any DB read; every refusal returns the
  same empty 404.
- A Jam's guest page (`/share/jam/`, `compat/src/jam_guests.rs`) is the only
  public page that takes writes. Signature, then origin and JSON media type on
  writes, then one read, then one payment from the guests' own locked budgets;
  every refusal the same empty 404. A guest is a Jam person with no account:
  never a `Principal`, every rule in `JamService`, no audio, no outside call.
- App similar songs / instant mix (`getSimilarSongs`, `sonicSimilarity`,
  Jellyfin `Similar`/`InstantMix`) use library sound search (library tracks
  only, 0 provider calls, nothing marked wanted) once sound analysis covers
  >= 90% of indexed tracks; otherwise album artist's tracks. Discover app
  playlists carry `discover-list:` source, read-only, hidden on web, written
  only by `collections/discover_lists.rs`.
- Saved smart playlists reach apps read-only only through
  `collections/smart_playlists/app.rs` (Subsonic `sp-<id>`, Jellyfin kind
  `playlist`, internal `smart:<id>`): same songs and order as the web, at
  most 10,000, count and length always equal to the songs served, every
  write refused (Subsonic 50, Jellyfin 403), listed while
  `compat_user_settings.include_smart_playlists` is on.
- Plugins are trusted unsandboxed code, disabled until admin-enabled. Changes
  to manifest, protocol, or limits update `PLUGINS.md` in the same branch.
- v2 exports use stable keys (MBIDs), never v2 integer IDs or plaintext
  secrets.

## Acquisition readiness, batches, held queue and quality policy

- **Readiness**: never gate "can acquire" on slskd alone. One readiness value
  in `acquire/src/readiness.rs` covers slskd, Usenet, Deemix, and enabled
  plugin download sources (counted once enabled, regardless of live health).
  Requests made while no source is ready are held and auto-start when a source
  is saved - never refused or lost.
- **Request batches** (`acquire/src/requests/batches/`): tagged by source
  (Discover "Download all" vs playlist "Request missing"). Discover batch
  routes read only Discover's. A plain user's playlist press creates one
  approval card (one decide call approves ticked albums and rejects the rest
  atomically; Approvals badge counts the card as one).
- **Held queue** (`acquire/src/held/`): single list for held downloads, uploads
  awaiting review, and unplaced import-folder files. App-folder copies prune
  after 90 days; import-folder copies are the user's own (never pruned; leave
  only on discard or once the library holds their exact bytes). Active items
  are never removed mid-action; held files are judged gone only on filesystem
  not-found (never read errors). `Gate::HeldRetry` auto-retries library-blocked
  held files (uploads/import-folder with no track matches place local-only from
  tags with no identification; never places onto an album the user moved it
  from or adds a second copy; replaces an existing copy only to finish an
  `UpgradeBlocked` upgrade).
- **Quality policy & waiver**: automatic work (picks, failover, search review,
  wanted watcher) never takes a source/format/step outside download settings or
  the quality recipe (landings hold, one set per user+album, discarded once a
  complete copy imports). A person may override behind a server-enforced
  confirm; ONLY that pinned attempt (`quality_waived` / `pinned`) skips the
  recipe, while every other landing check still runs.
  `search_jobs::review::look` is the one judge of a search's copies for the
  download worker and the wanted watcher.

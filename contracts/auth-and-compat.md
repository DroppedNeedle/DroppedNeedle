# API Shape, Auth, Config, Compat, Plugins and Acquisition Guide

Read before editing `server/auth/**`, `server/compat/**`, `server/plugins/**`,
`server/media/**`, `server/acquire/**`, `server/src/**`, `server/tool/**`, or
any route, auth, error, pagination, settings, compat, plugin, or acquisition
change. (`route_gate.rs`, `http_gate.rs`, `caller_shapes.rs`, `auth_e2e.rs`,
`auth_ownership.rs`, and `settings_readers.rs` enforce mounting, `ValidJson`/
`ValidQuery`, `User`/`Curator`/`Admin` extractors, role matrix, and `Live<S>`.)

## API shape, errors, callbacks and efficiency

- `server/src/app.rs` owns pre-routing and middleware order; every `/api/v3`
  operation id is unique (`contract.rs`) and closed sets use Rust enums with
  `ToSchema`.
- **Error boundary**: `{"error": {code, message, details}}` (`SCREAMING_SNAKE`).
  `server/src/middleware.rs` is the sole 5xx boundary (fixed message + request
  id, except the closed `Unavailable` enum; `DISK_FULL` 507 via free-space probe
  < 64 MiB, never parsed from error strings). Compat 5xx uses its protocol's
  failure shape.
- **Extractors**: `ValidJson` and `ValidQuery` (`kernel/src/extract.rs`); only
  two OAuth 2.0 form exceptions (`POST /api/v3/auth/app-connect/token` and
  `POST /api/v3/auth/app-connect/device`).
- **Browser callbacks** (OIDC/SSO, Spotify, MusicBrainz): redirect into the web
  UI (never JSON) using base path + fixed failure code only (`no-store` on every
  callback response; never echo request or upstream strings).
- **Pagination, payloads and streaming**: adopt `Page<T>` + `PageRequest`
  (`kernel/src/page.rs`: opaque cursor, clamped limit, `total` only when
  counted) on list endpoints. Keep list rows slim, stream or chunk large
  compat/export responses instead of buffering 100k rows in RAM, preserve
  `compression_layer()` exclusions (never set `Accept-Ranges` on JSON/text),
  and avoid per-request allocations/crypto in hot middleware.
- **Response security headers**: centralized in `server/src/security_headers.rs`
  (routes override only to be stricter; compat left alone).

## Auth and callers

- Browser sessions use cookies; devices/scripts use bearer tokens
  (`server/auth/src/session/mod.rs` `//!`). Admin API keys (`dnk_`) require the
  owner to remain `admin` and fail closed on missing `MatchedPath` in
  `auth/src/session/scope.rs` (register new credential, security, or
  mutating-GET routes there).
- Session gate loads token + user in one query into one `Principal`; admin-only
  services take `&Admin`, resource ownership stays in services, and background
  work uses `Principal::acting_for`.
- Host-side recovery (`droppedneedle-tool recovery-code <user>`, server stopped)
  is always preserved. While a v2 backup exists with no accounts, first-admin
  setup requires the server-log setup code and blocks federated first-admin
  creation.

## Config, secrets, audio stack and container size

- Load env vars only via `AppConfig::load` (`config.json` is first-boot v3
  only). Register settings sections once in `runtime_config/registry.rs` and
  `server/src/settings/registry.rs`. Read runtime settings via `Live<S>` (fail
  closed when unreadable for mutating/outbound work); keep secrets in
  non-serializable `Plain` wrappers with `SECRET_MASK` mask-means-keep.
- **Container and binary size**: stay under `server/size-budget.txt` (183 MB
  server, 34 MB tool, 8.5 MB web UI). Add crates with `default-features = false`,
  put cold size-heavy deps at `[profile.release.package.<name>] opt-level = "s"`,
  keep `Dockerfile` runtime minimal (`--no-install-recommends`), and justify any
  embedded asset or new `ffmpeg` codec/muxer.
- **Audio stack & binaries**: `lofty` (save wrapper), `symphonia`,
  `rusty-chromaprint`, slim LGPL-only `ffmpeg` (new codecs update `Dockerfile`
  + `server/scripts/e2e-container.sh`), `tract-onnx`, no WMA. Ship glibc <= 2.28
  (`server/scripts/glibc-floor.sh`), pinned Rust channel across
  `rust-toolchain.toml`, `Dockerfile`, and `e2e-mocks.Dockerfile`, and reviewed
  `server/deny.toml` + `server/about.toml` on dependency/license changes.

## Compat, plugins and v2 upgrade

- Compat targets the tested matrix and golden traces for README-listed apps
  (keep range, `HEAD`, length, and auth tests on streaming). Public Jellyfin
  routes live once in `compat/src/jellyfin/router.rs`; Jellyfin IDs persist in
  `compat_jellyfin_ids` (never re-minted even on key reset; requests resolve
  IDs there without listing the catalog).
- **Per-user app views**: Subsonic/Jellyfin lists use `LibraryView::of_app`;
  items opened by id read `LibraryView::everything()` except saved smart
  playlists (`collections/smart_playlists/app.rs` `//!`, read-only - every
  write refused with Subsonic 50 / Jellyfin 403, <= 10,000, per-caller library,
  listed while `compat_user_settings.include_smart_playlists` is on). App
  similar songs/instant mix use library sound search (0 provider calls) once
  sound coverage >= 90%, else album artist's tracks. Discover app lists
  (`discover-list:`) are owned by `collections/discover_lists.rs`.
- **Playback access (`MAY_PLAY`)**: restricted users play a local track only if
  its album is `added` for them, in a readable playlist of someone who may play
  it, or in their live Jam (`media/src/stream/sql.rs`, checked before lease and
  library downloads). Refusals return `StreamFault::Refused` as unknown id
  (native/Jellyfin 404, Subsonic 70) and never retry plugins; missing ids stay
  `NotFound`. Jams and other people's playlists reject unplayable or fileless
  entries (`catalog/src/local/view/playable.rs`).
- **Signed shares & Jam guests**: `/share/` (`compat/src/shares.rs`, active
  whenever share links are enabled, independent of OpenSubsonic toggle) and
  `/share/jam/` (`compat/src/jam_guests.rs` `//!`) run constant-time HMAC checks
  before any DB read and return an identical empty 404 on every refusal.
  `POST /share/{id}` is the sole `/share/` route that calls out (only when
  `share_saves_enabled` is on, off by default, for non-empty album/playlist
  shares after HMAC and `application/x-www-form-urlencoded` checks), through
  `providers::soundiiz` with a bounded in-RAM 512-entry ephemeral 24h link cache
  (not `ProviderCacheStore`, so expired remote links are never served from disk)
  and `Singleflight`. Jam guests are never `Principal`s, get no audio/outbound
  calls, and pay from locked guest budgets.
- Plugins are trusted unsandboxed code (admin-enabled; update `PLUGINS.md` on
  manifest/protocol/limit changes). v2 exports use stable keys (MBIDs), never
  v2 integer IDs or plaintext secrets.

## Acquisition readiness, batches, held queue and quality

- **Readiness**: never gate on slskd alone - use `acquire/src/readiness.rs`
  (covers slskd, Usenet, Deemix, enabled plugin sources). Requests with no ready
  source hold and auto-start once a source is saved.
- **Request batches** (`acquire/src/requests/batches/`): tagged by source
  (Discover batch routes read only Discover's); a plain user's playlist request
  batch creates one atomic approval card.
- **Held queue**: owned by `acquire/src/held/mod.rs` (read its `//!`: 90-day
  app-copy prune, import-folder copies never pruned, active items never removed
  mid-action, held files judged gone only on not-found, and `Gate::HeldRetry`
  auto-retry rules).
- **Quality policy & waiver**: automatic work never violates download settings
  or quality recipes (`search_jobs::review::look` is the single judge). A person
  may waive behind a server-enforced confirm; only that pinned attempt
  (`quality_waived` / `pinned`) skips the recipe while all other landing checks
  still run.

## Hard boundaries

- Never leak upstream error text, hosts, or paths past `server/src/middleware.rs`
  or echo raw values in OAuth/OIDC browser redirects - security boundary.
- Never bypass `MAY_PLAY` for restricted users or read the DB before verifying
  the constant-time HMAC on `/share/` and `/share/jam/` - access control.
- Never fail open on unreadable runtime settings for mutating/outbound work or
  serialize decrypted secrets (`Plain`) - secret and config safety.

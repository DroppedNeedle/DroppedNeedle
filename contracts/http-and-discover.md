# Outbound HTTP, Background Jobs, Cards/Feeds and Discover Guide

Read before editing `server/providers/**`, `server/catalog/src/discover/**`,
`server/src/cards/**`, `server/acquire/src/spotify_sync/**`,
`server/media/src/remotes/**`, `server/src/setup/**`, or any outbound HTTP,
rate limit, or background loop. (`source_gates.rs` and `providers_gate.rs`
enforce supervised spawns, `providers/` routing with explicit `RequestPriority`,
card-feed isolation, and shared-account exclusion in Discover.)

## Background loops and job queue

- Run loops on the single supervisor (`kernel/src/jobs/supervisor.rs`):
  cancellable, jittered backoff, re-reading settings each pass. Use
  `kernel/src/jobs/queue/` for durable idempotent jobs/outboxes (never custom
  leases); busy DB returns jobs without spending attempts.
- **Idle discipline**: wait on `Db::commits` or job wakeups rather than tight
  polling timers, and perform zero DB writes or noisy steady-state logs when
  nothing is due.
- **Queue owners**: Discover work queues only via `catalog/src/discover/due.rs`
  (schedule in `engine/schedule.rs`), ListenBrainz history via
  `media/src/history/due.rs`, and Spotify sync via `acquire/src/spotify_sync/`
  (read its `//!`: snapshot-checked, append-only, capped at 25 asks / 25 album
  lookups / 25 MB reads per pass, plain users need admin grant).

## Outbound HTTP, caching and hostile servers

- Build every HTTP client through `kernel/src/http_client.rs`. Fixed outside
  hosts live only in `bootstrap::Outbound::live()`.
- **Internet services**: go through `server/providers/`, paced by
  `server/providers/src/rates.rs` (only raise a limit after re-verifying
  provider docs) with explicit `RequestPriority` (`UserInitiated` vs
  `BackgroundSync`).
- **API call efficiency**: reuse `ProviderCacheStore` (`metadata-cache.db`,
  512 MiB cap) and `Singleflight`. Use negative caching (`CacheKind::Missing`,
  never caching errors/outages), stale-while-revalidate (<= 1 s interactive
  wait), minimal `inc=`/field sets, and batching where supported.
- **User-run LAN services** (no rate table): media servers go through
  `ConnectionResolver::client` + `RemoteHttp` (`media/src/remotes/`, bounded
  interactive concurrency); LAN downloaders share `acquire/src/http.rs`.
- **Hostile-server & SSRF safety** (includes LAN servers): read bodies only via
  `read_capped` / `read_capped_to`, build URLs from parsed bases (never string
  concat), relay bytes only under our content-type allowlist with `nosniff`,
  and keep 401/403, 404, and 400 distinct without leaking transport errors.
  - Redirects: slskd/Prowlarr/Newznab allow same host+port only (no
    https->http); NZB grab hops enforce `check_web_url` / `web_hop` (no
    credentials, no public->private hop); Deemix follows no redirects and stores
    no Deezer login.
  - Setup guide (`lan_probe`): read-only, fixed private/loopback targets, no
    redirects, 3 s cap, never writes settings automatically.
  - User cover URLs shown to others pass through `kernel/src/entry_cover.rs` on
    write and read.

## MetaBrainz and ListenBrainz fleet budget

- MetaBrainz enforces aggregate limits across all installs. Ask the user's
  chosen source first, cache as long as valid, and state calls/day for one
  active install when adding any MB/LB call.
- **User-Agent**: `DroppedNeedleApp/v<version> (<contact>; <site>)`.
- **Daily background ceiling**: Discover and history background reads via
  `ReadBudget` / `KeptFacts` stop at `60 + 30 * active_users_7d` (max 300/day;
  0 when no user active in 7 days via `droppedneedle_auth::sqlite::seen_since`).
- **Shared install feeds**: `discover.fresh_feed` fetches one install-wide
  unauthenticated feed at most twice per UTC day (readers never dial out).
  Similar artists (`listening/similar.rs`) rank by
  `score / listeners^FAME_EXPONENT` (cooldown labs for the pass on failure).

## Custom Home cards, external feeds and scrobblers

- `app_custom_cards`, `app_custom_card_state`, and `app_card_feeds` belong to
  `[app]`; house layouts may reference only `scope = 'house'` snapshots.
- **Code cards**: run only inside `/api/v3/custom-cards/runtime`
  (`sandbox="allow-scripts"`, never `allow-same-origin`, `connect-src 'none'`,
  fixed height, `MessageChannel` capability + gesture checks, governed by
  `custom_cards.code_cards_policy`, default `admins_only`).
  `server/src/cards/runtime.rs` and `plugins/src/panel.rs` are the sole routes
  permitted `script-src 'unsafe-inline'`.
- **External feeds**: only admin-allowed `publisher` plugin routes or
  `app_card_feeds` (encrypted secret header, explicit `allow_lan` split blocking
  cloud metadata & public->LAN hops, 5 s deadline, 256 KiB cap, singleflight
  cache >= 60 s, fetched via `card_feed_public()` / `card_feed()` with
  redirects off and `.no_proxy()`).
- **Admin-listed scrobble servers** (`media/src/scrobblers/mod.rs` `//!`):
  Koito/Maloja servers (up to 10) use `card_feed()` for scrobbling/Now Playing
  only (refuse official MetaBrainz hosts; URL change clears tokens).

## Discover product rules

Read `catalog/src/discover/queue/seeds.rs`, `feedback.rs`, `listening/gate.rs`,
and `engine/weekly.rs` `//!` for details:

- **Seeds**: single function `weighted_seeds` (reads taste build once present;
  `phase` zeroes play/listen weight while keeping explicit choices). Never
  resolve a shared media-server account.
- **Cross-surface gates**: apply `catalog_discover_feedback` (`feedback.rs`) on
  every recommending surface (auto-requests fail closed if unreadable; never
  filter charts, library, history, search, or artist pages) and run `may_offer`
  (`gate.rs`) on every Discover album read.
- **Pool, ranking & mixes**: `catalog/src/discover/engine/` keeps per-person
  views via `MineRule` (`local/view/kept.rs`), excludes owned/fetching/played/
  filtered/known artists, shows one album per artist (never padded), builds
  "Why this?" strictly from stored paths (`engine/reason.rs`, no numeric scores),
  builds `discover.weekly_set` once/week from stored rows only (immutable once
  kept), keeps partial saved sections (< 1 week old), and runs `discover.mixes`
  once per UTC day (sound matches library-only; new tracks count toward
  `catalog_background_read_days`).

## Hard boundaries

- Never dial out to the internet outside `server/providers/` (`rates.rs`,
  explicit `RequestPriority`) or spoof MetaBrainz's `User-Agent` - fleet-wide
  rate limits.
- Never allow `allow-same-origin` or network access inside code-card iframes,
  or bypass `read_capped` / SSRF / redirect checks on external or LAN servers -
  security boundary.
- Never skip `catalog_discover_feedback` / `may_offer` on recommending surfaces
  or fail open on Weekly Mix auto-requests - prevents unwanted downloads.

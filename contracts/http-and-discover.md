# Outbound HTTP, Background Jobs, Cards/Feeds and Discover Contract

Triggered by: `server/providers/**`, `server/catalog/src/discover/**`,
`server/src/cards/**`, `server/acquire/src/spotify_sync/**`,
`server/media/src/remotes/**`, `server/src/setup/**`, or any outbound HTTP,
rate limit, MetaBrainz/ListenBrainz budget, or background loop change. Read
`AGENTS.md` first.

## Background loops and job queue

- Loops are cancellable, back off with jitter, re-read settings each pass, and
  run on the single supervisor (`kernel/src/jobs/supervisor.rs`, visible in
  admin jobs). Unawaited spawns log their own failure; spawns outside the
  supervisor must be listed with a reason in `source_gates.rs`.
- Queues and outboxes are job kinds on `kernel/src/jobs/queue/` (never write
  custom lease code). Jobs run at least once and must be idempotent.
- Durable workflows are SQLite state machines with idempotency keys and startup
  recovery. Busy DB puts jobs back without spending attempts or failing work.
- Discover background work queues ONLY from `catalog/src/discover/due.rs`
  (`clock_pass` gated by `DISCOVER_WARMER_ENABLED`, `visit`, `queue_now`),
  including `discover.mixes` (once a UTC day + when first pool lands) and
  `discover.app_lists` (after mixes, weekly set, or section switch save).
  Schedule eligibility lives in `engine/schedule.rs`. ListenBrainz history jobs
  (`listens.import`, `listens.sync`) queue only via `media/src/history/due.rs`,
  uploads, or running steps.
- **Spotify sync** (`acquire/src/spotify_sync/`): one job kind keyed per
  playlist (queued by due tick, switch, grant decision, reconnect, import
  route, or kept album). Reads tracks only when `snapshot_id` changed or once a
  day (Liked Songs newest-first until first already-taken song), appends new
  tracks atomically with `catalog_playlist_source_songs` (Liked Songs at top),
  never removes/reorders/duplicates. Plain users require admin grant approval
  before requesting (still resolving albums). Each pass caps at 25 song
  requests, 25 album lookups, and 25 MB reads; waits on full quota; never
  re-asks a followed-up song, except once by itself when the library holds
  its album without it; ignores Discover feedback.

## Outbound HTTP, rate table and hostile servers

- Every HTTP client comes from `kernel/src/http_client.rs`.
- **One way out to the internet**: every external service (metadata providers,
  Spotify, plex.tv, HIBP, OIDC discovery, GitHub, Newznab indexers, etc.) goes
  through `server/providers/`, whose executor owns pacing, retries, and
  `Retry-After` using **`server/providers/src/rates.rs`** as the single source
  of truth (each row holds its verified rate, basis, and `verified_on` date;
  only raise/change a limit after re-verifying against provider docs). Callers
  always pass explicit `RequestPriority` (`UserInitiated` vs `BackgroundSync`;
  never a default). `providers_gate.rs` and `providers_core.rs` enforce this.
- **User-run services** (no rate limiter): media servers (Jellyfin, Navidrome,
  Plex) go only through `ConnectionResolver::client` + `RemoteHttp`
  (`media/src/remotes/`, with small per-source concurrency bound on interactive
  API reads; images/streams/background outside it). LAN acquisition clients
  (slskd, SABnzbd, NZBGet, Lidarr, Prowlarr, Deemix) keep one factory client
  each sharing `acquire/src/http.rs`.
- **Redirect & SSRF safety**: slskd, Prowlarr, and Newznab follow redirects
  only on same host+port and never https->http (`same_host_redirects` /
  `same_host_redirect`). NZB grab links/redirects enforce `check_web_url` /
  `web_hop` (no credentials, no https->http, no public->private hop, never pass
  refused URLs to `addurl`). Deemix (`acquire/src/deemix/client.rs`) calls only
  its listed safe routes, follows no redirects, and stores no Deezer login.
- Keep 401/403, 404, and 400 distinct; raw transport errors never reach
  responses. Fixed outside addresses live only in `bootstrap::Outbound::live()`
  (never env/settings).
- **Hostile-server rule** (includes user media servers & download clients):
  read bodies only via `http_client::read_capped` (or `read_capped_to` for
  streamed files), validate inputs and construct URLs from parsed bases (never
  string-join), and relay bytes only under our short content-type allowlist
  with `nosniff` and sandbox policy.
- **Setup guide** (`/settings/setup`): read-only suggestions via `lan_probe`
  (fixed host/ports in `Outbound`, one unauthenticated GET each, no redirects,
  3 s total cap, `read_capped` into typed structs, private/loopback only,
  directory listings without reading files or symlinks). Never writes settings
  automatically.
- **`entry_cover`** (`kernel/src/entry_cover.rs`): every user-supplied cover
  URL shown to others (playlists, presence, shared YouTube) passes through
  `entry_cover` on write and read (own `/api/v3/` image routes or https on
  exact/owned art-host allowlist; else cleared).

## MetaBrainz and ListenBrainz fleet budget

- MetaBrainz enforces aggregate limits across ALL installs. Cache answers as
  long as valid, never refetch what kept rows answer, ask the user's chosen
  source first, and state calls/day for one active install in any change adding
  calls.
- **User-Agent**: `DroppedNeedleApp/v<version> (<contact>; <site>)`. Never
  change or spoof it without MetaBrainz agreement.
- **Daily background ceiling**: background MB/LB reads for Discover and history
  import/sync (via `ReadBudget` / `KeptFacts`) increment
  `catalog_background_read_days` only when a request goes out and stop at
  `facts::plan::ceiling`: `60 + 30 * active_users_7d` (max 300; 0 if no user
  seen in 7 days, measured strictly by `droppedneedle_auth::sqlite::seen_since`).
- **Fresh releases**: one install-wide unauthenticated feed fetched by
  `discover.fresh_feed` (`catalog/src/discover/listening/fresh.rs`) at most
  twice per UTC day and cached under one key (never per-person, readers never
  dial out).
- **Similar artists**: one answer per artist via
  `catalog/src/discover/listening/similar.rs` (LB labs co-listening stored in
  `catalog_artist_neighbours` + `catalog_artist_listeners`, ranked by
  `score / listeners^FAME_EXPONENT`, never raw listen counts). First labs
  failure cools down labs for the pass.

## Custom Home cards and named external feeds

- `app_custom_cards`, `app_custom_card_state`, and `app_card_feeds` belong to
  `[app]`; shared house layouts may reference only `scope = 'house'` snapshots,
  never personal cards.
- Code cards execute ONLY inside `/api/v3/custom-cards/runtime`
  (`sandbox="allow-scripts"`, never `allow-same-origin`, `connect-src 'none'`,
  fixed-height plates, no iframe self-resizing) over a per-card
  `MessageChannel` enforcing manifest capabilities, user click gestures, parent
  CSP, and `custom_cards.code_cards_policy` (default `admins_only`; `off`
  disables all). `server/src/cards/runtime.rs` and `plugins/src/panel.rs` are
  the sole routes permitted `script-src 'unsafe-inline'` (opaque sandboxed
  origin, no network).
- External card data comes only via admin-allowed `publisher` plugin routes
  (`[[route]] cards = true`) or admin-configured `app_card_feeds` (slug lookup,
  encrypted secret header via `Crypto`, explicit `allow_lan` split blocking
  cloud metadata & public->LAN hops, 5 s deadline, 256 KiB cap, `quick-xml`
  RSS/JSON parsing, `Unavailable::CardFeed` 502, singleflight TTL cache >= 60s,
  fetched strictly via `card_feed_public()` / `card_feed()` with redirects off
  and `.no_proxy()`, gated by `providers_gate.rs`).
- **Admin-listed scrobble servers** (`media/src/scrobblers/`): ListenBrainz-
  compatible Koito/Maloja-style servers an admin configures (up to 10) and
  each person links with their own token, for scrobbling and Now Playing only.
  They use `card_feed()` (no proxy, redirects off, always-blocked addresses
  refused on lookup, literal and connected peer), never `providers`, the rate
  table, MetaBrainz/ListenBrainz budget or Discover/history reads; official
  MetaBrainz hosts are refused at save. A token is only sent to the address it
  was linked against; a URL change clears tokens and waiting sends.

## Discover product rules

- **Seeds**: one function `weighted_seeds` (`catalog/src/discover/queue/seeds.rs`)
  weighing plays, imported listens (deduped against local plays via
  `SAME_PLAY_MS`), hearts, ratings (track ratings count once per artist and
  verified recording, the latest), follows, playlists, requests, Later pile,
  "know already" albums, stated artists, and user's own linked accounts (LB top
  artists only while imported history is not current), reading taste build once
  present; library tops up short lists only. `phase` tuning zeroes play/listen
  weight while keeping explicit choices and known-artist status. Seeds require
  `MIN_WEIGHT` or `SEED_PLAYS` without negative ratings (`Tally::is_seed`).
  Never resolve a shared media-server account (`source_gates.rs`).
- **Feedback filter**: `catalog_discover_feedback` (`No`, `Know it already`,
  `Not this artist`, `Not now`) applied via `catalog/src/discover/feedback.rs`
  on EVERY recommending surface (including the whole Weekly Mix, whose
  auto-requests fail closed if unreadable). Does not filter charts,
  library, history, search, or artist pages.
- **Album gate**: `may_offer` (`catalog/src/discover/listening/gate.rs`) runs
  on every Discover album read (albums/EPs only, excluding Live, Demo,
  Compilation, Soundtrack, Remix, DJ-mix, Spokenword, Interview, Audiobook,
  Audio drama; "New from your artists" excludes only the last seven via
  `never_offered`).
- **Candidate pool & ranking** (`catalog/src/discover/engine/`): excludes
  albums in the person's library, fetching, played, feedback-filtered,
  turned-off sources (LB picks; co-listening/library/MB cannot be disabled),
  known artists (taste rows or MBID library artists credited on an album
  their library shows), and special-purpose IDs; re-checks live state on read
  (`pool_store::ranked`). Every library read here keeps the person's view
  through `MineRule` (`local/view/kept.rs`); an album on the server outside
  their library stays a candidate, marked by `place`. One album per artist, never padded. Ordered
  deterministically by `rank::tilted` (support tilted by `depth`: home ground /
  next door / far out; `HUB_SHARE` multi-group filter; saving depth queues pool
  rebuild). Band-link (`thread`) candidates append after the cut and share
  `SEED_PICKS` caps.
- **Reasons & "Why this?"**: built in `engine/reason.rs` strictly from stored
  paths (no numeric score/share/rank exposed; omit picks naming dropped seeds).
- **Weekly set** (`engine/weekly.rs`): built once/week by `discover.weekly_set`
  from stored rows only (up to 8 new-artist picks from co-listening or band
  links, never service picks; waits up to 6 h on first visit while linked
  history import runs; never deals from stale/wrong-depth pool; immutable once
  kept; failure keeps last week's and explains why).
- **Saved sections & Daily Mixes**: partial Discover failures keep previous
  good sections (< 1 week old, same variant, noted in `section_states`).
  `discover.mixes` builds one Daily Mix per taste group once/UTC day; sound
  matches are library-only; new tracks require a configured non-library source
  + user's LB link and count toward `catalog_background_read_days`.

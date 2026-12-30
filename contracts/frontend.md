# Frontend (SvelteKit, Svelte 5, TypeScript) Guide

Read before editing anything under `frontend/**`. (`frontend/eslint.config.js`
enforces Svelte 5 runes, no `any`, `features/public.json` boundaries, typed
`api` client usage, kit primitives over raw buttons/cards/inputs/`<dialog>`/
`confirm()`, `withBasePath`, `SafeHtml`, no static `style="..."`, and
`settingsHref`/`profileHref`.)

## Architecture and state

- SPA only (`ssr = false`, `adapter-static`, thin route loaders) organized by
  feature in `src/lib/features/<name>/` (`components/`, `queries/`, `state/`).
  Shared layers: `lib/ui` (kit), `lib/media`, `lib/shell`, `lib/queries`.
- Stores hold client/session state only (never server domain data). Per-user
  browser choices go through `createUserChoice`
  (`lib/stores/userChoice.svelte.ts`), never custom `localStorage`.
- **Single registries**:
  - App nav: `lib/shell/navItems.ts`.
  - Discover tabs: `DISCOVER_PAGES` in `lib/features/discover/state/discoverPages.ts`.
  - Discover & Home sections: `server/catalog/src/discover/sections.rs`.
  - Settings pages & Profile sections: `lib/features/settings/state/settingsPages.ts`.

## Data fetching, caching and perceived speed

- Fetch server data via `get<Thing>Query` hooks in each feature's `queries/`,
  using the typed `api` client with forwarded `AbortSignal` and generated
  OpenAPI types (`make contract-write`).
- **Keys & invalidations**: build keys only via `lib/queries/keys.ts` with scope
  first (`user:<id>`, `signed-out`, `shared`, `admin`) so caches never leak
  across accounts (`meta.persist` for browser persistence, `meta.provider` when
  provider-dependent). Mutations use `createAppMutation` with named effects in
  `lib/queries/effects.ts` (read its header; sole invalidation home).
- **Perceived speed without hurting UX**: keep navigation instant with
  `STALE_DEFAULT` (60s) / `STALE_SLOW` (30m), 5-min `gcTime`, and 7-day
  IndexedDB SWR (`PERSIST`, `firstPageOnly` on infinite lists). Pass
  `removePersisted: true` only when stale paint would be actively wrong; prefer
  optimistic / `setQueryDataWithPersister` updates for instant feedback (hearts,
  ratings, toggles).
- **No waterfalls or polling**: run independent queries in parallel, subscribe
  to `MuxEventStream` (`lib/queries/events/dispatcher.ts`) instead of timers
  (use `muxEventStream.hold()` only when hidden tabs must hear events), debounce
  search, and use `$state.raw` + pagination/windowing for large track lists.
- **Reactivity**: prefer `$derived` and event callbacks over `$effect`. Guard
  any form-seeding effect against background refetches. Never set
  `notifyOnChangeProps` (breaks `lib/queries/watchAnswers.ts`).
- **Settings & Profile forms**: use `createSettingsSection` (read
  `src/lib/ui/settingsSection.svelte.ts` header). Settings pages fold
  `SettingsRow`s under one `createSettingsPage` + `SettingsPageBar`; Profile
  uses `createProfileSection` (choices save immediately, typed text has row
  Save); shared-record forms pass `split`. New server-wide settings go on an
  existing Settings page, per-person settings on Profile (new pages are a
  maintainer call; never Advanced/Other/Misc).

## Visual craft, UI kit and bundle discipline

- **Visual identity & screen families**: DroppedNeedle is an ambitious,
  expressive record-shop print UI ("Controlled Chaos"), never a sterile admin
  template or narrow centered row box where a visual screen belongs. Match the
  screen's family and closest sibling before laying it out:
  - *Expressive screens* (Home, Discover, Library, Album, Artist, Genre, Search,
    Playlists, import hubs like `/playlists/spotify`, Following, Events,
    Listening Room, media server hubs): full-width visual rhythm, bold Anton
    display headers, torn-paper motifs or cover grids (`dn-list-grid`,
    `MediaTile`, `PlaylistMosaic`, `CoverPlaceholder`), clear status + one main
    action at the top.
  - *Working screens* (Settings, Library Management, Downloads, Requests,
    Profile, dialog bodies): calm, solid rows/forms/tables with zero background
    texture, keeping the same record-shop typography, mono metadata, and paper
    confirms for file writes.
  - Keep status and next action obvious in under ten seconds, 44px touch
    targets, and every state (loading skeleton, empty, error, unlinked, 390px
    phone) designed.
- **Tokens & kit**: Tailwind v4 + daisyUI themes + named tokens (`muted`,
  `title`, `action`, `paper`, `focus`, `edge`, `line`) in `src/theme.css`; no
  raw hex/rgb/oklch colours in components. Build on `src/lib/ui` and
  `src/lib/media` (`QueryBoundary`, Lucide icons, `AlbumImage`, `ArtistImage`,
  `CoverPlaceholder`); missing looks become kit variants, not one-offs. Never
  use coloured left-edge accent bars (uniform 1px borders). Use `$lib/ui/motion`
  for transitions (`prefers-reduced-motion` is global; `motion-keep` opts in).
- **Library Management containers**: read-only -> `SideDrawer`; multi-step
  decisions -> `Modal size="sheet"`; file-write confirms -> `ConfirmDialog`
  (`paper`, `tone="warning"`); typed `CONFIRM` strictly for irreversible
  deletions (`Purge original backups`, `Empty Recycle Bin`).
- **Bundle & media speed**: enforce `frontend/scripts/home-budget.mjs` (<= 100
  files, <= 292 KB brotli Home, <= 123 KB largest chunk, <= 8.5 MB `build/`).
  Lazy-load heavy editors/panels (`@codemirror`, `BoardEditor`, Card Studio,
  `marked`, `dompurify`, optional playback sources) off *all* initial route
  chunks. Use `loading="lazy"`, `decoding="async"`, sized artwork, skip cover
  fetches when `art_missing` is set, and revoke any `URL.createObjectURL`.

## Web player

- Transitions go solely through `player/playback/transition.ts`. The two Web
  Audio `<audio>` decks and the single unrouted preview `<audio>` slot (for
  cross-origin 30s previews, unlocked in `unlockIdleDecks()` and never connected
  to `MediaElementAudioSourceNode`) are handed out only by `audioElement.ts`.
  Crossfades adjust engine gain, never `element.volume` (only
  `PreviewAudioSource` ramps its unrouted element for its 2s end fade-out).
  Claim `navigator.audioSession = "playback"` where supported.
- Unowned queues go through `player/state/sharedQueue.svelte.ts` (never touches
  or saves the user's own queue); paged queue loaders abort cleanly. Own
  playback session persists only via `player/state/storedSession.ts`.

## CSP, links, custom CSS and testing

- **Custom CSS & `data-part`**: runtime custom CSS
  (`lib/stores/customCss.svelte.ts`) shares `customCssRules.json` with
  `server/src/appearance/check.rs` and clears on sign-out. `data-part` hooks
  (`part()` in `lib/ui/parts.ts`, documented in `docs/custom-css.md`, pinned by
  `parts.spec.ts`) are a public contract; renames/removals need release notes.
- **Links & markup**: external text renders as plain text; sanitized HTML only
  via `SafeHtml`; in-app links via `withBasePath`, external links via
  `outsideLink`, guide links via `docsUrl`.
- **Testing**: specs sit beside code, use `renderWithQuery` + awaited locator
  assertions (never `querySelector`) + typed `fakeApi` (`lib/test/api.ts`).
  Never mock query modules, the API client, or TanStack Query. Pure non-DOM
  logic belongs in Node `.spec.ts` (if meeting the keep bar), not browser specs.
  Run every spec mocking a changed module alongside touched specs.

## Hard boundaries

- Never violate strict CSP (no inline scripts, `eval`, `<style>` in markup,
  static `style="..."`, or unapproved outside hosts) - security boundary.
- Never omit user scope from TanStack Query keys - prevents cross-account cache
  leaks.
- Never render raw untrusted markup (`{@html}`) or open non-http(s) external
  links - XSS protection.

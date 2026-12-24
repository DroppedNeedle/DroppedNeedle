# Frontend (SvelteKit, Svelte 5, TypeScript) Contract

Triggered by: any edit under `frontend/**`. Read `AGENTS.md` first.
ESLint AST rules in `frontend/eslint.config.js` enforce many of these rules
automatically.

## Architecture and feature boundaries

- SPA only (`ssr = false`, `adapter-static`, thin load functions).
- Svelte 5 runes only (`$props()`, `$state`, `$derived`, callback props). No
  `export let`, `$:`, `createEventDispatcher`, or `any`.
- Organize code by feature in `src/lib/features/<name>/` (`components/`,
  `queries/`, `state/`). Cross-feature imports may target ONLY paths listed in
  `src/lib/features/public.json` (enforced by ESLint + spec). Shared layers:
  `lib/ui` (the kit), `lib/media`, `lib/shell`, `lib/queries`.
- Stores hold client and session state only (never server-fetched domain data).
- A choice kept per person in the browser goes through `createUserChoice`
  (`lib/stores/userChoice.svelte.ts`), never its own localStorage code.

## Data fetching, caching and reactivity

- All server data uses TanStack Query in each feature's `queries/` as
  `get<Thing>Query` hooks (one file per small feature; hook names its route, no
  alias files). Requests go strictly through the typed `api` client with URL
  builders and forwarded `AbortSignal`. Query params and `DELETE` bodies come
  from the generated contract (`frontend/src/lib/api/v3/openapi.d.ts`, updated
  via `make contract-write`); no untyped client methods.
- **Query keys**: always built from factory helpers on `lib/queries/keys.ts`
  (never inline arrays) with scope first (`user:<id>`, `signed-out`, `shared`,
  `admin`) so user caches never leak across accounts. Persist to browser only
  when `meta.persist` is set; queries depending on the active metadata source
  set `meta.provider` so switching sources drops them.
- **Mutations & invalidations**: hooks are `create<Action>Mutation` built with
  `createAppMutation`, declaring named effects from `lib/queries/effects.ts`
  (`() => []` if nothing cached changes). ONLY `lib/queries/effects.ts`
  invalidates queries (using `setQueryDataWithPersister` /
  `invalidateQueriesWithPersister` and keys from `lib/queries/featureKeys.ts`
  so `effects.ts` imports no feature hooks). Prefer narrow scoped keys over
  broad `.all()` / `everyScope` sweeps.
- **Server events**: flow through one typed dispatcher
  (`lib/queries/events/dispatcher.ts`) keyed by the contract's event union.
- **Reactivity**: prefer `$derived` and event callbacks over `$effect`; use
  `$state.raw` for large immutable arrays where deep proxies add churn. Any
  effect seeding a form from `query.data` must guard itself against re-running
  on background query refetches. `lib/queries/watchAnswers.ts` makes a query's
  answer reach values first read behind another query's; never set
  `notifyOnChangeProps`, which undoes that or re-runs readers on every refetch.
- **Settings forms**: use `createSettingsSection`
  (`src/lib/ui/settingsSection.svelte.ts`) for draft, dirty tracking, save,
  test, `SECRET_MASK` mask-means-keep, and unsaved-changes guard - never
  hand-roll settings form state. Settings pages and Profile sections are
  folded `SettingsRow`s (`rowsPage.svelte.ts`). A Settings page has one save
  bar (`createSettingsPage`, `SettingsPageBar`): every section made inside it
  joins that bar. A Profile section is folded rows with no page bar
  (`createProfileSection`): a choice saves at once, typed text has its own
  Save in its row, and a save over a record other rows share sends only its
  own change. Outside both, a form keeps its own `SaveBar`.
  A form over a record other pages also edit passes `split`: its save reads
  the record again and sends only its own changes. A new setting goes on the
  Settings page that already holds what it changes when it affects everyone,
  and on Profile when it affects only the person; a new Settings page is the
  maintainer's call, and never one named Advanced, Other or Misc.

## UI kit, tokens, navigation and motion

- **Visual identity & screen families**: DroppedNeedle is an ambitious,
  expressive record-shop print UI ("Controlled Chaos"), never a sterile
  admin template or a narrow centered row box where a visual screen belongs.
  Before laying out a screen, match its family and closest sibling:
  - *Expressive screens* (Home, Discover, Library, Album, Artist, Genre,
    Search, Playlists, import hubs like `/playlists/spotify`, Following,
    Events, Listening Room, media server hubs): full-width visual rhythm,
    bold Anton display headers, torn-paper motifs or cover art grids
    (`dn-list-grid`, `MediaTile`, `PlaylistMosaic`, `CoverPlaceholder`
    sleeves), clear status + one main action at the top.
  - *Working screens* (Settings, Library Management, Downloads, Requests,
    Profile, dialog bodies): calm, solid rows/forms/tables with zero
    background texture, while keeping the same record-shop typography,
    mono metadata, and paper confirms for file writes.
  - Push for creative, unmistakable DroppedNeedle craft without sacrificing
    usability: status and next action stay obvious in under ten seconds,
    touch targets stay 44px, and every state (loading skeleton, empty,
    error, unlinked, phone 390px) is designed.
- Tailwind v4 with daisyUI themes and named tokens (`muted`, `title`, `action`,
  `paper`, `focus`, `edge`, `line`) in `src/theme.css`; no raw hex/rgb/oklch
  colours in components.
- Build on `src/lib/ui` (inspect component header comments in `src/lib/ui/` and
  `src/lib/media/` before adding anything) - never hand-write buttons, cards,
  text inputs, modals, confirms, form rows, `<dialog>`, `confirm()`, or query
  loading/error/empty ladders (`QueryBoundary`). Missing looks become kit
  variants, never screen one-offs.
- Never mark selection/current/highlight with a coloured left-edge stripe
  (`border-left` accent or inset left shadow); use uniform 1px borders.
- Icons: Lucide. Artwork: `AlbumImage`, `ArtistImage`, `*Skeleton`, and
  `CoverPlaceholder` (deterministic colour pair from item id, never grey boxes
  or hand-drawn icons). When a library view sets `art_missing`, do not request
  its cover URL.
- Styles: `app.css` holds tokens, fonts, keyframes, and `@utility`; component
  styles live in component `<style>` blocks or shared adjacent stylesheets. One
  `prefers-reduced-motion` rule stops motion globally (`motion-keep` opts in
  meaningful motion); Svelte transitions come from `$lib/ui/motion`.
- **Library Management containers & confirms**: read-only inspection ->
  `SideDrawer`; multi-step decisions/customization/resolution -> `Modal
  size="sheet"`; file-write confirms -> `ConfirmDialog` (`paper`,
  `tone="warning"`); typed `CONFIRM` strictly for irreversible deletions
  (`Purge original backups`, `Empty Recycle Bin`).
- **Single navigation & section registries**:
  - App navigation: `lib/shell/navItems.ts` (sidebar, bottom bar, More sheet).
  - Discover tabs: `DISCOVER_PAGES` in
    `lib/features/discover/state/discoverPages.ts`.
  - Discover & Home sections: `server/catalog/src/discover/sections.rs`.
  - Settings pages, Profile sections and the block each row is, one set of
    ids across both: `lib/features/settings/state/settingsPages.ts`, the only
    source of links into Settings and Profile (`settingsHref`, `profileHref`).
- **Bundle discipline**: keep heavy on-demand editors (`@codemirror`,
  `BoardEditor`, Card Studio, `marked`, `dompurify`) lazy-loaded off initial
  route chunks (`frontend/scripts/home-budget.mjs` enforces Home's budget).

## Web player

- Track transitions go solely through `player/playback/transition.ts` (starts
  next deck, schedules gains, ends tails). The two Web Audio `<audio>` decks
  and the single unrouted preview `<audio>` slot (for cross-origin 30s
  previews, unlocked in `unlockIdleDecks()` and never connected to
  `MediaElementAudioSourceNode`) are handed out only by `audioElement.ts`.
  Crossfades adjust engine gain, never `element.volume` (only `PreviewAudioSource`
  ramps its unrouted element's volume for its 2s end fade-out). Claim
  `navigator.audioSession = "playback"` where supported so iOS continues with
  screen locked.
- A queue the player does not own goes through
  `player/state/sharedQueue.svelte.ts`. While one has the player, nothing of
  the person's own queue is saved or taken up. Whoever adds songs to a queue
  in pages hands `playQueue` its loader, and stops once that is aborted. A
  page that must hear events while hidden holds the stream with
  `muxEventStream.hold()`.
- The person's own session is stored only by `player/state/storedSession.ts`.

## CSP, links, custom CSS and `data-part`

- Strict CSP: no inline scripts, no `eval`, no `<style>` or static
  `style="..."` in markup (use Svelte style bindings), outside hosts only from
  `server/src/security_headers.rs`. Browser journeys fail on CSP violations.
- Runtime custom CSS (`lib/stores/customCss.svelte.ts`) applies site then user
  CSS, clears on sign-out, and validates against `lib/stores/customCssRules.json`
  (shared with authoritative server check `server/src/appearance/check.rs`).
- Public style hooks (`data-part` via `part()` in `lib/ui/parts.ts`) are a
  public contract documented in `docs/custom-css.md` and pinned by
  `parts.spec.ts`; renames/removals require release-note announcements.
- External text renders as plain text; sanitized markup goes only through
  `SafeHtml` (never raw `{@html}`). In-app links and `goto` use `withBasePath`;
  external links use `outsideLink` (http/https only); documentation links use
  `docsUrl` (`lib/ui/docsUrl.ts`, pointing to `https://droppedneedle.com/docs/`,
  bound through `outsideLink`).

## Frontend testing

- Specs sit beside the code, use `render()` with awaited locator assertions
  (never `querySelector`), fake the API with typed contract fixtures via
  `lib/test/api.ts`, and render with a real `QueryClient` (`renderWithQuery`).
  Never mock query modules, the API client, or TanStack Query.
- Pure logic with no DOM belongs in fast Node `.spec.ts` files (if it meets the
  keep bar), never Playwright browser specs (`*.svelte.spec.ts`).
- When editing a frontend module, run every spec that mocks it as well as the
  touched specs.

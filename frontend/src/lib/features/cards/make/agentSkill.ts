// The agent skill: everything a coding agent needs to write a Code card for
// this server, built from the bridge's own registry and the frame's own
// contract, so it can never teach a read the bridge does not serve. It
// holds no library contents, names or ids, and nothing about who copies it.
// The live parts (plugin routes and named feeds an admin set up) are passed
// in, and list only names, methods and the admin's own notes.
import { ALLOWED_OPEN_ROOTS } from '../bridge/actions';
import type { CardAction } from '../queries/cards.svelte';
import { ACTION_REGISTRY, READ_FEED_LIST, type CanonicalReadId } from '../runtime/manifest';
import { SYNCED_CSS_TOKENS } from '../runtime/theme';

/** A plugin route an admin allowed for cards. */
export interface SkillPluginRoute {
	plugin: string;
	method: 'GET' | 'POST' | 'DELETE';
	path: string;
	description?: string;
}

/** A named read-only feed this viewer may read. */
export interface SkillNamedFeed {
	slug: string;
	format: 'json' | 'rss';
	description?: string;
}

export interface AgentSkillOptions {
	pluginRoutes?: readonly SkillPluginRoute[];
	namedFeeds?: readonly SkillNamedFeed[];
}

// What each read takes. Keyed by every read id, so a new read cannot ship
// without a line here.
const READ_PARAMS: Record<CanonicalReadId, string> = {
	'library.stats': '',
	'library.albums':
		'limit, offset, sort (name, date_added, year, artist, random, rediscover), order, seed, q, artist_id, genre, decade, year_from, year_to, lossless, format, rating (1-5), rating_mode (at_least, at_most), favorites',
	'library.artists':
		'limit, offset, sort (name, album_count, appearance_count, my_plays, date_added), order, q, favorites, include_play_stats',
	'library.tracks':
		'limit, offset, sort (title, date_added, artist, album, random), order, seed, q, album_id, artist_id, genre, formats (comma-separated, e.g. flac,mp3), lossless, favorites, include_play_stats',
	'library.genres': '',
	'library.decades': '',
	'library.formats': '',
	'library.album_tracks': 'album_id (required), limit, offset',
	'library.artist': 'artist_id (required)',
	'library.artist_albums': 'artist_id (required), limit',
	'library.artist_gap': 'artist_id (required), limit (up to 12)',
	'playlists.list': 'limit',
	'playlists.tracks': 'playlist_id (required), limit',
	'smart_playlists.list': 'limit',
	'smart_playlists.tracks': 'playlist_id (required), limit',
	'listening.recent': 'limit',
	'listening.top_albums': 'limit',
	'listening.year': 'year (this year when left out)',
	'discover.pick': '',
	'discover.week': '',
	'discover.later': 'limit',
	'following.concerts': 'limit',
	'following.releases': 'limit, days (1-365), include_owned',
	'requests.mine': 'limit',
	'player.now': 'also dn.player.state and dn.on("player", fn)',
	'sound.clock': '',
	'sound.tags': 'view (mine, server), selected',
	'admin.downloads': 'limit, status',
	'admin.health': '',
	'admin.audio_health': ''
};

const ACTION_CALLS: Record<CardAction, string> = {
	play: 'dn.player.play(ref, { shuffle })',
	queue: 'dn.player.queue(ref, { next })',
	control: 'dn.player.toggle(), .next(), .previous(), .seek(seconds)',
	open: 'dn.open(path)',
	favorite: 'dn.favorite(ref, on)',
	rate: 'dn.rate(ref, stars)'
};

const EXAMPLE_MANIFEST = `{
  "api": 1,
  "name": "Random album",
  "description": "One shuffled album from the library",
  "sizes": ["half", "three_quarter", "full"],
  "rows": [1, 2],
  "stock": "plain",
  "reads": ["library.albums"],
  "does": ["play", "open"]
}`;

const CARD_CLASSES = [
	'.dn-kicker (a small mono label)',
	'.dn-title (an Anton headline)',
	'.dn-figure (a big tabular number)',
	'.dn-cover (a square cover image)',
	'.dn-chip (a small status pill)',
	'.dn-btn (an outline button)',
	'.dn-btn--play (the one acid button)',
	'.dn-sr-only (text for screen readers only)'
];

function readLine(
	id: CanonicalReadId,
	description: string,
	adminOnly: boolean,
	personalOnly: boolean
) {
	const notes = [adminOnly ? 'admins only' : '', personalOnly ? 'not on house cards' : ''].filter(
		Boolean
	);
	const params = READ_PARAMS[id];
	return [
		`- ${id}: ${description}${notes.length ? ` (${notes.join(', ')})` : ''}`,
		params ? `  params: ${params}` : ''
	]
		.filter(Boolean)
		.join('\n');
}

function plainText(text: string | undefined, max = 200): string {
	return (text ?? '').replace(/\s+/g, ' ').trim().slice(0, max);
}

function serverSection(options: AgentSkillOptions): string {
	const routes = options.pluginRoutes ?? [];
	const feeds = options.namedFeeds ?? [];
	const routeLines = routes.length
		? routes.map((route) => {
				const note = plainText(route.description, 120);
				return `- ${route.plugin}  ${route.method} ${route.path}${note ? `  ${note}` : ''}`;
			})
		: ['- None set up. Do not use dn.plugin.'];
	const feedLines = feeds.length
		? feeds.map((feed) => {
				const note = plainText(feed.description);
				return `- ${feed.slug}  ${feed.format.toUpperCase()}${note ? `  ${note}` : ''}`;
			})
		: ['- None set up. Do not use dn.feed.'];
	return [
		'## On this server',
		'Plugin routes cards may call (declare each in "plugins"):',
		...routeLines,
		'',
		'Named feeds cards may read (declare each slug in "feeds"):',
		...feedLines,
		'Read a feed once and look at what comes back before you draw it.',
		'Never invent a plugin route or a feed that is not listed here.'
	].join('\n');
}

/** The skill as markdown, ready to paste into a coding agent. */
export function buildAgentSkill(options: AgentSkillOptions = {}): string {
	const reads = READ_FEED_LIST.map((entry) =>
		readLine(entry.id, entry.description, entry.adminOnly, entry.personalOnly)
	);
	const actions = (Object.keys(ACTION_REGISTRY) as CardAction[]).map(
		(action) => `- ${action}: ${ACTION_CALLS[action]}. ${ACTION_REGISTRY[action].description}`
	);
	const tokens = SYNCED_CSS_TOKENS.filter((token) => token.startsWith('--')).join(', ');

	return [
		'# Make a DroppedNeedle Code card',
		'',
		"DroppedNeedle is a self-hosted music library. A Code card is one small HTML file that draws on the person's Home page, inside a sealed frame with no network of its own.",
		'',
		'## Your job',
		'Ask the person what they want the card to show and do. Then reply with ONE complete HTML file in ONE ```html code block, and nothing after it. Keep it under 64 KB.',
		'',
		'## The file',
		'1. A manifest first: <script type="application/json" id="dn-card">{...}</script>',
		'2. A <style> block.',
		'3. Your markup.',
		'4. One <script type="module"> block. Top-level await works; window.dn is ready.',
		'',
		'Manifest fields:',
		'- api: 1 (required)',
		'- name: 1-60 characters (required); description: up to 200',
		'- sizes: any of "quarter", "half", "three_quarter", "full". Default ["half", "three_quarter", "full"]. The first is where it lands. No "full" with paper stock.',
		'- rows: any of 1, 2, 3. Default [1]. The first is where it lands.',
		'- stock: "plain" (default), "bordered" or "paper"',
		'- reads: up to 8 read ids from the list below',
		'- does: up to 6 of play, queue, control, open, favorite, rate',
		'- storage: true to keep notes with dn.storage',
		'- plugins: up to 8 of { "plugin": "name", "method": "GET" | "POST" | "DELETE", "path": "a/b" }',
		'- feeds: up to 4 named feed slugs',
		'- settings: up to 6 of { "id", "type", "label", "default" }; type is artist, genre, playlist, text, number, switch or choice (choice takes "options", number takes "min" and "max", text takes "max_length")',
		'Declare a word, then call the function with the same name. Anything not declared is refused, and the person sees every line before they add the card.',
		'',
		'Example manifest:',
		'```json',
		EXAMPLE_MANIFEST,
		'```',
		'',
		'## Reads: dn.read(id, params) answers a promise of JSON',
		...reads,
		'',
		'## Actions: each needs its word in "does" and runs only inside a click in the card',
		...actions,
		'A ref is { kind, id }: kind is album, artist, track, playlist or smart_playlist, and id comes from a read. A track ref to play or queue also carries its album_id.',
		`dn.open(path) takes an in-app path starting with one of: ${[...ALLOWED_OPEN_ROOTS].map((root) => `/${root}`).join(', ')}. Album and artist pages are /album/<id> and /artist/<id>.`,
		'',
		'## Everything else on window.dn',
		'- dn.cover(ref, { size: 250 | 500 }): a blob: URL for a cover, or null when there is none. Use it as an <img> src.',
		'- dn.storage.get(key), .set(key, value), .delete(key), .list(), .clear(): needs "storage": true. Per person and card, 32 keys, 16 KB a value, 64 KB in all.',
		'- dn.feed(slug): an admin\'s named read-only feed, needs the slug in "feeds".',
		'- dn.plugin.get(plugin, path, query), .post(plugin, path, body), .delete(plugin, path, body): needs the route in "plugins". Writes run only inside a click.',
		"- dn.size: { width, rows, look, w, h, phone }. dn.theme: { name, surface, reduced_motion }. dn.settings: this spot's values. dn.spot: this spot's id. dn.visible.",
		"- dn.on('size' | 'theme' | 'visibility' | 'player', fn) returns a function that stops listening. fn gets the new dn.size, dn.theme, true or false for visibility, or dn.player.state.",
		'- dn.log(...args): a line in the Console the person sees while editing.',
		"A refused call rejects with { code, message }; code is undeclared, unavailable, needs_click, rate_limited, too_big or failed. Catch it and draw a short line, don't throw.",
		'Reads are limited to 30 a minute and 4 at once; actions to 2 a second.',
		'',
		serverSection(options),
		'',
		'## Size',
		'The card is a fixed box: it never scrolls or grows. Read dn.size and lay out for it.',
		'Looks: narrow under 320px, medium under 640px, wide under 960px, full beyond. Design every look the manifest offers.',
		"Redraw on dn.on('size'). Stop timers and animation while dn.on('visibility') says it is hidden.",
		'',
		'## Look (Controlled Chaos)',
		`- Colours only from the frame's CSS variables: ${tokens}. Never a hex colour: the card must work in Dark, Light and Midnight.`,
		'- var(--font-display) is Anton, uppercase, weight 400, for big titles only. var(--font-sans) for text. var(--font-mono) for counts, dates and labels, with font-variant-numeric: tabular-nums.',
		'- Borders are 1px all round. Never a thick coloured stripe on one edge.',
		'- One acid button at most (.dn-btn--play). Others are outline.',
		`- Ready classes: ${CARD_CLASSES.join(', ')}.`,
		'- Short copy. Hyphens, never em-dashes. No emojis.',
		'- No movement when dn.theme.reduced_motion is true.',
		'- Draw loading, empty and error states. An empty state is one short line, never fake rows.',
		'',
		'## Limits',
		'No fetch, XMLHttpRequest, WebSocket, localStorage, sessionStorage or cookies: they are blocked. No window.parent or window.top. No alert, confirm or prompt.',
		'No outside scripts, styles, fonts or images: covers come from dn.cover.',
		'The card cannot request or download music, touch library files, change settings or sign anyone in.',
		'',
		'Now ask the person what they want to make.'
	].join('\n');
}

/** The skill as markdown for authoring a single Custom Studio block. */
export function buildBlockAgentSkill(options: AgentSkillOptions = {}): string {
	const reads = READ_FEED_LIST.map((entry) =>
		readLine(entry.id, entry.description, entry.adminOnly, entry.personalOnly)
	);
	const actions = (Object.keys(ACTION_REGISTRY) as CardAction[]).map(
		(action) => `- ${action}: ${ACTION_CALLS[action]}. ${ACTION_REGISTRY[action].description}`
	);
	const tokens = SYNCED_CSS_TOKENS.filter((token) => token.startsWith('--')).join(', ');

	return [
		'# Make a DroppedNeedle Custom Studio block',
		'',
		'DroppedNeedle is a self-hosted music library. A Custom block sits inside a Card Studio card and runs inside a sealed frame with no network of its own.',
		'',
		'## Your job',
		'Ask the person what they want this block to show and do. Then reply with ONE HTML fragment in ONE ```html code block, and nothing after it. Keep it under 16 KB.',
		'',
		'## The fragment',
		'1. Optional capability hint (auto-imported on paste and stripped from the HTML): <script type="application/json" id="dn-block">{ "height": 112, "reads": ["library.albums"], "does": ["play"], "storage": false }</script>. Do not include sizes, rows, stock, name or settings: the parent Studio card owns those.',
		'2. A <style> block.',
		'3. Your markup.',
		'4. One <script type="module"> block. Top-level await works; window.dn is ready.',
		'',
		'Access is toggled in the block Access tab (or imported from the optional dn-block script):',
		'- height: 40 to 480 pixels (default 112)',
		'- reads: up to 8 read ids across the whole Studio card',
		'- does: up to 6 of play, queue, control, open, favorite, rate',
		'- storage: true to keep notes with dn.storage',
		'- plugins: up to 8 of { "plugin": "name", "method": "GET" | "POST" | "DELETE", "path": "a/b" }',
		'- feeds: up to 4 named feed slugs',
		'',
		'## Reads: dn.read(id, params) answers a promise of JSON',
		...reads,
		'',
		'## Actions: each needs its word enabled in Access and runs only inside a click in the block',
		...actions,
		'A ref is { kind, id }: kind is album, artist, track, playlist or smart_playlist, and id comes from a read. A track ref to play or queue also carries its album_id.',
		`dn.open(path) takes an in-app path starting with one of: ${[...ALLOWED_OPEN_ROOTS].map((root) => `/${root}`).join(', ')}. Album and artist pages are /album/<id> and /artist/<id>.`,
		'',
		'## Everything else on window.dn',
		'- dn.cover(ref, { size: 250 | 500 }): a blob: URL for a cover, or null when there is none. Use it as an <img> src.',
		'- dn.storage.get(key), .set(key, value), .delete(key), .list(), .clear(): needs storage enabled. Per person and card, 32 keys, 16 KB a value, 64 KB in all.',
		"- dn.feed(slug): an admin's named read-only feed, needs the slug enabled.",
		'- dn.plugin.get(plugin, path, query), .post(plugin, path, body), .delete(plugin, path, body): needs the route enabled. Writes run only inside a click.',
		"- dn.size: { width, rows, look, w, h, phone }. dn.theme: { name, surface, reduced_motion }. dn.spot: this block's spot id. dn.visible.",
		"- dn.on('size' | 'theme' | 'visibility' | 'player', fn) returns a function that stops listening.",
		'- dn.log(...args): a line in the Console the person sees while editing.',
		"A refused call rejects with { code, message }; code is undeclared, unavailable, needs_click, rate_limited, too_big or failed. Catch it and draw a short line, don't throw.",
		'',
		serverSection(options),
		'',
		'## Size',
		'The block is a fixed-height box inside its Studio card column: it never scrolls or grows. Read dn.size and lay out for dn.size.w and dn.size.h.',
		"Redraw on dn.on('size'). Stop timers and animation while dn.on('visibility') says it is hidden.",
		'',
		'## Look (Controlled Chaos)',
		`- Colours only from the frame's CSS variables: ${tokens}. Never a hex colour: the block must work in Dark, Light and Midnight, and on plain, bordered, paper or torn Studio cards.`,
		'- var(--font-display) is Anton, uppercase, weight 400, for big titles only. var(--font-sans) for text. var(--font-mono) for counts, dates and labels, with font-variant-numeric: tabular-nums.',
		'- Borders are 1px all round. Never a thick coloured stripe on one edge.',
		'- One acid button at most (.dn-btn--play). Others are outline.',
		`- Ready classes: ${CARD_CLASSES.join(', ')}.`,
		'- Short copy. Hyphens, never em-dashes. No emojis.',
		'- No movement when dn.theme.reduced_motion is true.',
		'- Draw loading, empty and error states. An empty state is one short line, never fake rows.',
		'',
		'## Limits',
		'No fetch, XMLHttpRequest, WebSocket, localStorage, sessionStorage or cookies: they are blocked. No window.parent or window.top. No alert, confirm or prompt.',
		'No outside scripts, styles, fonts or images: covers come from dn.cover.',
		'The block cannot request or download music, touch library files, change settings or sign anyone in.',
		'',
		'Now ask the person what they want this block to show.'
	].join('\n');
}

/** "9 KB", for the status line and the What's in it fold. */
export function skillSize(skill: string): string {
	const kb = new TextEncoder().encode(skill).length / 1024;
	return `${Math.max(1, Math.round(kb))} KB`;
}

export interface AgentBundle {
	skill: string;
	code: string;
	/** The card's last errors, newest last. */
	errors: readonly string[];
	/** "1/2 · 2 rows". */
	size: string;
	/** The trust receipt as plain lines. */
	receipt: readonly string[];
}

/** What Copy for agent copies: the skill, then this card and what went wrong with it. */
export function buildAgentBundle(bundle: AgentBundle): string {
	const errors = bundle.errors.slice(-20);
	return [
		bundle.skill,
		'',
		'---',
		'',
		'# The card so far',
		`Shown at ${bundle.size}.`,
		'',
		'What the card declares:',
		...bundle.receipt.map((line) => `- ${line}`),
		'',
		errors.length
			? `Its last ${errors.length === 1 ? 'error' : `${errors.length} errors`}:`
			: 'No errors so far.',
		...errors.map((line) => `- ${line}`),
		'',
		'```html',
		bundle.code,
		'```',
		'',
		'Fix what is wrong and reply with the whole file again, in one ```html code block.'
	].join('\n');
}

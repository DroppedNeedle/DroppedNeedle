// Client-side Code Card manifest parser and canonical 30-read + 6-action
// registry. Mirrors `server/src/cards/validate/mod.rs` 1:1 so Studio, Import,
// Trust Receipts, and the Host Bridge agree with the server before save.

import type {
	CardAction,
	CardCapabilities,
	CardPluginCapability,
	CardSettingKind,
	CardSettingSpec,
	CardSettingValue,
	CardStock
} from '../queries/cards.svelte';
import type { CardBoardWidth, CardSettingPrimitive, CodeCardSurface } from './protocol';

export interface ReadFeedDescriptor {
	id: CanonicalReadId;
	label: string;
	description: string;
	personalOnly: boolean;
	adminOnly: boolean;
}

export const READ_FEED_LIST = [
	{
		id: 'library.stats',
		label: 'Library totals',
		description: 'Reads album, artist, track, and storage counts from the library.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.albums',
		label: 'Library albums',
		description: 'Reads albums in the library.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.artists',
		label: 'Library artists',
		description: 'Reads artists in the library.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.tracks',
		label: 'Library tracks',
		description: 'Reads tracks in the library.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.genres',
		label: 'Library genres',
		description: 'Reads genres present in the library.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.decades',
		label: 'Library decades',
		description: 'Reads release decades present in the library.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.formats',
		label: 'Library formats',
		description: 'Reads audio formats present in the library.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.album_tracks',
		label: 'Album tracks',
		description: 'Reads the track list of a library album.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.artist',
		label: 'Artist details',
		description: 'Reads details for a library artist.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.artist_albums',
		label: 'Artist albums',
		description: 'Reads albums by a library artist.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'library.artist_gap',
		label: 'Artist discography gaps',
		description: 'Reads releases missing from the library for an artist.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'playlists.list',
		label: 'Playlists',
		description: 'Reads playlists you can view.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'playlists.tracks',
		label: 'Playlist tracks',
		description: 'Reads tracks inside a playlist.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'smart_playlists.list',
		label: 'Smart playlists',
		description: 'Reads your personal smart playlists.',
		personalOnly: true,
		adminOnly: false
	},
	{
		id: 'smart_playlists.tracks',
		label: 'Smart playlist tracks',
		description: 'Reads tracks in one of your personal smart playlists.',
		personalOnly: true,
		adminOnly: false
	},
	{
		id: 'listening.recent',
		label: 'Recently played',
		description: 'Reads your recently played albums.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'listening.top_albums',
		label: 'Top albums',
		description: 'Reads your most-played albums.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'listening.year',
		label: 'Year in review',
		description: 'Reads your listening summary for the year.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'discover.pick',
		label: 'Discover pick',
		description: 'Reads your current Discover preview pick.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'discover.week',
		label: 'Weekly Discover',
		description: 'Reads your current weekly Discover set.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'discover.later',
		label: 'Saved for later',
		description: 'Reads albums you saved for later in Discover.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'following.concerts',
		label: 'Upcoming concerts',
		description: 'Reads upcoming concerts for artists you follow.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'following.releases',
		label: 'New releases',
		description: 'Reads recent releases from artists you follow.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'requests.mine',
		label: 'Your requests',
		description: 'Reads your active download requests.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'player.now',
		label: 'Now playing',
		description: 'Reads what is playing in the audio player right now.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'sound.clock',
		label: 'Listening clock',
		description: 'Reads your private 24-hour listening clock summary.',
		personalOnly: true,
		adminOnly: false
	},
	{
		id: 'sound.tags',
		label: 'Sound tags',
		description: 'Reads curated sound tag counts across the library.',
		personalOnly: false,
		adminOnly: false
	},
	{
		id: 'admin.downloads',
		label: 'Downloads and problems',
		description: 'Reads active download problems (admins only).',
		personalOnly: false,
		adminOnly: true
	},
	{
		id: 'admin.health',
		label: 'Server health',
		description: 'Reads server health status (admins only).',
		personalOnly: false,
		adminOnly: true
	},
	{
		id: 'admin.audio_health',
		label: 'Audio health',
		description: 'Reads library audio verification counts (admins only).',
		personalOnly: false,
		adminOnly: true
	}
] as const;

export type CanonicalReadId = (typeof READ_FEED_LIST)[number]['id'];

export const READ_FEED_REGISTRY: Readonly<Record<CanonicalReadId, ReadFeedDescriptor>> =
	Object.freeze(
		Object.fromEntries(READ_FEED_LIST.map((entry) => [entry.id, entry])) as Record<
			CanonicalReadId,
			ReadFeedDescriptor
		>
	);

export function isCanonicalReadId(id: string): id is CanonicalReadId {
	return Object.prototype.hasOwnProperty.call(READ_FEED_REGISTRY, id);
}

export interface ActionDescriptor {
	id: CardAction;
	label: string;
	description: string;
}

export const ACTION_REGISTRY: Readonly<Record<CardAction, ActionDescriptor>> = Object.freeze({
	play: {
		id: 'play',
		label: 'Start playback',
		description: 'Can start playing albums, tracks, or playlists when you click.'
	},
	queue: {
		id: 'queue',
		label: 'Add to queue',
		description: 'Can add albums, tracks, or playlists to your playback queue when you click.'
	},
	control: {
		id: 'control',
		label: 'Control playback',
		description: 'Can pause, resume, skip, or seek playback when you click.'
	},
	open: {
		id: 'open',
		label: 'Open pages',
		description: 'Can open album, artist, playlist, or library pages when you click.'
	},
	favorite: {
		id: 'favorite',
		label: 'Favorite items',
		description: 'Can favorite or unfavorite albums, artists, and tracks when you click.'
	},
	rate: {
		id: 'rate',
		label: 'Rate items',
		description: 'Can set star ratings on albums, artists, and tracks when you click.'
	}
});

const MAX_HTML_BYTES = 65_536;
const MAX_TITLE_CHARS = 60;
const MAX_DESCRIPTION_CHARS = 200;
const MAX_READS = 8;
const MAX_ACTIONS = 6;
const MAX_PLUGINS = 8;
const MAX_FEEDS = 4;
const MAX_SETTINGS = 6;
const MAX_SETTING_LABEL_CHARS = 40;
const MAX_SETTING_TEXT_LEN = 140;

const VALID_WIDTHS = new Set<CardBoardWidth>(['quarter', 'half', 'three_quarter', 'full']);
const VALID_CODE_STOCKS = new Set<CodeCardSurface>(['plain', 'bordered', 'paper']);
const VALID_ACTIONS = new Set<CardAction>(['play', 'queue', 'control', 'open', 'favorite', 'rate']);
const VALID_SETTING_KINDS = new Set<CardSettingKind>([
	'choice',
	'number',
	'switch',
	'text',
	'artist',
	'genre',
	'playlist'
]);
const ALLOWED_MANIFEST_KEYS = new Set([
	'api',
	'name',
	'description',
	'sizes',
	'default_width',
	'rows',
	'default_rows',
	'stock',
	'reads',
	'does',
	'storage',
	'plugins',
	'feeds',
	'settings'
]);
const ALLOWED_SETTING_KEYS = new Set([
	'id',
	'label',
	'type',
	'options',
	'min',
	'max',
	'max_length',
	'default'
]);
const ALLOWED_PLUGIN_KEYS = new Set(['plugin', 'method', 'path']);

const PLUGIN_NAME_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;
const PLUGIN_PATH_RE = /^[a-z0-9][a-z0-9/_-]{0,63}$/;
const FEED_SLUG_RE = /^[a-z0-9][a-z0-9-]{0,47}$/;
const SETTING_ID_RE = /^[a-z][a-z0-9_]{0,31}$/;

export interface ParsedCodeManifest {
	name: string;
	description: string;
	stock: CodeCardSurface;
	default_width: CardBoardWidth;
	default_rows: number;
	capabilities: CardCapabilities;
}

export type ManifestParseResult =
	{ ok: true; manifest: ParsedCodeManifest } | { ok: false; field: string; message: string };

function fail(field: string, message: string): ManifestParseResult {
	return { ok: false, field, message };
}

function hasControlChar(text: string, allowWhitespace = false): boolean {
	for (let i = 0; i < text.length; i++) {
		const code = text.charCodeAt(i);
		if (code < 0x20 || code === 0x7f || (code >= 0x80 && code <= 0x9f)) {
			if (allowWhitespace && (code === 0x09 || code === 0x0a || code === 0x0d)) continue;
			return true;
		}
	}
	return false;
}

function charCount(text: string): number {
	return Array.from(text).length;
}

function utf8Bytes(text: string): number {
	return new TextEncoder().encode(text).length;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function parseTagAttrs(raw: string): Record<string, string> {
	const attrs: Record<string, string> = {};
	const re = /([A-Za-z_:][-A-Za-z0-9_:.]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
	let match: RegExpExecArray | null;
	while ((match = re.exec(raw)) !== null) {
		const key = match[1]?.toLowerCase() ?? '';
		const val = match[2] ?? match[3] ?? match[4] ?? '';
		if (key) attrs[key] = val;
	}
	return attrs;
}

function findTagEnd(html: string, start: number): number {
	let quote = '';
	for (let i = start; i < html.length; i++) {
		const ch = html[i] ?? '';
		if (quote) {
			if (ch === quote) quote = '';
		} else if (ch === '"' || ch === "'") {
			quote = ch;
		} else if (ch === '>') {
			return i;
		}
	}
	return -1;
}

function findScriptClose(
	html: string,
	start: number
): { contentEnd: number; afterClose: number } | null {
	const lower = html.toLowerCase();
	let pos = start;
	while (pos < lower.length) {
		const idx = lower.indexOf('</script', pos);
		if (idx === -1) return null;
		const afterName = idx + 8;
		const next = lower[afterName];
		if (next === '>' || next === ' ' || next === '\t' || next === '\n' || next === '\r') {
			const gt = html.indexOf('>', afterName);
			if (gt === -1) return null;
			return { contentEnd: idx, afterClose: gt + 1 };
		}
		pos = afterName;
	}
	return null;
}

function extractManifestJson(
	html: string
): { ok: true; json: string } | { ok: false; message: string } {
	let pos = 0;
	let found: string | null = null;

	while (pos < html.length) {
		const lt = html.indexOf('<', pos);
		if (lt === -1) break;

		if (html.startsWith('<!--', lt)) {
			const endComment = html.indexOf('-->', lt + 4);
			if (endComment === -1) break;
			pos = endComment + 3;
			continue;
		}

		const slice = html.slice(lt, lt + 8).toLowerCase();
		const nextCh = slice[7];
		if (
			!slice.startsWith('<script') ||
			!(
				nextCh === ' ' ||
				nextCh === '\t' ||
				nextCh === '\n' ||
				nextCh === '\r' ||
				nextCh === '>' ||
				nextCh === '/'
			)
		) {
			pos = lt + 1;
			continue;
		}

		const tagEnd = findTagEnd(html, lt + 7);
		if (tagEnd === -1) {
			return { ok: false, message: 'Unclosed <script> opening tag in card HTML.' };
		}

		const attrs = parseTagAttrs(html.slice(lt + 7, tagEnd));
		const close = findScriptClose(html, tagEnd + 1);
		if (!close) {
			return { ok: false, message: 'Unclosed <script> tag in card HTML.' };
		}

		if (attrs.id === 'dn-card') {
			const mime = (attrs.type ?? '').trim().toLowerCase();
			if (mime !== 'application/json') {
				return {
					ok: false,
					message: 'The dn-card manifest <script> must have type="application/json".'
				};
			}
			if (found !== null) {
				return { ok: false, message: 'Only one <script id="dn-card"> manifest block is allowed.' };
			}
			found = html.slice(tagEnd + 1, close.contentEnd).trim();
		}

		pos = close.afterClose;
	}

	if (found === null) {
		return {
			ok: false,
			message:
				'Code cards must include a <script type="application/json" id="dn-card"> manifest block.'
		};
	}
	return { ok: true, json: found };
}

function isValidPluginPath(path: string): boolean {
	if (!PLUGIN_PATH_RE.test(path)) return false;
	if (path.endsWith('/') || path.includes('//')) return false;
	return path.split('/').every((seg) => seg.length > 0 && seg !== '.' && seg !== '..');
}

function validateSettingSpec(
	raw: unknown
): { ok: true; spec: CardSettingSpec } | { ok: false; message: string } {
	if (!isPlainObject(raw)) {
		return { ok: false, message: 'Each manifest setting must be an object.' };
	}
	for (const key of Object.keys(raw)) {
		if (!ALLOWED_SETTING_KEYS.has(key)) {
			return { ok: false, message: `Unknown manifest setting field '${key}'.` };
		}
	}
	const id = raw.id;
	if (typeof id !== 'string' || !SETTING_ID_RE.test(id)) {
		return { ok: false, message: `Invalid setting id '${String(id ?? '')}'.` };
	}
	const rawLabel = raw.label;
	if (typeof rawLabel !== 'string' || hasControlChar(rawLabel)) {
		return {
			ok: false,
			message: `Setting '${id}' label must be a string without control characters.`
		};
	}
	const label = rawLabel.trim();
	if (label.length === 0 || charCount(label) > MAX_SETTING_LABEL_CHARS) {
		return {
			ok: false,
			message: `Setting '${id}' label must be 1 to ${MAX_SETTING_LABEL_CHARS} characters.`
		};
	}
	const type = raw.type;
	if (typeof type !== 'string' || !VALID_SETTING_KINDS.has(type as CardSettingKind)) {
		return { ok: false, message: `Setting '${id}' has an invalid type.` };
	}

	const spec: CardSettingSpec = {
		id,
		label,
		type: type as CardSettingKind,
		options: []
	};

	const rawDefault = raw.default;
	if (type === 'choice') {
		if (!Array.isArray(raw.options) || raw.options.length < 2 || raw.options.length > 12) {
			return { ok: false, message: `Choice setting '${id}' needs 2 to 12 options.` };
		}
		const seen = new Set<string>();
		const options: string[] = [];
		for (const opt of raw.options) {
			if (typeof opt !== 'string' || hasControlChar(opt)) {
				return { ok: false, message: 'Choice option may not contain control characters.' };
			}
			const trimmed = opt.trim();
			if (trimmed.length === 0 || charCount(trimmed) > MAX_SETTING_LABEL_CHARS) {
				return {
					ok: false,
					message: `Choice option must be 1 to ${MAX_SETTING_LABEL_CHARS} characters.`
				};
			}
			if (seen.has(trimmed)) {
				return { ok: false, message: `Choice setting '${id}' repeats option '${trimmed}'.` };
			}
			seen.add(trimmed);
			options.push(trimmed);
		}
		spec.options = options;
		if (rawDefault !== undefined && rawDefault !== null) {
			if (typeof rawDefault !== 'string' || !options.includes(rawDefault)) {
				return {
					ok: false,
					message: `Default for choice setting '${id}' must be one of its options.`
				};
			}
			spec.default = rawDefault;
		}
	} else if (type === 'number') {
		if (raw.min !== undefined && raw.min !== null) {
			if (typeof raw.min !== 'number' || !Number.isInteger(raw.min)) {
				return { ok: false, message: `Number setting '${id}' min must be an integer.` };
			}
			spec.min = raw.min;
		}
		if (raw.max !== undefined && raw.max !== null) {
			if (typeof raw.max !== 'number' || !Number.isInteger(raw.max)) {
				return { ok: false, message: `Number setting '${id}' max must be an integer.` };
			}
			spec.max = raw.max;
		}
		const minVal = spec.min ?? null;
		const maxVal = spec.max ?? null;
		if (minVal !== null && maxVal !== null && minVal > maxVal) {
			return { ok: false, message: `Number setting '${id}' has min greater than max.` };
		}
		if (rawDefault !== undefined && rawDefault !== null) {
			if (typeof rawDefault !== 'number' || !Number.isInteger(rawDefault)) {
				return { ok: false, message: `Default for number setting '${id}' must be an integer.` };
			}
			if (minVal !== null && rawDefault < minVal) {
				return { ok: false, message: `Default for setting '${id}' is below min.` };
			}
			if (maxVal !== null && rawDefault > maxVal) {
				return { ok: false, message: `Default for setting '${id}' is above max.` };
			}
			spec.default = rawDefault;
		}
	} else if (type === 'switch') {
		if (rawDefault !== undefined && rawDefault !== null) {
			if (typeof rawDefault !== 'boolean') {
				return { ok: false, message: `Default for switch setting '${id}' must be a boolean.` };
			}
			spec.default = rawDefault;
		}
	} else if (type === 'text') {
		if (raw.max_length !== undefined && raw.max_length !== null) {
			if (
				typeof raw.max_length !== 'number' ||
				!Number.isInteger(raw.max_length) ||
				raw.max_length < 1 ||
				raw.max_length > MAX_SETTING_TEXT_LEN
			) {
				return {
					ok: false,
					message: `Text setting '${id}' max_length must be 1 to ${MAX_SETTING_TEXT_LEN}.`
				};
			}
			spec.max_length = raw.max_length;
		}
		const cap = spec.max_length ?? MAX_SETTING_TEXT_LEN;
		if (rawDefault !== undefined && rawDefault !== null) {
			if (
				typeof rawDefault !== 'string' ||
				hasControlChar(rawDefault) ||
				charCount(rawDefault) > cap
			) {
				return { ok: false, message: `Default for text setting '${id}' must be a valid string.` };
			}
			spec.default = rawDefault;
		}
	} else {
		if (rawDefault !== undefined && rawDefault !== null) {
			if (
				typeof rawDefault !== 'string' ||
				hasControlChar(rawDefault) ||
				charCount(rawDefault) > 128
			) {
				return { ok: false, message: `Default for setting '${id}' must be a string.` };
			}
			spec.default = rawDefault;
		}
	}

	return { ok: true, spec };
}

/**
 * Parse and validate a Code Card's `<script type="application/json" id="dn-card">`
 * manifest block, mirroring `server/src/cards/validate.rs::validate_code_html`.
 */
export function parseCodeCardManifest(
	html: string,
	effectiveStock?: CardStock
): ManifestParseResult {
	if (html.trim().length === 0) {
		return fail('html', 'Card HTML cannot be empty.');
	}
	if (utf8Bytes(html) > MAX_HTML_BYTES) {
		return fail('html', `Code card HTML exceeds the ${MAX_HTML_BYTES}-byte limit.`);
	}
	if (hasControlChar(html, true)) {
		return fail(
			'html',
			'Code card HTML may not contain control characters other than tab or newline.'
		);
	}

	const extracted = extractManifestJson(html);
	if (!extracted.ok) {
		return fail('manifest', extracted.message);
	}

	let raw: unknown;
	try {
		raw = JSON.parse(extracted.json);
	} catch (err) {
		return fail(
			'manifest',
			`The dn-card manifest JSON is invalid: ${err instanceof Error ? err.message : 'parse error'}`
		);
	}

	if (!isPlainObject(raw)) {
		return fail('manifest', 'The dn-card manifest must be a JSON object.');
	}

	for (const key of Object.keys(raw)) {
		if (!ALLOWED_MANIFEST_KEYS.has(key)) {
			return fail('manifest', `Unknown manifest field '${key}'.`);
		}
	}

	if (raw.api !== 1) {
		return fail('manifest.api', 'Manifest api must be 1.');
	}

	if (typeof raw.name !== 'string' || hasControlChar(raw.name)) {
		return fail('manifest.name', 'Card title may not contain control characters.');
	}
	const name = raw.name.trim();
	if (name.length === 0 || charCount(name) > MAX_TITLE_CHARS) {
		return fail('manifest.name', `Card title must be 1 to ${MAX_TITLE_CHARS} characters.`);
	}

	const rawDesc = raw.description ?? '';
	if (typeof rawDesc !== 'string' || hasControlChar(rawDesc)) {
		return fail('manifest.description', 'Card description may not contain control characters.');
	}
	const description = rawDesc.trim();
	if (charCount(description) > MAX_DESCRIPTION_CHARS) {
		return fail(
			'manifest.description',
			`Card description must be at most ${MAX_DESCRIPTION_CHARS} characters.`
		);
	}

	const manifestStock = (raw.stock ?? 'plain') as string;
	if (!VALID_CODE_STOCKS.has(manifestStock as CodeCardSurface)) {
		return fail('manifest.stock', 'Code card manifest stock must be plain, bordered, or paper.');
	}
	const stock = (effectiveStock ?? manifestStock) as string;
	if (!VALID_CODE_STOCKS.has(stock as CodeCardSurface)) {
		return fail('stock', 'Code cards support plain, bordered, or paper stock only.');
	}
	const allowsFull = stock !== 'paper';

	let sizes: CardBoardWidth[];
	if (raw.sizes !== undefined && raw.sizes !== null) {
		if (!Array.isArray(raw.sizes) || raw.sizes.length === 0 || raw.sizes.length > 4) {
			return fail('manifest.sizes', 'Manifest sizes must list 1 to 4 widths.');
		}
		const seen = new Set<CardBoardWidth>();
		sizes = [];
		for (const item of raw.sizes) {
			if (typeof item !== 'string' || !VALID_WIDTHS.has(item as CardBoardWidth)) {
				return fail('manifest.sizes', `Unknown width '${String(item)}'.`);
			}
			const width = item as CardBoardWidth;
			if (seen.has(width)) {
				return fail('manifest.sizes', 'Manifest sizes must not repeat widths.');
			}
			if (width === 'full' && !allowsFull) {
				return fail('manifest.sizes', 'Paper stock cards cannot list full width.');
			}
			seen.add(width);
			sizes.push(width);
		}
	} else {
		sizes = allowsFull ? ['half', 'three_quarter', 'full'] : ['half', 'three_quarter'];
	}

	let defaultWidth: CardBoardWidth;
	if (raw.default_width !== undefined && raw.default_width !== null) {
		if (
			typeof raw.default_width !== 'string' ||
			!sizes.includes(raw.default_width as CardBoardWidth)
		) {
			return fail('manifest.default_width', 'Manifest default_width must be included in sizes.');
		}
		defaultWidth = raw.default_width as CardBoardWidth;
	} else {
		defaultWidth = sizes[0]!;
	}

	let rows: number[];
	if (raw.rows !== undefined && raw.rows !== null) {
		if (!Array.isArray(raw.rows) || raw.rows.length === 0 || raw.rows.length > 3) {
			return fail('manifest.rows', 'Manifest rows must list 1 to 3 row heights.');
		}
		const seen = new Set<number>();
		rows = [];
		for (const item of raw.rows) {
			if (typeof item !== 'number' || !Number.isInteger(item) || item < 1 || item > 3) {
				return fail('manifest.rows', 'Manifest row heights must be 1, 2, or 3.');
			}
			if (seen.has(item)) {
				return fail('manifest.rows', 'Manifest rows must not repeat heights.');
			}
			seen.add(item);
			rows.push(item);
		}
	} else {
		rows = [1];
	}

	let defaultRows: number;
	if (raw.default_rows !== undefined && raw.default_rows !== null) {
		if (typeof raw.default_rows !== 'number' || !rows.includes(raw.default_rows)) {
			return fail('manifest.default_rows', 'Manifest default_rows must be included in rows.');
		}
		defaultRows = raw.default_rows;
	} else {
		defaultRows = rows[0]!;
	}

	const rawReads = raw.reads ?? [];
	if (!Array.isArray(rawReads)) {
		return fail('manifest.reads', 'Manifest reads must be an array.');
	}
	if (rawReads.length > MAX_READS) {
		return fail('manifest.reads', `Manifest may declare at most ${MAX_READS} reads.`);
	}
	const reads: CanonicalReadId[] = [];
	const seenReads = new Set<string>();
	for (const item of rawReads) {
		if (typeof item !== 'string' || !isCanonicalReadId(item)) {
			return fail('manifest.reads', `Unknown read feed '${String(item)}'.`);
		}
		if (seenReads.has(item)) {
			return fail('manifest.reads', `Duplicate read feed '${item}'.`);
		}
		seenReads.add(item);
		reads.push(item);
	}

	const rawDoes = raw.does ?? [];
	if (!Array.isArray(rawDoes)) {
		return fail('manifest.does', 'Manifest does must be an array.');
	}
	if (rawDoes.length > MAX_ACTIONS) {
		return fail('manifest.does', `Manifest may declare at most ${MAX_ACTIONS} actions.`);
	}
	const does: CardAction[] = [];
	const seenDoes = new Set<CardAction>();
	for (const item of rawDoes) {
		if (typeof item !== 'string' || !VALID_ACTIONS.has(item as CardAction)) {
			return fail('manifest.does', `Unknown action '${String(item)}'.`);
		}
		const action = item as CardAction;
		if (seenDoes.has(action)) {
			return fail('manifest.does', 'Manifest does must not repeat actions.');
		}
		seenDoes.add(action);
		does.push(action);
	}

	const storage = raw.storage ?? false;
	if (typeof storage !== 'boolean') {
		return fail('manifest.storage', 'Manifest storage must be a boolean.');
	}

	const rawPlugins = raw.plugins ?? [];
	if (!Array.isArray(rawPlugins)) {
		return fail('manifest.plugins', 'Manifest plugins must be an array.');
	}
	if (rawPlugins.length > MAX_PLUGINS) {
		return fail('manifest.plugins', `Manifest may declare at most ${MAX_PLUGINS} plugin routes.`);
	}
	const plugins: CardPluginCapability[] = [];
	const seenPlugins = new Set<string>();
	for (const item of rawPlugins) {
		if (!isPlainObject(item)) {
			return fail('manifest.plugins', 'Each plugin entry must be an object.');
		}
		for (const key of Object.keys(item)) {
			if (!ALLOWED_PLUGIN_KEYS.has(key)) {
				return fail('manifest.plugins', `Unknown plugin field '${key}'.`);
			}
		}
		const plugin = item.plugin;
		const method = item.method;
		const path = item.path;
		if (typeof plugin !== 'string' || !PLUGIN_NAME_RE.test(plugin)) {
			return fail('manifest.plugins', `Invalid plugin name '${String(plugin ?? '')}'.`);
		}
		if (method !== 'GET' && method !== 'POST' && method !== 'DELETE') {
			return fail('manifest.plugins', `Invalid plugin method '${String(method ?? '')}'.`);
		}
		if (typeof path !== 'string' || !isValidPluginPath(path)) {
			return fail('manifest.plugins', `Invalid plugin route path '${String(path ?? '')}'.`);
		}
		const key = `${plugin}:${method}:${path}`;
		if (seenPlugins.has(key)) {
			return fail('manifest.plugins', 'Manifest plugins must not repeat the same route.');
		}
		seenPlugins.add(key);
		plugins.push({ plugin, method, path });
	}

	const rawFeeds = raw.feeds ?? [];
	if (!Array.isArray(rawFeeds)) {
		return fail('manifest.feeds', 'Manifest feeds must be an array.');
	}
	if (rawFeeds.length > MAX_FEEDS) {
		return fail('manifest.feeds', `Manifest may declare at most ${MAX_FEEDS} named feeds.`);
	}
	const feeds: string[] = [];
	const seenFeeds = new Set<string>();
	for (const slug of rawFeeds) {
		if (typeof slug !== 'string' || !FEED_SLUG_RE.test(slug)) {
			return fail('manifest.feeds', `Invalid feed slug '${String(slug)}'.`);
		}
		if (seenFeeds.has(slug)) {
			return fail('manifest.feeds', `Duplicate feed slug '${slug}'.`);
		}
		seenFeeds.add(slug);
		feeds.push(slug);
	}

	const rawSettings = raw.settings ?? [];
	if (!Array.isArray(rawSettings)) {
		return fail('manifest.settings', 'Manifest settings must be an array.');
	}
	if (rawSettings.length > MAX_SETTINGS) {
		return fail('manifest.settings', `Manifest may declare at most ${MAX_SETTINGS} settings.`);
	}
	const settings: CardSettingSpec[] = [];
	const seenSettings = new Set<string>();
	for (const item of rawSettings) {
		const validated = validateSettingSpec(item);
		if (!validated.ok) {
			return fail('manifest.settings', validated.message);
		}
		if (seenSettings.has(validated.spec.id)) {
			return fail('manifest.settings', `Duplicate setting id '${validated.spec.id}'.`);
		}
		seenSettings.add(validated.spec.id);
		settings.push(validated.spec);
	}

	return {
		ok: true,
		manifest: {
			name,
			description,
			stock: stock as CodeCardSurface,
			default_width: defaultWidth,
			default_rows: defaultRows,
			capabilities: {
				reads,
				does,
				storage,
				plugins,
				feeds,
				settings,
				sizes,
				rows,
				uses_personal_sources: reads.some((read) => READ_FEED_REGISTRY[read].personalOnly)
			}
		}
	};
}

/**
 * Merge manifest setting defaults with per-spot saved setting overrides,
 * coercing/validating each value to the setting's declared kind.
 */
export function resolveCardSettings(
	specs: readonly CardSettingSpec[] | undefined,
	overrides: Record<string, CardSettingValue> | null | undefined
): Record<string, CardSettingPrimitive> {
	const resolved: Record<string, CardSettingPrimitive> = {};
	if (!specs || specs.length === 0) return resolved;

	for (const spec of specs) {
		const candidate = overrides?.[spec.id];
		if (spec.type === 'switch') {
			if (typeof candidate === 'boolean') resolved[spec.id] = candidate;
			else if (typeof spec.default === 'boolean') resolved[spec.id] = spec.default;
			else resolved[spec.id] = false;
		} else if (spec.type === 'number') {
			if (typeof candidate === 'number' && Number.isFinite(candidate)) {
				let n = Math.trunc(candidate);
				if (spec.min !== undefined && spec.min !== null) n = Math.max(spec.min, n);
				if (spec.max !== undefined && spec.max !== null) n = Math.min(spec.max, n);
				resolved[spec.id] = n;
			} else if (typeof spec.default === 'number') {
				resolved[spec.id] = spec.default;
			} else if (spec.min !== undefined && spec.min !== null) {
				resolved[spec.id] = spec.min;
			} else {
				resolved[spec.id] = 0;
			}
		} else if (spec.type === 'choice') {
			const opts = spec.options ?? [];
			if (typeof candidate === 'string' && opts.includes(candidate)) {
				resolved[spec.id] = candidate;
			} else if (typeof spec.default === 'string' && opts.includes(spec.default)) {
				resolved[spec.id] = spec.default;
			} else if (opts.length > 0) {
				resolved[spec.id] = opts[0]!;
			} else {
				resolved[spec.id] = '';
			}
		} else {
			if (typeof candidate === 'string') resolved[spec.id] = candidate;
			else if (typeof spec.default === 'string') resolved[spec.id] = spec.default;
			else resolved[spec.id] = '';
		}
	}

	return resolved;
}

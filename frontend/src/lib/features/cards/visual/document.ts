// A Studio card's document: bands of one to three columns, each a stack of
// blocks, and up to three sources the blocks read. The limits, the id rules
// and the capabilities worked out from it mirror the server's checks in
// `server/src/cards/validate.rs`, so the Studio never offers what a save
// would refuse.
import type { BoardWidth } from '$lib/ui/board/layout';
import type {
	CardAction,
	CardCapabilities,
	CardPluginCapability,
	CardSettingValue,
	CardStock,
	CustomBlockCode,
	VisualBandRatio,
	VisualBlock,
	VisualBlockKind,
	VisualBreakpoint,
	VisualCardDefinition as WireDefinition,
	VisualSource
} from '../queries/cards.svelte';
import { isCanonicalReadId } from '../runtime/manifest';

export type {
	CardAction,
	CardPluginCapability,
	CustomBlockCode,
	VisualBandRatio,
	VisualBlock,
	VisualBlockKind,
	VisualBreakpoint,
	VisualSource
};

// The wire leaves out what the server defaults (a band's ratio, a column's
// blocks, the sources); the Studio works on a copy with every part there.
export interface VisualColumn {
	blocks: VisualBlock[];
}

export interface VisualBand {
	id: string;
	ratio: VisualBandRatio;
	columns: VisualColumn[];
}

export interface VisualCardDefinition {
	version: number;
	sources: VisualSource[];
	bands: VisualBand[];
}

/** A deep copy; also of reactive state, which `structuredClone` cannot copy. */
export function copyOf<T>(value: T): T {
	return JSON.parse(JSON.stringify(value)) as T;
}

/** A document as the server sent it, with its defaults filled in. */
export function fromWire(wire: WireDefinition): VisualCardDefinition {
	return {
		version: wire.version,
		sources: (wire.sources ?? []).map((source) => ({
			...source,
			params: { ...(source.params ?? {}) }
		})),
		bands: wire.bands.map((band) => ({
			id: band.id,
			ratio: band.ratio ?? '1',
			columns: band.columns.map((column) => ({
				blocks: (column.blocks ?? []).map((block) => ({
					...block,
					...(block.code
						? {
								code: {
									html: block.code.html,
									height: block.code.height ?? VISUAL_LIMITS.customDefaultHeight,
									reads: [...(block.code.reads ?? [])],
									does: [...(block.code.does ?? [])],
									storage: Boolean(block.code.storage),
									plugins: (block.code.plugins ?? []).map((entry) => ({ ...entry })),
									feeds: [...(block.code.feeds ?? [])]
								}
							}
						: {})
				}))
			}))
		}))
	};
}

export const VISUAL_LIMITS = {
	sources: 3,
	bands: 4,
	blocksPerColumn: 12,
	blocks: 24,
	params: 16,
	options: 8,
	text: 200,
	label: 80,
	field: 40,
	customBlocks: 3,
	customHtmlBytes: 16_384,
	customMinHeight: 40,
	customMaxHeight: 480,
	customDefaultHeight: 112,
	maxDefinitionBytes: 65_536,
	maxStoredDefinitionBytes: 131_200,
	reads: 8,
	actions: 6,
	plugins: 8,
	feeds: 4
} as const;

export const RATIOS: readonly VisualBandRatio[] = ['1', '1:1', '2:1', '1:2', '1:1:1'];

export const RATIO_COLUMNS: Record<VisualBandRatio, number> = {
	'1': 1,
	'1:1': 2,
	'2:1': 2,
	'1:2': 2,
	'1:1:1': 3
};

/** The grid tracks a ratio draws with. */
export const RATIO_TRACKS: Record<VisualBandRatio, string> = {
	'1': 'minmax(0, 1fr)',
	'1:1': 'minmax(0, 1fr) minmax(0, 1fr)',
	'2:1': 'minmax(0, 2fr) minmax(0, 1fr)',
	'1:2': 'minmax(0, 1fr) minmax(0, 2fr)',
	'1:1:1': 'repeat(3, minmax(0, 1fr))'
};

export const BREAKPOINTS: readonly VisualBreakpoint[] = [
	'quarter',
	'half',
	'three_quarter',
	'full',
	'phone'
];

export const BREAKPOINT_SHORT: Record<VisualBreakpoint, string> = {
	quarter: '1/4',
	half: '1/2',
	three_quarter: '3/4',
	full: 'Full',
	phone: 'Phone'
};

/** A source's id is its letter: A, B and C on screen. */
export const SOURCE_IDS = ['a', 'b', 'c'] as const;

export const BLOCK_LABELS: Record<VisualBlockKind, string> = {
	kicker: 'Kicker',
	headline: 'Headline',
	note: 'Note',
	figure: 'Figure',
	meter: 'Meter',
	tags: 'Tags',
	cover: 'Cover',
	shelf: 'Shelf',
	now_playing: 'Now playing',
	gig: 'Gig',
	buttons: 'Buttons',
	rule: 'Rule',
	custom: 'Custom code'
};

/** Blocks that draw nothing without a source. */
export const DATA_BLOCKS: ReadonlySet<VisualBlockKind> = new Set([
	'figure',
	'meter',
	'tags',
	'cover',
	'shelf',
	'now_playing',
	'gig',
	'buttons'
]);

/** Ids an export leaves out: they name rows on this server only. */
export const INSTANCE_PARAMS: readonly string[] = [
	'id',
	'artist_id',
	'playlist_id',
	'smart_playlist_id',
	'user_id'
];

const LOWER_IDENT = /^[a-z][a-z0-9_]*$/;
const SAFE_ID = /^[A-Za-z0-9_-]+$/;
const FIELD = /^[a-z0-9_.]+$/;
const PLUGIN_NAME = /^[a-z0-9][a-z0-9-]{0,31}$/;
const PLUGIN_PATH = /^[a-z0-9][a-z0-9/_-]{0,63}$/;
const FEED_SLUG = /^[a-z0-9][a-z0-9-]{0,47}$/;
const VALID_ACTIONS: readonly CardAction[] = [
	'play',
	'queue',
	'control',
	'open',
	'favorite',
	'rate'
];
const VALID_ACTION_SET = new Set<string>(VALID_ACTIONS);
const VALID_METHODS = new Set<string>(['GET', 'POST', 'DELETE']);

function hasDisallowedHtmlControl(text: string): boolean {
	for (let i = 0; i < text.length; i++) {
		const code = text.charCodeAt(i);
		if (code < 0x20 || code === 0x7f || (code >= 0x80 && code <= 0x9f)) {
			if (code === 0x09 || code === 0x0a || code === 0x0d) continue;
			return true;
		}
	}
	return false;
}

function isValidPluginPath(path: string): boolean {
	if (!PLUGIN_PATH.test(path)) return false;
	if (path.endsWith('/') || path.includes('//')) return false;
	return path.split('/').every((seg) => seg.length > 0 && seg !== '.' && seg !== '..');
}

function utf8Bytes(text: string): number {
	return new TextEncoder().encode(text).length;
}

export function isLowerIdent(raw: string, max: number): boolean {
	return raw.length >= 1 && raw.length <= max && LOWER_IDENT.test(raw);
}

export function isSafeId(raw: string, max: number): boolean {
	return raw.length >= 1 && raw.length <= max && SAFE_ID.test(raw);
}

export function blankDefinition(): VisualCardDefinition {
	return {
		version: 1,
		sources: [],
		bands: [{ id: 'band1', ratio: '1', columns: [{ blocks: [] }] }]
	};
}

/** Where a block sits: its band, its column and its place in that column. */
export interface BlockPlace {
	band: number;
	column: number;
	index: number;
}

export function allBlocks(def: VisualCardDefinition): VisualBlock[] {
	return def.bands.flatMap((band) => band.columns.flatMap((column) => column.blocks));
}

export function blockCount(def: VisualCardDefinition): number {
	return allBlocks(def).length;
}

export function customBlockCount(def: VisualCardDefinition): number {
	return allBlocks(def).filter((block) => block.kind === 'custom').length;
}

export function hasCustomCode(def: VisualCardDefinition): boolean {
	return allBlocks(def).some((block) => block.kind === 'custom');
}

export function placeOf(def: VisualCardDefinition, id: string): BlockPlace | null {
	for (let band = 0; band < def.bands.length; band++) {
		const columns = def.bands[band]?.columns ?? [];
		for (let column = 0; column < columns.length; column++) {
			const index = (columns[column]?.blocks ?? []).findIndex((block) => block.id === id);
			if (index >= 0) return { band, column, index };
		}
	}
	return null;
}

export function blockById(def: VisualCardDefinition, id: string | null): VisualBlock | null {
	if (!id) return null;
	return allBlocks(def).find((block) => block.id === id) ?? null;
}

function columnAt(def: VisualCardDefinition, band: number, column: number) {
	return def.bands[band]?.columns[column] ?? null;
}

function freeId(prefix: string, taken: ReadonlySet<string>): string {
	let n = 1;
	while (taken.has(`${prefix}${n}`)) n += 1;
	return `${prefix}${n}`;
}

export function newBlockId(def: VisualCardDefinition): string {
	return freeId('k', new Set(allBlocks(def).map((block) => block.id)));
}

export function newBandId(def: VisualCardDefinition): string {
	return freeId('band', new Set(def.bands.map((band) => band.id)));
}

/** The first free letter, or null at three sources. */
export function newSourceId(def: VisualCardDefinition): string | null {
	const taken = new Set(def.sources.map((source) => source.id));
	return SOURCE_IDS.find((id) => !taken.has(id)) ?? null;
}

export function sourceById(def: VisualCardDefinition, id: string | null | undefined) {
	if (!id) return null;
	return def.sources.find((source) => source.id === id) ?? null;
}

/** "A" for source `a`. */
export const sourceLetter = (id: string) => id.toUpperCase();

/** Puts a block at a place; false when its column is full or the card is. */
export function insertBlock(
	def: VisualCardDefinition,
	block: VisualBlock,
	at: BlockPlace
): boolean {
	const column = columnAt(def, at.band, at.column);
	if (!column) return false;
	if (column.blocks.length >= VISUAL_LIMITS.blocksPerColumn) return false;
	if (blockCount(def) >= VISUAL_LIMITS.blocks) return false;
	const index = Math.min(Math.max(at.index, 0), column.blocks.length);
	column.blocks.splice(index, 0, block);
	return true;
}

export function removeBlock(def: VisualCardDefinition, id: string): VisualBlock | null {
	const place = placeOf(def, id);
	if (!place) return null;
	const column = columnAt(def, place.band, place.column);
	return column?.blocks.splice(place.index, 1)[0] ?? null;
}

/** Moves a block to a place, read as the place after the block left. */
export function moveBlockTo(def: VisualCardDefinition, id: string, to: BlockPlace): boolean {
	const from = placeOf(def, id);
	const target = columnAt(def, to.band, to.column);
	if (!from || !target) return false;
	const sameColumn = from.band === to.band && from.column === to.column;
	if (!sameColumn && target.blocks.length >= VISUAL_LIMITS.blocksPerColumn) return false;
	const block = removeBlock(def, id);
	if (!block) return false;
	const index = Math.min(Math.max(to.index, 0), target.blocks.length);
	target.blocks.splice(index, 0, block);
	return true;
}

/**
 * Moves a block one step in reading order: within its column, then on to
 * the next column or band's first place (or back to the one before's last).
 */
export function moveBlock(def: VisualCardDefinition, id: string, step: -1 | 1): BlockPlace | null {
	const from = placeOf(def, id);
	if (!from) return null;
	const column = columnAt(def, from.band, from.column);
	if (!column) return null;
	const inside = from.index + step;
	if (inside >= 0 && inside < column.blocks.length) {
		moveBlockTo(def, id, { ...from, index: inside });
		return placeOf(def, id);
	}
	// the next column in reading order with room
	const slots: { band: number; column: number }[] = [];
	def.bands.forEach((band, b) =>
		band.columns.forEach((_, c) => slots.push({ band: b, column: c }))
	);
	let at = slots.findIndex((slot) => slot.band === from.band && slot.column === from.column);
	for (at += step; at >= 0 && at < slots.length; at += step) {
		const slot = slots[at];
		const next = slot ? columnAt(def, slot.band, slot.column) : null;
		if (!slot || !next || next.blocks.length >= VISUAL_LIMITS.blocksPerColumn) continue;
		const index = step === 1 ? 0 : next.blocks.length;
		moveBlockTo(def, id, { band: slot.band, column: slot.column, index });
		return placeOf(def, id);
	}
	return null;
}

/** Moves a block to the column beside it in its band, at the same height. */
export function moveAcross(def: VisualCardDefinition, id: string, step: -1 | 1): BlockPlace | null {
	const from = placeOf(def, id);
	if (!from) return null;
	const target = from.column + step;
	if (!columnAt(def, from.band, target)) return null;
	if (!moveBlockTo(def, id, { band: from.band, column: target, index: from.index })) return null;
	return placeOf(def, id);
}

export function duplicateBlock(def: VisualCardDefinition, id: string): VisualBlock | null {
	const place = placeOf(def, id);
	const block = blockById(def, id);
	if (!place || !block) return null;
	const copy: VisualBlock = { ...copyOf(block), id: newBlockId(def) };
	return insertBlock(def, copy, { ...place, index: place.index + 1 }) ? copy : null;
}

/**
 * Sets a band's ratio. Columns a narrower ratio drops hand their blocks to
 * the last column kept; false when that column could not hold them.
 */
export function setRatio(def: VisualCardDefinition, band: number, ratio: VisualBandRatio): boolean {
	const target = def.bands[band];
	if (!target) return false;
	const count = RATIO_COLUMNS[ratio];
	if (target.columns.length > count) {
		const kept = target.columns.slice(0, count);
		const dropped = target.columns.slice(count).flatMap((column) => column.blocks);
		const last = kept[kept.length - 1];
		if (!last || last.blocks.length + dropped.length > VISUAL_LIMITS.blocksPerColumn) return false;
		last.blocks.push(...dropped);
		target.columns = kept;
	}
	while (target.columns.length < count) target.columns.push({ blocks: [] });
	target.ratio = ratio;
	return true;
}

export function addBand(
	def: VisualCardDefinition,
	ratio: VisualBandRatio = '1'
): VisualBand | null {
	if (def.bands.length >= VISUAL_LIMITS.bands) return null;
	const band: VisualBand = {
		id: newBandId(def),
		ratio,
		columns: Array.from({ length: RATIO_COLUMNS[ratio] }, () => ({ blocks: [] }))
	};
	def.bands.push(band);
	return band;
}

/** Takes off an empty band; a card keeps one. */
export function removeBand(def: VisualCardDefinition, band: number): boolean {
	const target = def.bands[band];
	if (!target || def.bands.length <= 1) return false;
	if (target.columns.some((column) => column.blocks.length > 0)) return false;
	def.bands.splice(band, 1);
	return true;
}

/** Drops a source and unbinds the blocks that read it. */
export function removeSource(def: VisualCardDefinition, id: string): void {
	def.sources = def.sources.filter((source) => source.id !== id);
	for (const block of allBlocks(def)) {
		if (block.source === id) {
			delete block.source;
			delete block.field;
			if (!DATA_BLOCKS.has(block.kind) && block.options && 'hide_when_empty' in block.options) {
				delete block.options.hide_when_empty;
				if (Object.keys(block.options).length === 0) delete block.options;
			}
		}
	}
}

/** True when a source reads something only its own person has. */
export function readsPersonal(source: Pick<VisualSource, 'read' | 'params'>): boolean {
	return (
		source.read.startsWith('smart_playlists.') ||
		Object.prototype.hasOwnProperty.call(source.params ?? {}, 'smart_playlist_id')
	);
}

export function usesPersonalSources(def: VisualCardDefinition): boolean {
	if (def.sources.some(readsPersonal)) return true;
	return allBlocks(def).some(
		(block) =>
			block.kind === 'custom' &&
			(block.code?.reads ?? []).some((read) => read.startsWith('smart_playlists.'))
	);
}

/** Stocks that may sit at full width: paper and torn stay off it. */
export const allowsFull = (stock: CardStock) => stock !== 'paper' && stock !== 'torn';

/** What the server works out for a Studio card. */
export function visualCapabilities(def: VisualCardDefinition, stock: CardStock): CardCapabilities {
	const readSet = new Set<string>(def.sources.map((source) => source.read));
	const doesSet = new Set<CardAction>();
	const pluginMap = new Map<string, CardPluginCapability>();
	const feedSet = new Set<string>();
	let storage = false;
	let hasCustom = false;

	for (const block of allBlocks(def)) {
		if (block.kind !== 'custom') continue;
		hasCustom = true;
		const code = block.code;
		if (!code) continue;
		for (const read of code.reads ?? []) readSet.add(read);
		for (const action of code.does ?? []) doesSet.add(action);
		if (code.storage) storage = true;
		for (const plugin of code.plugins ?? []) {
			pluginMap.set(`${plugin.plugin}\0${plugin.method}\0${plugin.path}`, { ...plugin });
		}
		for (const feed of code.feeds ?? []) feedSet.add(feed);
	}

	const reads = [...readSet].sort();
	const does = VALID_ACTIONS.filter((action) => doesSet.has(action));
	const plugins = [...pluginMap.entries()]
		.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
		.map(([, entry]) => entry);
	const feeds = [...feedSet].sort();
	const sizes: BoardWidth[] = allowsFull(stock)
		? ['quarter', 'half', 'three_quarter', 'full']
		: ['quarter', 'half', 'three_quarter'];
	return {
		reads,
		does,
		storage,
		plugins,
		feeds,
		settings: [],
		sizes,
		rows: [1, 2, 3],
		uses_personal_sources: usesPersonalSources(def),
		has_custom_code: hasCustom
	};
}

function valueProblem(map: Record<string, CardSettingValue>, max: number): string | null {
	const keys = Object.keys(map);
	if (keys.length > max) return `At most ${max} entries are allowed.`;
	for (const key of keys) {
		if (!isLowerIdent(key, 32)) return `Invalid parameter key '${key}'.`;
		const value = map[key];
		if (typeof value === 'string') {
			if (/\p{Cc}/u.test(value)) return `Parameter '${key}' may not contain control characters.`;
			if (Array.from(value).length > 128) return `Parameter '${key}' is too long.`;
		}
	}
	return null;
}

/** The first thing the server would refuse in a document, in its words; null when none. */
export function definitionProblem(def: VisualCardDefinition): string | null {
	if (def.version !== 1) return 'Visual card version must be 1.';
	const sources = def.sources;
	if (sources.length > VISUAL_LIMITS.sources) {
		return `A visual card may declare at most ${VISUAL_LIMITS.sources} sources.`;
	}
	if (def.bands.length < 1 || def.bands.length > VISUAL_LIMITS.bands) {
		return `A visual card must have 1 to ${VISUAL_LIMITS.bands} bands.`;
	}
	const sourceIds = new Set<string>();
	const rollupReads = new Set<string>();
	for (const source of sources) {
		if (!isLowerIdent(source.id, 16)) return `Invalid visual source id '${source.id}'.`;
		if (sourceIds.has(source.id)) return `Duplicate source id '${source.id}'.`;
		sourceIds.add(source.id);
		if (!isCanonicalReadId(source.read)) return `Unknown visual source read '${source.read}'.`;
		const params = valueProblem(source.params ?? {}, VISUAL_LIMITS.params);
		if (params) return params;
		if (source.label && /\p{Cc}/u.test(source.label)) {
			return 'Source label may not contain control characters.';
		}
		if (source.label && Array.from(source.label.trim()).length > VISUAL_LIMITS.label) {
			return 'Source label must be at most 80 characters.';
		}
		rollupReads.add(source.read);
	}
	const bandIds = new Set<string>();
	const blockIds = new Set<string>();
	const rollupDoes = new Set<string>();
	const rollupPlugins = new Set<string>();
	const rollupFeeds = new Set<string>();
	let total = 0;
	let customCount = 0;
	for (const band of def.bands) {
		if (!isSafeId(band.id, 32)) return `Invalid band id '${band.id}'.`;
		if (bandIds.has(band.id)) return `Duplicate band id '${band.id}'.`;
		bandIds.add(band.id);
		if (band.columns.length !== RATIO_COLUMNS[band.ratio]) {
			return `Band '${band.id}' expects ${RATIO_COLUMNS[band.ratio]} column(s) for its ratio.`;
		}
		for (const column of band.columns) {
			if (column.blocks.length > VISUAL_LIMITS.blocksPerColumn) {
				return `A column may hold at most ${VISUAL_LIMITS.blocksPerColumn} blocks.`;
			}
			for (const block of column.blocks) {
				total += 1;
				if (total > VISUAL_LIMITS.blocks) {
					return `A visual card may hold at most ${VISUAL_LIMITS.blocks} blocks.`;
				}
				if (!isSafeId(block.id, 32)) return `Invalid block id '${block.id}'.`;
				if (blockIds.has(block.id)) return `Duplicate block id '${block.id}'.`;
				blockIds.add(block.id);
				if (block.source && !sourceIds.has(block.source)) {
					return `Block '${block.id}' references unknown source '${block.source}'.`;
				}
				if (
					block.field !== undefined &&
					block.field !== null &&
					(block.field.length > VISUAL_LIMITS.field || !FIELD.test(block.field))
				) {
					return `Block '${block.id}' has an invalid field name '${block.field}'.`;
				}
				if (block.text !== undefined && block.text !== null) {
					if (/[\p{Cc}]/u.test(block.text.replace(/\n/g, ''))) {
						return 'Block text may not contain control characters.';
					}
					if (Array.from(block.text).length > VISUAL_LIMITS.text) {
						return 'Block text must be at most 200 characters.';
					}
				}
				const shown = block.show_at ?? [];
				if (new Set(shown).size !== shown.length) {
					return `Block '${block.id}' repeats a show_at breakpoint.`;
				}
				const options = valueProblem(block.options ?? {}, VISUAL_LIMITS.options);
				if (options) return options;
				if (block.kind === 'custom') {
					const code = block.code;
					if (!code) return `Custom block '${block.id}' must include a code payload.`;
					customCount += 1;
					if (customCount > VISUAL_LIMITS.customBlocks) {
						return `A visual card may hold at most ${VISUAL_LIMITS.customBlocks} custom code blocks.`;
					}
					if (code.html.trim().length === 0) {
						return `Custom block '${block.id}' HTML cannot be empty.`;
					}
					if (utf8Bytes(code.html) > VISUAL_LIMITS.customHtmlBytes) {
						return `Custom block '${block.id}' HTML exceeds the ${VISUAL_LIMITS.customHtmlBytes}-byte limit.`;
					}
					if (hasDisallowedHtmlControl(code.html)) {
						return `Custom block '${block.id}' HTML may not contain control characters other than tab or newline.`;
					}
					if (code.height !== undefined && code.height !== null) {
						if (
							!Number.isInteger(code.height) ||
							code.height < VISUAL_LIMITS.customMinHeight ||
							code.height > VISUAL_LIMITS.customMaxHeight
						) {
							return `Custom block '${block.id}' height must be between ${VISUAL_LIMITS.customMinHeight} and ${VISUAL_LIMITS.customMaxHeight} pixels.`;
						}
					}
					const seenReads = new Set<string>();
					for (const read of code.reads ?? []) {
						if (!isCanonicalReadId(read)) return `Unknown read feed '${read}'.`;
						if (seenReads.has(read)) {
							return `Duplicate read feed '${read}' in custom block '${block.id}'.`;
						}
						seenReads.add(read);
						rollupReads.add(read);
					}
					if (rollupReads.size > VISUAL_LIMITS.reads) {
						return `A visual card may declare at most ${VISUAL_LIMITS.reads} reads.`;
					}
					const seenDoes = new Set<string>();
					for (const action of code.does ?? []) {
						if (!VALID_ACTION_SET.has(action)) return `Unknown action '${String(action)}'.`;
						if (seenDoes.has(action)) {
							return `Custom block '${block.id}' must not repeat actions.`;
						}
						seenDoes.add(action);
						rollupDoes.add(action);
					}
					if (rollupDoes.size > VISUAL_LIMITS.actions) {
						return `A visual card may declare at most ${VISUAL_LIMITS.actions} actions.`;
					}
					const seenPlugins = new Set<string>();
					for (const entry of code.plugins ?? []) {
						if (!PLUGIN_NAME.test(entry.plugin)) {
							return `Invalid plugin name '${entry.plugin}'.`;
						}
						if (!VALID_METHODS.has(entry.method)) {
							return `Invalid plugin method '${String(entry.method)}'.`;
						}
						if (!isValidPluginPath(entry.path)) {
							return `Invalid plugin path '${entry.path}'.`;
						}
						const key = `${entry.plugin}:${entry.method}:${entry.path}`;
						if (seenPlugins.has(key)) {
							return `Custom block '${block.id}' must not repeat the same plugin route.`;
						}
						seenPlugins.add(key);
						rollupPlugins.add(key);
					}
					if (rollupPlugins.size > VISUAL_LIMITS.plugins) {
						return `A visual card may declare at most ${VISUAL_LIMITS.plugins} plugin routes.`;
					}
					const seenFeeds = new Set<string>();
					for (const slug of code.feeds ?? []) {
						if (!FEED_SLUG.test(slug)) return `Invalid feed slug '${slug}'.`;
						if (seenFeeds.has(slug)) {
							return `Duplicate feed slug '${slug}' in custom block '${block.id}'.`;
						}
						seenFeeds.add(slug);
						rollupFeeds.add(slug);
					}
					if (rollupFeeds.size > VISUAL_LIMITS.feeds) {
						return `A visual card may declare at most ${VISUAL_LIMITS.feeds} named feeds.`;
					}
				} else if (block.code !== undefined && block.code !== null) {
					return 'Only custom blocks may carry a code payload.';
				}
			}
		}
	}
	const maxJsonBytes =
		customCount > 0 ? VISUAL_LIMITS.maxStoredDefinitionBytes : VISUAL_LIMITS.maxDefinitionBytes;
	const serializedBytes = utf8Bytes(JSON.stringify({ kind: 'visual', ...cleanDefinition(def) }));
	if (serializedBytes > maxJsonBytes) {
		return `Card definition exceeds the ${maxJsonBytes}-byte storage limit.`;
	}
	return null;
}

/**
 * A copy fit to save: empty text, labels, Show at lists and option maps
 * dropped, as the server leaves them out of its answer.
 */
export function cleanDefinition(def: VisualCardDefinition): VisualCardDefinition {
	const copy = copyOf(def);
	for (const source of copy.sources) {
		const label = source.label?.trim();
		if (label) source.label = label;
		else delete source.label;
	}
	for (const block of allBlocks(copy)) {
		if (block.text !== undefined && block.text !== null && block.text.trim() === '') {
			delete block.text;
		}
		if (!block.source) delete block.source;
		if (!block.field) delete block.field;
		if (!block.show_at?.length || block.show_at.length === BREAKPOINTS.length) {
			delete block.show_at;
		}
		if (block.options && Object.keys(block.options).length === 0) delete block.options;
		if (block.kind !== 'custom') {
			delete block.code;
		} else if (block.code) {
			block.code = {
				html: block.code.html,
				height: block.code.height ?? VISUAL_LIMITS.customDefaultHeight,
				reads: [...(block.code.reads ?? [])],
				does: [...(block.code.does ?? [])],
				storage: Boolean(block.code.storage),
				plugins: (block.code.plugins ?? []).map((entry) => ({ ...entry })),
				feeds: [...(block.code.feeds ?? [])]
			};
		}
	}
	return copy;
}

// ---- the portable file ----

export const PORTABLE_FORMAT = 'droppedneedle.card';

export interface PortableVisualCard {
	format: typeof PORTABLE_FORMAT;
	version: 1;
	title: string;
	description: string;
	stock: CardStock;
	default_width: BoardWidth;
	default_rows: number;
	definition: VisualCardDefinition;
}

/** A source an import has to bind again: it reads one artist or list by an id the file left out. */
export function needsBinding(
	source: VisualSource
): 'artist' | 'playlist' | 'smart_playlist' | null {
	const params = source.params ?? {};
	switch (source.read) {
		case 'library.artist':
		case 'library.artist_albums':
		case 'library.artist_gap':
			return typeof params.artist_id === 'string' && params.artist_id ? null : 'artist';
		case 'playlists.tracks':
			return typeof params.playlist_id === 'string' && params.playlist_id ? null : 'playlist';
		case 'smart_playlists.tracks':
			return typeof params.playlist_id === 'string' && params.playlist_id ? null : 'smart_playlist';
		default:
			return null;
	}
}

export type PortableParse = { ok: true; card: PortableVisualCard } | { ok: false; message: string };

const STOCKS: readonly CardStock[] = ['plain', 'bordered', 'paper', 'torn'];
const WIDTHS: readonly BoardWidth[] = ['quarter', 'half', 'three_quarter', 'full'];
const KINDS = new Set(Object.keys(BLOCK_LABELS));

const isRecord = (value: unknown): value is Record<string, unknown> =>
	typeof value === 'object' && value !== null && !Array.isArray(value);

const isValueMap = (value: unknown) =>
	value === undefined ||
	(isRecord(value) &&
		Object.values(value).every((each) => ['string', 'number', 'boolean'].includes(typeof each)));

const isOptionalText = (value: unknown) =>
	value === undefined || value === null || typeof value === 'string';

const isStringArray = (value: unknown) =>
	value === undefined ||
	(Array.isArray(value) && value.every((entry) => typeof entry === 'string'));

function isCustomCodeShape(value: unknown): boolean {
	if (value === undefined || value === null) return true;
	if (!isRecord(value) || typeof value.html !== 'string') return false;
	if (value.height !== undefined && value.height !== null && typeof value.height !== 'number') {
		return false;
	}
	if (!isStringArray(value.reads) || !isStringArray(value.does) || !isStringArray(value.feeds)) {
		return false;
	}
	if (value.storage !== undefined && typeof value.storage !== 'boolean') return false;
	if (value.plugins !== undefined) {
		if (!Array.isArray(value.plugins)) return false;
		for (const entry of value.plugins) {
			if (
				!isRecord(entry) ||
				typeof entry.plugin !== 'string' ||
				typeof entry.method !== 'string' ||
				typeof entry.path !== 'string'
			) {
				return false;
			}
		}
	}
	return true;
}

/** What is wrong with the shape of a file's layout, before any of it is read; null when nothing. */
function shapeProblem(wire: unknown): string | null {
	if (!isRecord(wire) || !Array.isArray(wire.bands)) return 'This card has no layout.';
	if (wire.sources !== undefined) {
		if (!Array.isArray(wire.sources)) return "This card's sources can't be read.";
		for (const source of wire.sources) {
			if (
				!isRecord(source) ||
				typeof source.id !== 'string' ||
				typeof source.read !== 'string' ||
				!isValueMap(source.params) ||
				!isOptionalText(source.label)
			) {
				return "This card's sources can't be read.";
			}
		}
	}
	for (const band of wire.bands) {
		if (!isRecord(band) || typeof band.id !== 'string' || !Array.isArray(band.columns)) {
			return "This card's layout can't be read.";
		}
		if (band.ratio !== undefined && !RATIOS.includes(band.ratio as VisualBandRatio)) {
			return "This card's layout can't be read.";
		}
		for (const column of band.columns) {
			if (!isRecord(column)) return "This card's layout can't be read.";
			if (column.blocks === undefined) continue;
			if (!Array.isArray(column.blocks)) return "This card's layout can't be read.";
			for (const block of column.blocks) {
				if (!isRecord(block) || typeof block.id !== 'string') {
					return "This card's blocks can't be read.";
				}
				if (typeof block.kind !== 'string' || !KINDS.has(block.kind)) {
					return `This card has a block this server doesn't know: ${String(block.kind)}.`;
				}
				if (
					!isOptionalText(block.source) ||
					!isOptionalText(block.field) ||
					!isOptionalText(block.text) ||
					!isValueMap(block.options)
				) {
					return "This card's blocks can't be read.";
				}
				if (
					block.show_at !== undefined &&
					(!Array.isArray(block.show_at) ||
						block.show_at.some((at) => !BREAKPOINTS.includes(at as VisualBreakpoint)))
				) {
					return "This card's blocks can't be read.";
				}
				if (!isCustomCodeShape(block.code)) {
					return "This card's custom block can't be read.";
				}
			}
		}
	}
	return null;
}

/** Reads a `.dncard.json` file far enough to review it; the server checks it again. */
export function parsePortableCard(text: string): PortableParse {
	let raw: unknown;
	try {
		raw = JSON.parse(text.replace(/^\uFEFF/, ''));
	} catch {
		return { ok: false, message: "This file isn't readable JSON." };
	}
	if (!isRecord(raw) || raw.format !== PORTABLE_FORMAT) {
		return { ok: false, message: "This file isn't a Studio card." };
	}
	if (raw.version !== 1) return { ok: false, message: 'This card is from a newer version.' };
	const shape = shapeProblem(raw.definition);
	if (shape) return { ok: false, message: shape };
	const stock = raw.stock ?? 'plain';
	const width = raw.default_width ?? 'half';
	const rows = raw.default_rows ?? 1;
	if (!STOCKS.includes(stock as CardStock))
		return { ok: false, message: 'This card has an unknown stock.' };
	if (!WIDTHS.includes(width as BoardWidth))
		return { ok: false, message: 'This card has an unknown size.' };
	if (typeof rows !== 'number' || !Number.isInteger(rows) || rows < 1 || rows > 3) {
		return { ok: false, message: 'This card asks for 1 to 3 rows only.' };
	}
	if (width === 'full' && !allowsFull(stock as CardStock)) {
		return { ok: false, message: 'Paper and torn cards are not placed at full width.' };
	}
	const def = fromWire(raw.definition as WireDefinition);
	const problem = definitionProblem(def);
	if (problem) return { ok: false, message: problem };
	return {
		ok: true,
		card: {
			format: PORTABLE_FORMAT,
			version: 1,
			title: typeof raw.title === 'string' ? raw.title : 'Studio card',
			description: typeof raw.description === 'string' ? raw.description : '',
			stock: stock as CardStock,
			default_width: width as BoardWidth,
			default_rows: rows,
			definition: def
		}
	};
}

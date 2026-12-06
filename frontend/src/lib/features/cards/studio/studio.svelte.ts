// The card being made in the Studio: its document, title and stock, the
// selected block, and every change a person makes, each saying in one
// short line what it did. Nothing is saved until the sheet's main button.
import type { CardSettingValue, CardStock } from '../queries/cards.svelte';
import {
	BLOCK_LABELS,
	BREAKPOINT_SHORT,
	VISUAL_LIMITS,
	addBand,
	allBlocks,
	blankDefinition,
	blockById,
	blockCount,
	cleanDefinition,
	copyOf,
	customBlockCount,
	duplicateBlock,
	insertBlock,
	moveAcross,
	moveBlock,
	moveBlockTo,
	newBlockId,
	newSourceId,
	placeOf,
	removeBand,
	removeBlock,
	removeSource,
	setRatio,
	sourceById,
	sourceLetter,
	type BlockPlace,
	type CustomBlockCode,
	type VisualBandRatio,
	type VisualBlock,
	type VisualBlockKind,
	type VisualCardDefinition,
	type VisualSource
} from '../visual/document';
import {
	CHIP_LEADS,
	KIND_LABELS,
	KIND_READ,
	isCounted,
	kindOf,
	setChip,
	startingParams,
	type ChipId,
	type SourceKind
} from '../visual/sources';
import type { StudioStart } from './templates';

/** Which kinds of source each block can read, the first the one it adds when none fits. */
const READS_FOR: Partial<Record<VisualBlockKind, (kind: SourceKind) => boolean>> = {
	figure: (kind) => kind === 'stats' || isCounted(kind),
	meter: (kind) => kind === 'stats' || kind === 'artist_albums',
	tags: (kind) => kind !== 'stats',
	cover: (kind) => kind !== 'stats' && kind !== 'requests' && kind !== 'concerts',
	shelf: (kind) => isCounted(kind),
	now_playing: (kind) => kind === 'now_playing',
	gig: (kind) => kind === 'concerts',
	buttons: (kind) => kind !== 'stats',
	headline: (kind) => kind !== 'stats',
	kicker: () => true
};

const ADDS: Partial<Record<VisualBlockKind, SourceKind>> = {
	figure: 'stats',
	meter: 'stats',
	tags: 'albums',
	cover: 'albums',
	shelf: 'albums',
	now_playing: 'now_playing',
	gig: 'concerts',
	buttons: 'albums'
};

/** The kind of source a new source for a block reads: one the block can draw. */
export const sourceKindFor = (kind: VisualBlockKind): SourceKind => ADDS[kind] ?? 'albums';

export const RATIO_LABELS: Record<VisualBandRatio, string> = {
	'1': 'One column',
	'1:1': 'Two even columns',
	'2:1': 'Wide, then narrow',
	'1:2': 'Narrow, then wide',
	'1:1:1': 'Three columns'
};

export const suits = (block: VisualBlockKind, kind: SourceKind | null) =>
	Boolean(kind && READS_FOR[block]?.(kind));

export const DEFAULT_CUSTOM_BLOCK_HTML = `<style>
  .blk-box {
    display: grid;
    gap: 4px;
    align-content: center;
    height: 100%;
    padding: 10px 12px;
    border: 1px solid var(--dn-line);
    border-radius: var(--radius-field, 8px);
    box-sizing: border-box;
  }
  .blk-meta {
    margin: 0;
    font-family: var(--font-mono);
    font-size: 0.75rem;
    font-variant-numeric: tabular-nums;
    color: var(--dn-muted);
  }
</style>
<div class="blk-box">
  <p class="dn-kicker">Custom block</p>
  <p class="dn-title" id="heading">Ready to code</p>
  <p class="blk-meta" id="meta"></p>
</div>
<script type="module">
  const meta = document.getElementById('meta');
  function draw() {
    const { w, h, look } = dn.size;
    meta.textContent = w + ' x ' + h + ' · ' + look + ' · ' + dn.theme.name;
  }
  dn.on('size', draw);
  dn.on('theme', draw);
  draw();
</script>`;

/** The fields a card is saved with, as the server compares them. */
export interface StudioFields {
	title: string;
	stock: CardStock;
	definition: VisualCardDefinition;
}

export class StudioDraft {
	definition = $state<VisualCardDefinition>(blankDefinition());
	title = $state('New card');
	stock = $state<CardStock>('plain');
	selected = $state<string | null>(null);
	/** The block picked up from the keyboard, and where it was. */
	lifted = $state<string | null>(null);
	#home: BlockPlace | null = null;
	/** What the last change did, for the sheet's status line. */
	status = $state('');
	#saved = $state('');

	/** True once anything differs from what was opened or saved. */
	readonly dirty = $derived(this.#key() !== this.#saved);

	#key(): string {
		return JSON.stringify({
			title: this.title.trim(),
			stock: this.stock,
			definition: cleanDefinition(this.definition)
		});
	}

	/** Starts over from a template or a saved card; what it holds counts as saved. */
	open(start: Pick<StudioStart, 'title' | 'stock' | 'definition'>, saved = true) {
		this.definition = copyOf(start.definition);
		this.title = start.title;
		this.stock = start.stock;
		this.selected = allBlocks(this.definition)[0]?.id ?? null;
		this.#saved = saved ? this.#key() : '';
	}

	markSaved() {
		this.#saved = this.#key();
	}

	fields(): StudioFields {
		return {
			title: this.title.trim(),
			stock: this.stock,
			definition: cleanDefinition(this.definition)
		};
	}

	get block(): VisualBlock | null {
		return blockById(this.definition, this.selected);
	}

	label(block: VisualBlock | null): string {
		return block ? BLOCK_LABELS[block.kind] : 'Block';
	}

	select(id: string | null) {
		this.selected = id;
	}

	lift(id: string) {
		this.selected = id;
		this.lifted = id;
		this.#home = placeOf(this.definition, id);
		this.status = `${this.label(this.block)} picked up. Arrows move it, Enter drops it, Escape puts it back.`;
	}

	drop() {
		const id = this.lifted;
		this.lifted = null;
		this.#home = null;
		const place = id ? placeOf(this.definition, id) : null;
		if (id && place)
			this.status = `${this.label(blockById(this.definition, id))} dropped: ${placeLine(place)}.`;
	}

	cancel() {
		const id = this.lifted;
		if (id && this.#home) moveBlockTo(this.definition, id, this.#home);
		this.lifted = null;
		this.#home = null;
		if (id) this.status = `${this.label(blockById(this.definition, id))} put back.`;
	}

	// ---- sources ----

	/** A source of a kind, new, with its letter; null at three. */
	addSource(kind: SourceKind, params?: Record<string, CardSettingValue>): VisualSource | null {
		const id = newSourceId(this.definition);
		if (!id) {
			this.status = `A card reads ${VISUAL_LIMITS.sources} sources at most.`;
			return null;
		}
		const source: VisualSource = {
			id,
			read: KIND_READ[kind],
			params: { ...startingParams(kind), ...params }
		};
		this.definition.sources.push(source);
		this.status = `Source ${sourceLetter(id)} added.`;
		return source;
	}

	/** Changes what a source reads; its blocks keep reading it. */
	setSourceKind(id: string, kind: SourceKind) {
		const source = sourceById(this.definition, id);
		if (!source) return;
		source.read = KIND_READ[kind];
		source.params = startingParams(kind);
		delete source.label;
		for (const block of allBlocks(this.definition)) {
			if (block.source === id) delete block.field;
		}
		this.status = `Source ${sourceLetter(id)} shows ${KIND_LABELS[kind]}.`;
	}

	/** Sets one chip of a source's sentence. */
	setChip(id: string, chip: ChipId, value: string, label: string) {
		const source = sourceById(this.definition, id);
		if (!source) return;
		setChip(source, chip, value);
		this.status = `Source ${sourceLetter(id)}: ${CHIP_LEADS[chip]} set to ${label}.`;
	}

	/** Points a source at one artist, or none, keeping the name for its sentence and an export. */
	setArtist(id: string, artistId: string, name: string) {
		const source = sourceById(this.definition, id);
		if (!source) return;
		const params = { ...(source.params ?? {}) };
		if (artistId) params.artist_id = artistId;
		else delete params.artist_id;
		source.params = params;
		if (artistId && name) source.label = name;
		else delete source.label;
		this.status = artistId
			? `Source ${sourceLetter(id)} reads ${name}.`
			: `Source ${sourceLetter(id)} has no artist.`;
	}

	/** Points a source at one of the person's smart playlists. */
	setList(id: string, listId: string, name: string) {
		const source = sourceById(this.definition, id);
		if (!source) return;
		source.params = { ...(source.params ?? {}), playlist_id: listId };
		source.label = name;
		this.status = `Source ${sourceLetter(id)} reads ${name}.`;
	}

	dropSource(id: string) {
		const used = allBlocks(this.definition).filter((block) => block.source === id).length;
		removeSource(this.definition, id);
		this.status =
			used > 0
				? `Source ${sourceLetter(id)} removed. ${used} ${used === 1 ? 'block reads' : 'blocks read'} nothing now.`
				: `Source ${sourceLetter(id)} removed.`;
	}

	/** The source a new block of a kind reads: the selection's, another that suits, or a new one. */
	#sourceFor(kind: VisualBlockKind): string | undefined {
		if (!READS_FOR[kind]) return undefined;
		const near = this.block?.source ?? null;
		const nearKind = kindOf(sourceById(this.definition, near)?.read ?? '');
		if (near && suits(kind, nearKind)) return near;
		const fit = this.definition.sources.find((source) => suits(kind, kindOf(source.read)));
		if (fit) return fit.id;
		const adds = ADDS[kind];
		if (adds && this.definition.sources.length < VISUAL_LIMITS.sources) {
			return this.addSource(adds, kind === 'shelf' && adds === 'albums' ? { limit: 4 } : undefined)
				?.id;
		}
		return undefined;
	}

	// ---- blocks ----

	#newBlock(kind: VisualBlockKind): VisualBlock {
		const block: VisualBlock = { id: newBlockId(this.definition), kind };
		const source = this.#sourceFor(kind);
		if (source) block.source = source;
		switch (kind) {
			case 'kicker':
				if (!source) block.text = 'A short label';
				break;
			case 'headline':
				if (source) block.field = 'title';
				else block.text = 'A headline';
				break;
			case 'note':
				block.text = 'A short note.';
				break;
			case 'figure':
				block.field =
					kindOf(sourceById(this.definition, source)?.read ?? '') === 'stats' ? 'albums' : 'count';
				break;
			case 'meter':
				block.field =
					kindOf(sourceById(this.definition, source)?.read ?? '') === 'stats' ? 'lossless' : 'gap';
				break;
			case 'buttons':
				block.options = { first: 'play', second: 'open' };
				break;
			case 'rule':
				block.options = { look: 'hairline' };
				break;
			case 'custom':
				block.text = 'Custom block';
				block.code = {
					html: DEFAULT_CUSTOM_BLOCK_HTML,
					height: VISUAL_LIMITS.customDefaultHeight,
					reads: [],
					does: [],
					storage: false,
					plugins: [],
					feeds: []
				};
				break;
		}
		return block;
	}

	/** Where a click on Add puts a block: under the selected one, else at the end of the first column. */
	#below(): BlockPlace {
		const place = this.selected ? placeOf(this.definition, this.selected) : null;
		if (place) return { ...place, index: place.index + 1 };
		const last = this.definition.bands.length - 1;
		return { band: Math.max(last, 0), column: 0, index: Number.MAX_SAFE_INTEGER };
	}

	add(kind: VisualBlockKind, at?: BlockPlace): VisualBlock | null {
		if (blockCount(this.definition) >= VISUAL_LIMITS.blocks) {
			this.status = `A card holds ${VISUAL_LIMITS.blocks} blocks. Delete one first.`;
			return null;
		}
		if (kind === 'custom' && customBlockCount(this.definition) >= VISUAL_LIMITS.customBlocks) {
			this.status = `A Studio card holds ${VISUAL_LIMITS.customBlocks} custom blocks at most.`;
			return null;
		}
		const place = at ?? this.#below();
		const before = this.block;
		const block = this.#newBlock(kind);
		if (!insertBlock(this.definition, block, place)) {
			this.status = `That column holds ${VISUAL_LIMITS.blocksPerColumn} blocks.`;
			return null;
		}
		this.selected = block.id;
		this.status =
			before && !at
				? `${BLOCK_LABELS[kind]} added below ${this.label(before)}.`
				: `${BLOCK_LABELS[kind]} added.`;
		return block;
	}

	remove(id: string) {
		const place = placeOf(this.definition, id);
		const block = removeBlock(this.definition, id);
		if (!block || !place) return;
		const column = this.definition.bands[place.band]?.columns[place.column]?.blocks ?? [];
		this.selected = (column[place.index] ?? column[place.index - 1])?.id ?? null;
		this.status = `${this.label(block)} deleted.`;
	}

	duplicate(id: string) {
		const target = blockById(this.definition, id);
		if (
			target?.kind === 'custom' &&
			customBlockCount(this.definition) >= VISUAL_LIMITS.customBlocks
		) {
			this.status = `A Studio card holds ${VISUAL_LIMITS.customBlocks} custom blocks at most.`;
			return;
		}
		const copy = duplicateBlock(this.definition, id);
		if (!copy) {
			this.status = 'No room for a copy in that column.';
			return;
		}
		this.selected = copy.id;
		this.status = `${this.label(copy)} copied.`;
	}

	move(id: string, step: -1 | 1): boolean {
		const block = blockById(this.definition, id);
		const place = moveBlock(this.definition, id, step);
		this.status = place
			? `${this.label(block)} moved ${step < 0 ? 'up' : 'down'}: ${placeLine(place)}.`
			: `${this.label(block)} can't move ${step < 0 ? 'up' : 'down'}.`;
		return place !== null;
	}

	moveAcross(id: string, step: -1 | 1): boolean {
		const block = blockById(this.definition, id);
		const place = moveAcross(this.definition, id, step);
		this.status = place
			? `${this.label(block)} moved ${step < 0 ? 'left' : 'right'}: ${placeLine(place)}.`
			: `${this.label(block)} can't move ${step < 0 ? 'left' : 'right'}.`;
		return place !== null;
	}

	moveTo(id: string, place: BlockPlace) {
		const block = blockById(this.definition, id);
		if (moveBlockTo(this.definition, id, place)) {
			const now = placeOf(this.definition, id);
			this.status = now ? `${this.label(block)} moved: ${placeLine(now)}.` : '';
		}
	}

	/**
	 * Moves a dragged block to a visual insertion slot (measured before the
	 * block leaves its current slot). No-ops cleanly if dropped in place.
	 */
	dropMove(id: string, place: BlockPlace): boolean {
		const from = placeOf(this.definition, id);
		if (!from) return false;
		const sameCol = from.band === place.band && from.column === place.column;
		if (sameCol && (place.index === from.index || place.index === from.index + 1)) {
			return false;
		}
		const targetIndex = sameCol && from.index < place.index ? place.index - 1 : place.index;
		const block = blockById(this.definition, id);
		if (!moveBlockTo(this.definition, id, { ...place, index: targetIndex })) {
			this.status = `That column holds ${VISUAL_LIMITS.blocksPerColumn} blocks.`;
			return false;
		}
		this.selected = id;
		const now = placeOf(this.definition, id);
		this.status = now ? `${this.label(block)} moved: ${placeLine(now)}.` : '';
		return true;
	}

	/**
	 * Drops a dragged block onto the left or right edge of a band, adding a
	 * side-by-side column (1 -> 1:1, 2 cols -> 1:1:1) and placing it there.
	 */
	splitDrop(id: string, bandIndex: number, side: 'left' | 'right'): boolean {
		const targetBand = this.definition.bands[bandIndex];
		const from = placeOf(this.definition, id);
		if (!targetBand || !from) return false;
		if (targetBand.columns.length >= 3) return false;
		if (from.band === bandIndex) {
			const sourceCol = targetBand.columns[from.column];
			if (!sourceCol || sourceCol.blocks.length <= 1) return false;
		}
		const block = removeBlock(this.definition, id);
		if (!block) return false;
		if (side === 'left') targetBand.columns.unshift({ blocks: [block] });
		else targetBand.columns.push({ blocks: [block] });
		targetBand.ratio = targetBand.columns.length === 2 ? '1:1' : '1:1:1';
		this.selected = id;
		const now = placeOf(this.definition, id);
		this.status = now
			? `${this.label(block)} placed side by side: ${placeLine(now)}.`
			: `${this.label(block)} placed side by side.`;
		return true;
	}

	/** Drops a dragged block into a brand-new single-column band at the bottom. */
	dropInNewBand(id: string): boolean {
		if (this.definition.bands.length >= VISUAL_LIMITS.bands) {
			this.status = `A card holds ${VISUAL_LIMITS.bands} bands.`;
			return false;
		}
		const block = blockById(this.definition, id);
		if (!block) return false;
		const added = addBand(this.definition, '1');
		if (!added) return false;
		const bandIndex = this.definition.bands.length - 1;
		if (!moveBlockTo(this.definition, id, { band: bandIndex, column: 0, index: 0 })) return false;
		this.selected = id;
		this.status = `${this.label(block)} moved to band ${bandIndex + 1}.`;
		return true;
	}

	update(id: string, patch: Partial<Omit<VisualBlock, 'id' | 'kind'>>) {
		const block = blockById(this.definition, id);
		if (!block) return;
		Object.assign(block, patch);
	}

	setOption(id: string, key: string, value: CardSettingValue | null | undefined) {
		const block = blockById(this.definition, id);
		if (!block) return;
		const options = { ...(block.options ?? {}) };
		if (value === null || value === undefined) delete options[key];
		else options[key] = value;
		if (Object.keys(options).length === 0) delete block.options;
		else block.options = options;
	}

	updateCustomCode(id: string, patch: Partial<CustomBlockCode>) {
		const block = blockById(this.definition, id);
		if (!block || block.kind !== 'custom') return;
		const current: CustomBlockCode = block.code ?? {
			html: DEFAULT_CUSTOM_BLOCK_HTML,
			height: VISUAL_LIMITS.customDefaultHeight,
			reads: [],
			does: [],
			storage: false,
			plugins: [],
			feeds: []
		};
		block.code = { ...current, ...patch };
	}

	// ---- bands ----

	ratio(band: number, ratio: VisualBandRatio) {
		if (!setRatio(this.definition, band, ratio)) {
			this.status = `Band ${band + 1} has too many blocks to fit fewer columns.`;
			return;
		}
		this.status = `Band ${band + 1} is ${ratio === '1' ? 'one column' : ratio} now.`;
	}

	addBand(ratio: VisualBandRatio = '1') {
		const band = addBand(this.definition, ratio);
		this.status = band
			? `Band ${this.definition.bands.length} added.`
			: `A card holds ${VISUAL_LIMITS.bands} bands.`;
	}

	removeBand(band: number) {
		this.status = removeBand(this.definition, band)
			? `Band ${band + 1} removed.`
			: 'Empty the band first.';
	}

	/** "Show at" for the selected block: on or off at one size. */
	showAt(id: string, at: keyof typeof BREAKPOINT_SHORT, on: boolean) {
		const block = blockById(this.definition, id);
		if (!block) return;
		const all = Object.keys(BREAKPOINT_SHORT) as (keyof typeof BREAKPOINT_SHORT)[];
		const before = block.show_at?.length ? block.show_at : all;
		const next = all.filter((each) => (each === at ? on : before.includes(each)));
		if (next.length === 0) {
			this.status = 'A block shows at one size at least.';
			return;
		}
		block.show_at = next;
	}
}

/** "band 1, column 2". */
export function placeLine(place: BlockPlace): string {
	return `band ${place.band + 1}, column ${place.column + 1}`;
}

// What one block is handed to draw: its source's state and answer, the item
// it is about, and whether it carries the card's one acid button or one
// barcode. Worked out once per card, so blocks never read each other.
import type { BoardLook } from '$lib/ui/board/layout';
import type { CardSettingValue } from '../queries/cards.svelte';
import type { SourceState, VisualData } from './data.svelte';
import {
	allBlocks,
	sourceById,
	type VisualBlock,
	type VisualBreakpoint,
	type VisualCardDefinition,
	type VisualSource
} from './document';
import { shownAt } from './layout';
import {
	KIND_LABELS,
	gapMeter,
	kindOf,
	type Figure,
	type Meter,
	type SourceAnswer,
	type VisualItem
} from './sources';

export interface BlockData {
	status: SourceState['status'] | 'none';
	source: VisualSource | null;
	answer: SourceAnswer | null;
	/** The item the block is about: its source's first. */
	item: VisualItem | null;
	meter: Meter | null;
	/** The card's one acid button sits in this block. */
	primary: boolean;
	/** The card's one barcode is this rule. */
	barcode: boolean;
	/** Links and buttons work; off while the card is edited. */
	live: boolean;
	/** Drawn inside the Studio editor; empty blocks show a stub instead of collapsing. */
	editing: boolean;
	look: BoardLook;
}

export const option = (block: VisualBlock, key: string): CardSettingValue | undefined =>
	block.options?.[key];

export const textOption = (block: VisualBlock, key: string, fallback: string): string => {
	const value = option(block, key);
	return typeof value === 'string' && value ? value : fallback;
};

/** True when a block opts to collapse on Home instead of showing an empty state. */
export const hidesWhenEmpty = (block: VisualBlock): boolean =>
	option(block, 'hide_when_empty') === true;

/** The two buttons a Buttons block holds, the second maybe none. */
export function buttonsOf(block: VisualBlock): ('play' | 'shuffle' | 'open')[] {
	const pick = (key: string, fallback: string) => {
		const value = textOption(block, key, fallback);
		return value === 'play' || value === 'shuffle' || value === 'open' ? value : null;
	};
	return [pick('first', 'play'), pick('second', 'open')].filter(
		(value, index, list): value is 'play' | 'shuffle' | 'open' =>
			value !== null && list.indexOf(value) === index
	);
}

/** The buttons a Buttons block actually draws for one item at one look. */
export function shownButtonsOf(
	block: VisualBlock,
	item: VisualItem | null,
	look: BoardLook
): ('play' | 'shuffle' | 'open')[] {
	if (!item) return [];
	const list = buttonsOf(block).filter((button) =>
		button === 'open' ? Boolean(item.href) : Boolean(item.play)
	);
	return look === 'narrow' ? list.slice(0, 1) : list;
}

export interface VisualTag {
	text: string;
	lossless: boolean;
}

/** The tags a Tags block draws for one item at one look. */
export function tagsOf(item: VisualItem | null, look: BoardLook): VisualTag[] {
	if (!item) return [];
	const list: VisualTag[] = [];
	if (item.format) list.push({ text: item.format.toUpperCase(), lossless: item.lossless });
	if (item.genre) list.push({ text: item.genre, lossless: false });
	if (item.year) list.push({ text: String(item.year), lossless: false });
	if (item.inLibrary && item.kind !== 'album' && item.kind !== 'track') {
		list.push({ text: 'In library', lossless: false });
	}
	// a genre tagged the same as the format or year shows once
	const unique = list.filter(
		(tag, index) => list.findIndex((other) => other.text === tag.text) === index
	);
	return look === 'narrow' ? unique.slice(0, 2) : unique;
}

/** The figure a Figure block draws from its source's answer, or null. */
export function figureOf(block: VisualBlock, data: Pick<BlockData, 'answer'>): Figure | null {
	const figures = data.answer?.figures ?? {};
	return figures[block.field ?? ''] ?? Object.values(figures)[0] ?? null;
}

/** The source's name, for a kicker that names its source. */
export function sourceName(source: VisualSource): string {
	const label = source.label?.trim();
	if (label) return label;
	const kind = kindOf(source.read);
	const words = kind ? KIND_LABELS[kind] : source.read;
	return words.charAt(0).toUpperCase() + words.slice(1);
}

/** A field of the block's item, as text. */
export function fieldText(item: VisualItem | null, field: string | null | undefined): string {
	if (!item) return '';
	return item.fields[field || 'title'] ?? '';
}

/** What a Kicker prints: its words, else the field it shows, else its source's name. */
export function kickerText(block: VisualBlock, data: Pick<BlockData, 'item' | 'source'>): string {
	if (block.text?.trim()) return block.text.trim();
	if (block.field) return fieldText(data.item, block.field);
	return data.source ? sourceName(data.source) : '';
}

/** What a Headline prints: its words, else the field it shows (the title by default). */
export function headlineText(block: VisualBlock, item: VisualItem | null): string {
	if (block.text?.trim()) return block.text.trim();
	return fieldText(item, block.field);
}

/** True when a block has real content to draw (not an empty or missing state). */
export function blockHasContent(block: VisualBlock, data: BlockData): boolean {
	switch (block.kind) {
		case 'custom':
		case 'rule':
			return true;
		case 'note':
			return Boolean(block.text?.trim());
		case 'headline':
			return Boolean(headlineText(block, data.item));
		case 'kicker':
			if (data.source && !block.text?.trim() && hidesWhenEmpty(block) && !data.item) {
				return false;
			}
			return Boolean(kickerText(block, data));
		case 'now_playing':
			return Boolean(data.item);
		case 'gig':
			return Boolean(data.item?.gig);
		case 'shelf':
			return Boolean(data.answer && data.answer.items.length > 0);
		case 'cover':
			return Boolean(data.item?.art);
		case 'figure':
			return Boolean(figureOf(block, data));
		case 'meter':
			return Boolean(data.meter);
		case 'tags':
			return tagsOf(data.item, data.look).length > 0;
		case 'buttons':
			return shownButtonsOf(block, data.item, data.look).length > 0;
	}
}

/**
 * True when a block collapses completely out of flow on live Home instead of
 * drawing content, a loading skeleton, or a quiet empty state.
 */
export function isBlockCollapsedEmpty(block: VisualBlock, data: BlockData): boolean {
	if (data.editing) return false;
	if (block.kind === 'custom' || block.kind === 'rule') return false;
	if (block.kind === 'note') return !block.text?.trim();
	if ((block.kind === 'headline' || block.kind === 'kicker') && !data.source) {
		return !block.text?.trim();
	}
	if (!data.source) return true;
	if (data.status === 'loading') return false;
	if (blockHasContent(block, data)) return false;
	return hidesWhenEmpty(block);
}

/**
 * Every block's data at one size. The first Buttons block shown carries
 * the one acid button and the first barcode rule shown the one barcode.
 */
export function blockDataFor(
	def: VisualCardDefinition,
	data: VisualData,
	at: VisualBreakpoint,
	look: BoardLook,
	live: boolean,
	editing = false
): Map<string, BlockData> {
	const out = new Map<string, BlockData>();
	let primaryTaken = false;
	let barcodeTaken = false;
	for (const block of allBlocks(def)) {
		const source = sourceById(def, block.source);
		const state = source ? data.state(source.id) : null;
		const answer = state?.status === 'ready' ? state.answer : null;
		let meter: Meter | null = null;
		if (block.kind === 'meter' && answer && source) {
			const field = block.field || '';
			if (kindOf(source.read) === 'artist_albums' && (field === 'gap' || !field)) {
				const pair = (def.sources ?? []).find(
					(each) =>
						each.read === 'library.artist_gap' &&
						each.params?.artist_id === source.params?.artist_id
				);
				const paired = pair ? data.state(pair.id) : null;
				meter = gapMeter(answer, paired?.status === 'ready' ? paired.answer : null);
			} else {
				meter = answer.meters[field] ?? Object.values(answer.meters)[0] ?? null;
			}
		}
		const shown = shownAt(block, at);
		const primary = block.kind === 'buttons' && shown && !primaryTaken;
		if (primary) primaryTaken = true;
		const barcode =
			block.kind === 'rule' && shown && !barcodeTaken && option(block, 'look') === 'barcode';
		if (barcode) barcodeTaken = true;
		out.set(block.id, {
			status: state ? state.status : 'none',
			source,
			answer,
			item: answer?.items[0] ?? null,
			meter,
			primary,
			barcode,
			live,
			editing,
			look
		});
	}
	return out;
}

/**
 * The source the whole card is empty on, or null: only for single-source cards
 * without custom blocks or visible Now playing / Gig blocks, where at least one
 * bound block stays visible when empty and every bound block's source answered
 * nothing (or still needs its artist or list).
 */
export function emptySource(
	def: VisualCardDefinition,
	blocks: ReadonlyMap<string, BlockData>,
	at?: VisualBreakpoint
): VisualSource | null {
	let first: VisualSource | null = null;
	const boundSources = new Set<string>();
	let anyVisibleWhenEmpty = false;

	for (const block of allBlocks(def)) {
		if (at && !shownAt(block, at)) continue;
		if (block.kind === 'custom') return null;
		if ((block.kind === 'now_playing' || block.kind === 'gig') && !hidesWhenEmpty(block)) {
			return null;
		}
		const data = blocks.get(block.id);
		if (!data?.source) continue;
		boundSources.add(data.source.id);
		if (boundSources.size > 1) return null;
		if (!hidesWhenEmpty(block)) anyVisibleWhenEmpty = true;
		const nothing =
			data.status === 'unbound' ||
			(data.status === 'ready' &&
				data.answer !== null &&
				data.answer.items.length === 0 &&
				Object.keys(data.answer.figures).length === 0) ||
			(data.status === 'ready' &&
				data.answer !== null &&
				data.answer.items.length === 0 &&
				data.answer.figures.count?.value === '0');
		if (!nothing) return null;
		first ??= data.source;
	}
	if (!first || !anyVisibleWhenEmpty) return null;
	return first;
}

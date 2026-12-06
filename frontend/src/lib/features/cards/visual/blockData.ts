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
	if (block.field && data.item) return fieldText(data.item, block.field);
	return data.source ? sourceName(data.source) : '';
}

/** What a Headline prints: its words, else the field it shows (the title by default). */
export function headlineText(block: VisualBlock, item: VisualItem | null): string {
	if (block.text?.trim()) return block.text.trim();
	return fieldText(item, block.field);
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
 * The source the whole card is empty on, or null: every block that reads
 * a source reads one that answered nothing (or still needs its artist or
 * list), and at least one does.
 */
export function emptySource(
	def: VisualCardDefinition,
	blocks: ReadonlyMap<string, BlockData>
): VisualSource | null {
	let first: VisualSource | null = null;
	for (const block of allBlocks(def)) {
		if (block.kind === 'custom') return null;
		const data = blocks.get(block.id);
		if (!data?.source) continue;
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
	return first;
}

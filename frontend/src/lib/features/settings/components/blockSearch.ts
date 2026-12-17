// What "Search settings" finds, in either area: each block's name and the
// settings inside it, as its page shows them, with the other words people
// use for them. The words for each area are in `settingsSearch.ts` and
// `profileSearch.ts`; a page loads only the areas it searches.
import type { Component } from 'svelte';
import type { KitIcon } from '$lib/ui/Button.svelte';
import type { BlockId } from '../state/settingsPages';

export type RowIcon = KitIcon | Component<{ class?: string }>;

/** A setting's label on screen, then other words for it. */
export type Setting = readonly [label: string, words?: string];

export interface SearchBlock {
	/** The block's name: its row's title, and what search shows. */
	label: string;
	/** Its row's icon: a Lucide icon or a service's own mark. */
	icon?: RowIcon;
	words?: string;
	settings?: readonly Setting[];
}

/** One area's blocks, as search sees them. */
export interface SearchArea<B extends BlockId = BlockId> {
	/** Each block of the area, in page order. */
	blocks: Partial<Record<B, SearchBlock>>;
	// Methods, so an area of one kind of block passes where any area is taken.
	/** False for a block this person may not open. */
	opens(block: B): boolean;
	/**
	 * The page that holds the block: its name and other words for it, matched
	 * as words, and where it is, shown.
	 */
	place(block: B): { page: string; words?: string; where: string };
	href(block: B): string;
}

export interface SettingsMatch {
	block: BlockId;
	label: string;
	/** Where it lives, then the block when the label is a setting in a block named otherwise. */
	where: string;
	href: string;
}

const wordsOf = (text: string) =>
	text
		.toLowerCase()
		.split(/[^\p{L}\p{N}]+/u)
		.filter(Boolean);

/**
 * The settings where every typed word starts a word of the label, the other
 * words, the block or the page ("cover" finds Covers, not Discover). Labels
 * that start with the typed text come first, then labels holding every
 * word, then the rest; among equals a block comes before the settings inside
 * one, in page order. A person finds only what they can open.
 */
export function findSettings(query: string, areas: readonly SearchArea[]): SettingsMatch[] {
	const typed = wordsOf(query);
	if (typed.length === 0) return [];
	const phrase = query.trim().toLowerCase();
	const holds = (words: string[]) => typed.every((word) => words.some((w) => w.startsWith(word)));
	const ranked: { match: SettingsMatch; rank: number }[] = [];
	for (const area of areas) {
		for (const [block, entry] of Object.entries(area.blocks) as [BlockId, SearchBlock][]) {
			if (!area.opens(block)) continue;
			const { page, words, where: place } = area.place(block);
			const around = `${entry.label} ${entry.words ?? ''} ${page} ${words ?? ''}`;
			const href = area.href(block);
			const rows: Setting[] = [[entry.label], ...(entry.settings ?? [])];
			rows.forEach(([label, extra], index) => {
				if (!holds(wordsOf(`${label} ${extra ?? ''} ${around}`))) return;
				const tier = label.toLowerCase().startsWith(phrase) ? 0 : holds(wordsOf(label)) ? 1 : 2;
				const rank = tier + (index === 0 ? 0 : 0.5);
				const where = index === 0 || entry.label === page ? place : `${place} / ${entry.label}`;
				ranked.push({ match: { block, label, where, href }, rank });
			});
		}
	}
	return ranked.sort((a, b) => a.rank - b.rank).map(({ match }) => match);
}

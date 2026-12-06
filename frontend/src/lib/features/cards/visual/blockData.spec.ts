import { describe, expect, it } from 'vitest';
import {
	blockDataFor,
	blockHasContent,
	emptySource,
	hidesWhenEmpty,
	isBlockCollapsedEmpty,
	type BlockData
} from './blockData';
import type { VisualData } from './data.svelte';
import type { VisualBlock, VisualCardDefinition, VisualSource } from './document';
import type { SourceAnswer, VisualItem } from './sources';

const emptyAnswer = (figures: SourceAnswer['figures'] = {}): SourceAnswer => ({
	items: [],
	total: 0,
	figures,
	meters: {}
});

const albumItem: VisualItem = {
	key: 'alb-1',
	kind: 'album',
	title: 'Kind of Blue',
	fields: { title: 'Kind of Blue', artist: 'Miles Davis' },
	year: 1959,
	format: 'flac',
	genre: 'Jazz',
	lossless: true,
	inLibrary: true,
	art: { kind: 'album', albumId: 'alb-1', artMissing: false },
	href: '/album/alb-1',
	play: { kind: 'album', id: 'alb-1' }
};

const gigItem: VisualItem = {
	...albumItem,
	key: 'gig-1',
	kind: 'concert',
	gig: { day: '14', month: 'MAY', weekday: 'THU', place: 'London' }
};

function makeData(overrides: Partial<BlockData> = {}): BlockData {
	return {
		status: 'ready',
		source: { id: 'a', read: 'library.albums', params: { limit: 1 } },
		answer: emptyAnswer(),
		item: null,
		meter: null,
		primary: false,
		barcode: false,
		live: true,
		editing: false,
		look: 'medium',
		...overrides
	};
}

describe('hidesWhenEmpty', () => {
	it('returns true only when options.hide_when_empty is strictly true', () => {
		expect(hidesWhenEmpty({ id: 'k1', kind: 'gig' })).toBe(false);
		expect(hidesWhenEmpty({ id: 'k1', kind: 'gig', options: {} })).toBe(false);
		expect(hidesWhenEmpty({ id: 'k1', kind: 'gig', options: { hide_when_empty: false } })).toBe(
			false
		);
		expect(hidesWhenEmpty({ id: 'k1', kind: 'gig', options: { hide_when_empty: true } })).toBe(
			true
		);
	});
});

describe('blockHasContent and isBlockCollapsedEmpty', () => {
	it('never collapses while editing or for custom and rule blocks', () => {
		const gig: VisualBlock = {
			id: 'g1',
			kind: 'gig',
			source: 'a',
			options: { hide_when_empty: true }
		};
		expect(isBlockCollapsedEmpty(gig, makeData({ editing: true }))).toBe(false);
		expect(isBlockCollapsedEmpty({ id: 'r1', kind: 'rule' }, makeData())).toBe(false);
		expect(
			isBlockCollapsedEmpty(
				{ id: 'c1', kind: 'custom', code: { html: '<p>Hi</p>' } },
				makeData({ source: null })
			)
		).toBe(false);
	});

	it('collapses blank static notes, headlines, and kickers on live Home', () => {
		const noSource = makeData({ source: null, status: 'none', answer: null });
		expect(isBlockCollapsedEmpty({ id: 'n1', kind: 'note', text: '   ' }, noSource)).toBe(true);
		expect(isBlockCollapsedEmpty({ id: 'n2', kind: 'note', text: 'Hello' }, noSource)).toBe(false);
		expect(isBlockCollapsedEmpty({ id: 'h1', kind: 'headline' }, noSource)).toBe(true);
		expect(isBlockCollapsedEmpty({ id: 'h2', kind: 'headline', text: 'Title' }, noSource)).toBe(
			false
		);
		expect(isBlockCollapsedEmpty({ id: 'k1', kind: 'kicker' }, noSource)).toBe(true);
		expect(isBlockCollapsedEmpty({ id: 'k2', kind: 'kicker', text: 'Label' }, noSource)).toBe(
			false
		);
	});

	it('collapses data blocks with no source on live Home regardless of hide_when_empty', () => {
		const noSource = makeData({ source: null, status: 'none', answer: null });
		expect(isBlockCollapsedEmpty({ id: 's1', kind: 'shelf' }, noSource)).toBe(true);
		expect(isBlockCollapsedEmpty({ id: 'g1', kind: 'gig' }, noSource)).toBe(true);
		expect(isBlockCollapsedEmpty({ id: 'np', kind: 'now_playing' }, noSource)).toBe(true);
	});

	it('keeps loading blocks visible for their skeleton until settled, including a Figure with custom unit text', () => {
		const loading = makeData({ status: 'loading', answer: null });
		expect(
			isBlockCollapsedEmpty(
				{ id: 's1', kind: 'shelf', source: 'a', options: { hide_when_empty: true } },
				loading
			)
		).toBe(false);
		expect(
			isBlockCollapsedEmpty(
				{
					id: 'f1',
					kind: 'figure',
					source: 'a',
					text: 'albums',
					options: { hide_when_empty: true }
				},
				loading
			)
		).toBe(false);
	});

	it('collapses a source-bound Kicker with hide_when_empty when its source is empty even if field is unset', () => {
		const empty = makeData();
		const kickerHidden: VisualBlock = {
			id: 'k1',
			kind: 'kicker',
			source: 'a',
			options: { hide_when_empty: true }
		};
		expect(blockHasContent(kickerHidden, empty)).toBe(false);
		expect(isBlockCollapsedEmpty(kickerHidden, empty)).toBe(true);

		const kickerStatic: VisualBlock = {
			id: 'k2',
			kind: 'kicker',
			source: 'a',
			text: 'Fixed heading',
			options: { hide_when_empty: true }
		};
		expect(blockHasContent(kickerStatic, empty)).toBe(true);
		expect(isBlockCollapsedEmpty(kickerStatic, empty)).toBe(false);
	});

	it('collapses empty source-bound blocks only when hide_when_empty is enabled', () => {
		const empty = makeData();
		const gigDefault: VisualBlock = { id: 'g1', kind: 'gig', source: 'a' };
		const gigHidden: VisualBlock = {
			id: 'g2',
			kind: 'gig',
			source: 'a',
			options: { hide_when_empty: true }
		};
		expect(blockHasContent(gigDefault, empty)).toBe(false);
		expect(isBlockCollapsedEmpty(gigDefault, empty)).toBe(false);
		expect(isBlockCollapsedEmpty(gigHidden, empty)).toBe(true);

		const gigReady = makeData({
			answer: { ...emptyAnswer(), items: [gigItem] },
			item: gigItem
		});
		expect(blockHasContent(gigHidden, gigReady)).toBe(true);
		expect(isBlockCollapsedEmpty(gigHidden, gigReady)).toBe(false);
	});

	it('matches Tags, Buttons, Figure, Cover, Meter, Shelf, Headline, Kicker, and NowPlaying content rules', () => {
		const filled = makeData({
			answer: {
				items: [albumItem],
				total: 1,
				figures: { count: { value: '1', unit: 'Album' } },
				meters: { lossless: { kind: 'bar', share: 0.5, sentence: '50% lossless' } }
			},
			item: albumItem,
			meter: { kind: 'bar', share: 0.5, sentence: '50% lossless' }
		});
		const empty = makeData();

		for (const block of [
			{ id: '1', kind: 'now_playing', source: 'a' },
			{ id: '2', kind: 'shelf', source: 'a' },
			{ id: '3', kind: 'cover', source: 'a' },
			{ id: '4', kind: 'figure', source: 'a', field: 'count' },
			{ id: '5', kind: 'meter', source: 'a', field: 'lossless' },
			{ id: '6', kind: 'tags', source: 'a' },
			{ id: '7', kind: 'buttons', source: 'a', options: { first: 'play', second: 'open' } },
			{ id: '8', kind: 'headline', source: 'a', field: 'title' },
			{ id: '9', kind: 'kicker', source: 'a', field: 'artist' }
		] as VisualBlock[]) {
			expect(blockHasContent(block, filled), `${block.kind} filled`).toBe(true);
			expect(blockHasContent(block, empty), `${block.kind} empty`).toBe(false);
		}
	});
});

describe('emptySource', () => {
	const makeVisualData = (entries: Record<string, SourceAnswer>): VisualData => ({
		state: (id) => (id && entries[id] ? { status: 'ready', answer: entries[id] } : null)
	});

	const cardOf = (sources: VisualSource[], blocks: VisualBlock[]): VisualCardDefinition => ({
		version: 1,
		sources,
		bands: [{ id: 'band1', ratio: '1', columns: [{ blocks }] }]
	});

	it('keeps whole-card empty for a single-source card with visible blocks', () => {
		const def = cardOf(
			[{ id: 'a', read: 'library.albums', params: { limit: 1, genre: 'Jazz', rating: 5 } }],
			[{ id: 'h1', kind: 'headline', source: 'a', field: 'title' }]
		);
		const data = makeVisualData({ a: emptyAnswer({ count: { value: '0', unit: 'Albums' } }) });
		const blocks = blockDataFor(def, data, 'half', 'medium', true, false);
		expect(emptySource(def, blocks)?.id).toBe('a');
	});

	it('returns null when any block is Gig or Now playing with hide_when_empty off', () => {
		const def = cardOf(
			[
				{ id: 'a', read: 'following.concerts', params: { limit: 1 } },
				{ id: 'b', read: 'player.now', params: {} }
			],
			[
				{ id: 'g1', kind: 'gig', source: 'a' },
				{ id: 'np', kind: 'now_playing', source: 'b' }
			]
		);
		const data = makeVisualData({ a: emptyAnswer(), b: emptyAnswer() });
		const blocks = blockDataFor(def, data, 'half', 'medium', true, false);
		expect(emptySource(def, blocks)).toBeNull();

		const gigOnly = cardOf(
			[{ id: 'a', read: 'following.concerts', params: { limit: 1 } }],
			[{ id: 'g1', kind: 'gig', source: 'a' }]
		);
		const gigBlocks = blockDataFor(gigOnly, data, 'half', 'medium', true, false);
		expect(emptySource(gigOnly, gigBlocks)).toBeNull();
	});

	it('returns null for multi-source cards so each block keeps its own empty state', () => {
		const def = cardOf(
			[
				{ id: 'a', read: 'library.albums', params: { limit: 4 } },
				{ id: 'b', read: 'library.tracks', params: { limit: 4 } }
			],
			[
				{ id: 's1', kind: 'shelf', source: 'a' },
				{ id: 's2', kind: 'shelf', source: 'b' }
			]
		);
		const data = makeVisualData({ a: emptyAnswer(), b: emptyAnswer() });
		const blocks = blockDataFor(def, data, 'half', 'medium', true, false);
		expect(emptySource(def, blocks)).toBeNull();
	});

	it('returns null when every source-bound block has hide_when_empty enabled', () => {
		const def = cardOf(
			[{ id: 'a', read: 'library.albums', params: { limit: 1 } }],
			[
				{
					id: 'h1',
					kind: 'headline',
					source: 'a',
					field: 'title',
					options: { hide_when_empty: true }
				}
			]
		);
		const data = makeVisualData({ a: emptyAnswer() });
		const blocks = blockDataFor(def, data, 'half', 'medium', true, false);
		expect(emptySource(def, blocks)).toBeNull();
	});

	it('returns null when any block is a custom code block', () => {
		const def = cardOf(
			[{ id: 'a', read: 'library.albums', params: { limit: 1 } }],
			[
				{ id: 'h1', kind: 'headline', source: 'a', field: 'title' },
				{ id: 'c1', kind: 'custom', code: { html: '<p>Hi</p>' } }
			]
		);
		const data = makeVisualData({ a: emptyAnswer() });
		const blocks = blockDataFor(def, data, 'half', 'medium', true, false);
		expect(emptySource(def, blocks)).toBeNull();
	});

	it('skips blocks hidden by show_at when a breakpoint is provided', () => {
		const def = cardOf(
			[{ id: 'a', read: 'library.albums', params: { limit: 1 } }],
			[
				{ id: 'h1', kind: 'headline', source: 'a', field: 'title' },
				{ id: 'g1', kind: 'gig', source: 'a', show_at: ['full'] }
			]
		);
		const data = makeVisualData({ a: emptyAnswer() });
		const quarterBlocks = blockDataFor(def, data, 'quarter', 'narrow', true, false);
		expect(emptySource(def, quarterBlocks, 'quarter')?.id).toBe('a');
		const fullBlocks = blockDataFor(def, data, 'full', 'full', true, false);
		expect(emptySource(def, fullBlocks, 'full')).toBeNull();
	});
});

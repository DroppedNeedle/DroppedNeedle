import { describe, expect, it } from 'vitest';
import type { VisualCardDefinition } from './document';
import {
	BAND_GAP,
	BLOCK_GAP,
	fitCardBlocks,
	hiddenLine,
	layOut,
	tracksForColumns,
	type MeasuredBand
} from './layout';

const card: VisualCardDefinition = {
	version: 1,
	sources: [],
	bands: [
		{
			id: 'top',
			ratio: '1:1:1',
			columns: [
				{ blocks: [{ id: 'a', kind: 'kicker', text: 'A' }] },
				{ blocks: [{ id: 'b', kind: 'kicker', text: 'B', show_at: ['full', 'phone'] }] },
				{ blocks: [{ id: 'c', kind: 'kicker', text: 'C' }] }
			]
		},
		{
			id: 'pair',
			ratio: '2:1',
			columns: [
				{ blocks: [{ id: 'd', kind: 'headline', text: 'D' }] },
				{ blocks: [{ id: 'e', kind: 'note', text: 'E' }] }
			]
		}
	]
};

const ids = (columns: { block: { id: string } }[][]) =>
	columns.map((column) => column.map((laid) => laid.block.id));

describe('a card laid out at one size', () => {
	it('keeps three columns only at the wide and full looks', () => {
		expect(layOut(card, 'full', 'full')[0]?.stacked).toBe(false);
		expect(layOut(card, 'wide', 'three_quarter')[0]?.stacked).toBe(false);
		const medium = layOut(card, 'medium', 'half')[0];
		expect(medium?.stacked).toBe(true);
		expect(medium?.tracks).toBe('minmax(0, 1fr)');
	});

	it('keeps two columns until the narrow look, then stacks them in column order', () => {
		expect(layOut(card, 'medium', 'half')[1]?.stacked).toBe(false);
		expect(layOut(card, 'medium', 'half')[1]?.tracks).toBe('minmax(0, 2fr) minmax(0, 1fr)');
		const narrow = layOut(card, 'narrow', 'quarter')[1];
		expect(narrow?.stacked).toBe(true);
		expect(narrow && ids(narrow.columns)).toEqual([['d', 'e']]);
	});

	it('leaves out a block whose Show at list skips this size', () => {
		expect(ids(layOut(card, 'wide', 'three_quarter')[0]?.columns ?? [])).toEqual([
			['a'],
			[],
			['c']
		]);
		expect(ids(layOut(card, 'full', 'full')[0]?.columns ?? [])).toEqual([['a'], ['b'], ['c']]);
		expect(ids(layOut(card, 'medium', 'phone')[0]?.columns ?? [])).toEqual([['a', 'b', 'c']]);
	});

	it('recomputes grid tracks cleanly when empty columns are omitted in live mode', () => {
		expect(tracksForColumns(1, 2, 'minmax(0, 2fr) minmax(0, 1fr)')).toBe('minmax(0, 1fr)');
		expect(tracksForColumns(2, 3, 'repeat(3, minmax(0, 1fr))')).toBe('repeat(2, minmax(0, 1fr))');
		expect(tracksForColumns(2, 2, 'minmax(0, 2fr) minmax(0, 1fr)')).toBe(
			'minmax(0, 2fr) minmax(0, 1fr)'
		);
	});
});

describe('overset', () => {
	const band = (...columns: [string, number][][]): MeasuredBand => ({
		columns: columns.map((column) => column.map(([id, height]) => ({ id, height })))
	});

	it('hides nothing when every column fits', () => {
		expect(
			fitCardBlocks(
				[
					band(
						[
							['a', 40],
							['b', 40]
						],
						[['c', 90]]
					)
				],
				100
			).hidden.size
		).toBe(0);
	});

	it('drops whole blocks from the end of each column, each column on its own', () => {
		const hidden = fitCardBlocks(
			[
				band(
					[
						['a', 40],
						['b', 40],
						['c', 40]
					],
					[
						['d', 60],
						['e', 60]
					]
				)
			],
			40 + BLOCK_GAP + 40
		).hidden;
		expect([...hidden].sort()).toEqual(['c', 'e']);
	});

	it('never shows a block below one that did not fit', () => {
		const hidden = fitCardBlocks(
			[
				band([
					['a', 30],
					['tall', 200],
					['small', 10]
				])
			],
			100
		).hidden;
		expect([...hidden].sort()).toEqual(['small', 'tall']);
	});

	it('gives later bands what the earlier ones leave, and hides every band after a cut', () => {
		const fits = fitCardBlocks([band([['a', 50]]), band([['b', 30]])], 50 + BAND_GAP + 30).hidden;
		expect(fits.size).toBe(0);
		const cut = fitCardBlocks(
			[
				band([
					['a', 50],
					['b', 80]
				]),
				band([['c', 10]]),
				band([['d', 10]])
			],
			100
		).hidden;
		expect([...cut].sort()).toEqual(['b', 'c', 'd']);
	});

	it('counts an empty band only by its floor', () => {
		const hidden = fitCardBlocks(
			[{ min: 44, columns: [[]] }, band([['a', 50]])],
			44 + BAND_GAP + 40
		).hidden;
		expect([...hidden]).toEqual(['a']);
	});

	it('says how many were hidden and where', () => {
		expect(hiddenLine(1, 'quarter')).toBe('1 block hidden at 1/4');
		expect(hiddenLine(2, 'three_quarter')).toBe('2 blocks hidden at 3/4');
		expect(hiddenLine(3, 'phone')).toBe('3 blocks hidden on a phone');
	});
});

describe('progressive Shelf fitting', () => {
	it('fits 4 of 5 rows on a 1-row card instead of hiding the Shelf whole', () => {
		const bands: MeasuredBand[] = [
			{
				columns: [
					[
						{
							id: 'shelf',
							height: 208,
							flex: { itemCount: 5, rowHeight: 40, rowGap: 2, perRow: 1 }
						}
					]
				]
			}
		];
		const fit = fitCardBlocks(bands, 192);
		expect(fit.hidden.size).toBe(0);
		expect(fit.shelfLimits.get('shelf')).toBe(4);
		expect(fit.clipped).toBe(1);
	});

	it('trims a Shelf below a Meter to the rows that fit and hides blocks after it', () => {
		const bands: MeasuredBand[] = [
			{
				columns: [
					[
						{ id: 'meter', height: 56 },
						{
							id: 'shelf',
							height: 208,
							flex: { itemCount: 5, rowHeight: 40, rowGap: 2, perRow: 1 }
						},
						{ id: 'tail', height: 20 }
					]
				]
			}
		];
		// Remaining after meter (56) + BLOCK_GAP (8) = 128 -> fits 3 rows (124px), clips 2.
		const fit = fitCardBlocks(bands, 192);
		expect([...fit.hidden]).toEqual(['tail']);
		expect(fit.shelfLimits.get('shelf')).toBe(3);
		expect(fit.clipped).toBe(2);
	});

	it('hides the Shelf whole when less than one row fits', () => {
		const bands: MeasuredBand[] = [
			{
				columns: [
					[
						{ id: 'hero', height: 150 },
						{
							id: 'shelf',
							height: 208,
							flex: { itemCount: 5, rowHeight: 40, rowGap: 2, perRow: 1 }
						}
					]
				]
			}
		];
		// Remaining after hero (150) + BLOCK_GAP (8) = 34px < 40px rowHeight.
		const fit = fitCardBlocks(bands, 192);
		expect([...fit.hidden]).toEqual(['shelf']);
		expect(fit.shelfLimits.has('shelf')).toBe(false);
		expect(fit.clipped).toBe(0);
	});

	it('never oscillates when the trimmed DOM height shrinks after clipping', () => {
		const first = fitCardBlocks(
			[
				{
					columns: [
						[
							{
								id: 'shelf',
								height: 208,
								flex: { itemCount: 5, rowHeight: 40, rowGap: 2, perRow: 1 }
							}
						]
					]
				}
			],
			192
		);
		expect(first.shelfLimits.get('shelf')).toBe(4);

		// Re-run with the trimmed 4-row DOM height (166px); flex still reports 5 items -> same 4-row limit.
		const second = fitCardBlocks(
			[
				{
					columns: [
						[
							{
								id: 'shelf',
								height: 166,
								flex: { itemCount: 5, rowHeight: 40, rowGap: 2, perRow: 1 }
							}
						]
					]
				}
			],
			192
		);
		expect(second.hidden.size).toBe(0);
		expect(second.shelfLimits.get('shelf')).toBe(4);
		expect(second.clipped).toBe(1);
	});

	it('trims multi-row Covers shelves to whole rows when space is tight', () => {
		const bands: MeasuredBand[] = [
			{
				columns: [
					[
						{
							id: 'covers',
							height: 200,
							flex: { itemCount: 8, rowHeight: 80, rowGap: 8, perRow: 4 }
						}
					]
				]
			}
		];
		// 1 row = 80px fits in 140px; 2 rows = 168px does not -> trims to 4 covers.
		const fit = fitCardBlocks(bands, 140);
		expect(fit.hidden.size).toBe(0);
		expect(fit.shelfLimits.get('covers')).toBe(4);
		expect(fit.clipped).toBe(4);
	});

	it('sums mixed 1-line and 2-line rowHeights accurately and accounts for unclipped Shelf height on trailing blocks', () => {
		const rowHeights = [40, 56, 56, 40];
		// Exact heights with rowGap=2:
		// 1 row = 40, 2 rows = 98, 3 rows = 156, 4 rows = 198.
		// With room = 155, row 3 (total 156) would slice -> cleanly trims to 2 rows.
		const tight = fitCardBlocks(
			[
				{
					columns: [
						[
							{
								id: 'shelf',
								height: 198,
								flex: { itemCount: 4, rowHeight: 40, rowHeights, rowGap: 2, perRow: 1 }
							}
						]
					]
				}
			],
			155
		);
		expect(tight.hidden.size).toBe(0);
		expect(tight.shelfLimits.get('shelf')).toBe(2);
		expect(tight.clipped).toBe(2);

		// With room = 156, all 3 rows fit cleanly (zero clipping of wrapped rows).
		const exactThree = fitCardBlocks(
			[
				{
					columns: [
						[
							{
								id: 'shelf',
								height: 198,
								flex: { itemCount: 4, rowHeight: 40, rowHeights, rowGap: 2, perRow: 1 }
							}
						]
					]
				}
			],
			156
		);
		expect(exactThree.hidden.size).toBe(0);
		expect(exactThree.shelfLimits.get('shelf')).toBe(3);
		expect(exactThree.clipped).toBe(1);

		// Unclipped Shelf uses max(summedHeight, measured block.height) so trailing blocks see real height.
		// Summed height = 198, actual block.height = 204; room = 225 -> remaining = 225 - 204 - 8 = 13 < 20.
		const trailing = fitCardBlocks(
			[
				{
					columns: [
						[
							{
								id: 'shelf',
								height: 204,
								flex: { itemCount: 4, rowHeight: 40, rowHeights, rowGap: 2, perRow: 1 }
							},
							{ id: 'tail', height: 20 }
						]
					]
				}
			],
			225
		);
		expect(trailing.shelfLimits.has('shelf')).toBe(false);
		expect(trailing.clipped).toBe(0);
		expect([...trailing.hidden]).toEqual(['tail']);
	});
});

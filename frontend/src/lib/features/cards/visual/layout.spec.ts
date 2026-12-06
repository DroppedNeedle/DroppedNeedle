import { describe, expect, it } from 'vitest';
import type { VisualCardDefinition } from './document';
import {
	BAND_GAP,
	BLOCK_GAP,
	hiddenLine,
	layOut,
	oversetBlocks,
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
});

describe('overset', () => {
	const band = (...columns: [string, number][][]): MeasuredBand => ({
		columns: columns.map((column) => column.map(([id, height]) => ({ id, height })))
	});

	it('hides nothing when every column fits', () => {
		expect(
			oversetBlocks(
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
			).size
		).toBe(0);
	});

	it('drops whole blocks from the end of each column, each column on its own', () => {
		const hidden = oversetBlocks(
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
		);
		expect([...hidden].sort()).toEqual(['c', 'e']);
	});

	it('never shows a block below one that did not fit', () => {
		const hidden = oversetBlocks(
			[
				band([
					['a', 30],
					['tall', 200],
					['small', 10]
				])
			],
			100
		);
		expect([...hidden].sort()).toEqual(['small', 'tall']);
	});

	it('gives later bands what the earlier ones leave, and hides every band after a cut', () => {
		const fits = oversetBlocks([band([['a', 50]]), band([['b', 30]])], 50 + BAND_GAP + 30);
		expect(fits.size).toBe(0);
		const cut = oversetBlocks(
			[
				band([
					['a', 50],
					['b', 80]
				]),
				band([['c', 10]]),
				band([['d', 10]])
			],
			100
		);
		expect([...cut].sort()).toEqual(['b', 'c', 'd']);
	});

	it('counts an empty band only by its floor', () => {
		const hidden = oversetBlocks(
			[{ min: 44, columns: [[]] }, band([['a', 50]])],
			44 + BAND_GAP + 40
		);
		expect([...hidden]).toEqual(['a']);
	});

	it('says how many were hidden and where', () => {
		expect(hiddenLine(1, 'quarter')).toBe('1 block hidden at 1/4');
		expect(hiddenLine(2, 'three_quarter')).toBe('2 blocks hidden at 3/4');
		expect(hiddenLine(3, 'phone')).toBe('3 blocks hidden on a phone');
	});
});

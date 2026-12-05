import { describe, expect, it } from 'vitest';

import {
	applyDrop,
	autoScrollStep,
	canResize,
	computeResizeSnap,
	findDropTarget,
	insertRow,
	placeCell,
	reduceKeyboard,
	reduceSlips,
	resizeOptions,
	resizeTo,
	stepTilt,
	tiltTarget,
	type DropGeometry
} from './boardEngine';
import {
	coversAcross,
	packBoard,
	perRowFor,
	placeGrid,
	resolveLook,
	type BoardItemMeta,
	type BoardWidth
} from './layout';

const ALL: BoardWidth[] = ['quarter', 'half', 'three_quarter', 'full'];

function widget(
	id: string,
	width: BoardWidth,
	place: [number, number] | null = null,
	more: Partial<BoardItemMeta> = {}
): BoardItemMeta {
	return {
		id,
		title: id,
		width,
		rows: 1,
		allowedWidths: ALL,
		minRows: 1,
		maxRows: 3,
		available: true,
		...(place ? { col: place[0], row: place[1] } : {}),
		...more
	};
}

/** Each widget as [id, col, row]. */
const cells = (items: readonly BoardItemMeta[]) =>
	items.map((item) => [item.id, item.col, item.row]);

/** Each packed widget as [id, col, span, displayRow]. */
const packedCells = (packed: ReturnType<typeof packBoard>) =>
	packed.map((p) => [p.item.id, p.col, p.span, p.displayRow]);

describe('placing on the desktop grid', () => {
	it('flows unplaced widgets in list order without stretching any to fill a row', () => {
		const packed = packBoard(
			[
				widget('music', 'three_quarter'),
				widget('import', 'quarter'),
				widget('wide', 'full'),
				widget('a', 'half'),
				widget('b', 'half')
			],
			'desktop',
			false
		);
		expect(packedCells(packed)).toEqual([
			['music', 0, 3, 0],
			['import', 3, 1, 0],
			['wide', 0, 4, 1],
			['a', 0, 2, 2],
			['b', 2, 2, 2]
		]);
		expect(packed.map((p) => p.look)).toEqual(['wide', 'narrow', 'full', 'medium', 'medium']);
	});

	it('keeps each placed widget in its cell with its gaps, and closes a row with nothing to show only in view mode', () => {
		const items = [
			widget('right', 'quarter', [3, 0]),
			widget('idle', 'full', [0, 1], { available: false }),
			widget('middle', 'half', [1, 2])
		];
		expect(packedCells(packBoard(items, 'desktop', false))).toEqual([
			['right', 3, 1, 0],
			['middle', 1, 2, 1]
		]);
		expect(packedCells(packBoard(items, 'desktop', true))).toEqual([
			['right', 3, 1, 0],
			['idle', 0, 4, 1],
			['middle', 1, 2, 2]
		]);
	});

	it('in view mode runs a widget into tracks held only by widgets that cannot show, never into a free track', () => {
		const items = [
			widget('music', 'three_quarter', [0, 0]),
			widget('import', 'quarter', [3, 0], { available: false }),
			widget('idle', 'half', [0, 1], { available: false }),
			widget('shelf', 'half', [2, 1]),
			widget('alone', 'quarter', [0, 2]),
			widget('capped', 'quarter', [0, 3], { allowedWidths: ['quarter', 'half'] }),
			widget('gone', 'three_quarter', [1, 3], { available: false })
		];
		const packed = packBoard(items, 'desktop', false);
		expect(packedCells(packed)).toEqual([
			['music', 0, 4, 0],
			['shelf', 2, 2, 1],
			['alone', 0, 1, 2],
			['capped', 0, 2, 3]
		]);
		expect(packed[0].look).toBe('full');
		expect(packedCells(packBoard(items, 'desktop', true)).slice(0, 2)).toEqual([
			['music', 0, 3, 0],
			['import', 3, 1, 0]
		]);
	});

	it('flows a widget whose stored cell another holds into the first free cell after the one before it', () => {
		expect(cells(placeGrid([widget('a', 'half', [0, 0]), widget('b', 'half', [1, 0])]))).toEqual([
			['a', 0, 0],
			['b', 2, 0]
		]);
	});

	it('reads the rows left to right on a tablet, a right-hand widget keeping to the right track', () => {
		const items = [
			widget('music', 'three_quarter', [0, 0]),
			widget('import', 'quarter', [3, 0]),
			widget('q', 'quarter', [3, 1]),
			widget('h', 'half', [0, 2]),
			widget('h2', 'half', [2, 2])
		];
		expect(packedCells(packBoard(items, 'tablet', false))).toEqual([
			['music', 0, 2, 0],
			['import', 0, 1, 1],
			['q', 1, 1, 2],
			['h', 0, 1, 3],
			['h2', 1, 1, 3]
		]);
	});

	it('pairs quarters side by side on one desktop row on a phone, and runs the rest full width', () => {
		const packed = packBoard(
			[
				widget('a', 'quarter', [0, 0]),
				widget('b', 'quarter', [1, 0]),
				widget('c', 'quarter', [3, 1]),
				widget('d', 'half', [0, 2])
			],
			'phone',
			false
		);
		expect(packedCells(packed)).toEqual([
			['a', 0, 1, 0],
			['b', 1, 1, 0],
			['c', 0, 2, 1],
			['d', 0, 2, 2]
		]);
		expect(packed.map((p) => p.look)).toEqual(['narrow', 'narrow', 'medium', 'medium']);
	});
});

describe('looks and covers per row', () => {
	it('maps desktop spans to the four looks and never gives a full-width phone widget the narrow look', () => {
		expect([1, 2, 3, 4].map((span) => resolveLook(span, 'desktop', false))).toEqual([
			'narrow',
			'medium',
			'wide',
			'full'
		]);
		expect(resolveLook(1, 'tablet', false)).toBe('medium');
		expect(resolveLook(2, 'tablet', false)).toBe('full');
		expect(resolveLook(2, 'phone', false)).toBe('medium');
		expect(resolveLook(1, 'phone', true)).toBe('narrow');
	});

	it('fits one cover per 8.5rem, three to seven across, shared out by the tracks a widget spans', () => {
		expect(coversAcross(1100, 16)).toBe(7);
		expect(coversAcross(358, 16)).toBe(3);
		expect(coversAcross(0, 16)).toBe(3);
		expect(perRowFor(7, 4, 4)).toBe(7);
		expect(perRowFor(7, 2, 4)).toBe(4);
		expect(perRowFor(3, 2, 2)).toBe(3);
	});
});

describe('moving widgets', () => {
	it('drops into free tracks with every other widget staying put', () => {
		const items = [
			widget('x', 'full', [0, 0]),
			widget('h', 'half', [0, 1]),
			widget('q', 'quarter', [0, 2])
		];
		expect(cells(placeCell(items, 'q', 1, 2))).toEqual([
			['x', 0, 0],
			['h', 0, 1],
			['q', 2, 1]
		]);
	});

	it('moves only what a dropped widget covers down, and what those then cover', () => {
		const items = [
			widget('a', 'half', [0, 0]),
			widget('b', 'half', [2, 0]),
			widget('c', 'full', [0, 1]),
			widget('d', 'quarter', [0, 2]),
			widget('e', 'quarter', [3, 2]),
			widget('m', 'quarter', [3, 3])
		];
		expect(cells(placeCell(items, 'm', 0, 1))).toEqual([
			['m', 1, 0],
			['b', 2, 0],
			['a', 0, 1],
			['c', 0, 2],
			['d', 0, 3],
			['e', 3, 3]
		]);
	});

	it('puts a full-width widget on a new row between two others and closes the row it left', () => {
		const items = ['x', 'y', 'z', 'w'].map((id, row) => widget(id, 'full', [0, row]));
		expect(cells(insertRow(items, 'y', 3, 0))).toEqual([
			['x', 0, 0],
			['z', 0, 1],
			['y', 0, 2],
			['w', 0, 3]
		]);
	});

	it('takes a narrow widget off a shared row onto a new one, its row-mate staying where it was', () => {
		const items = [
			widget('a', 'half', [0, 0]),
			widget('b', 'half', [2, 0]),
			widget('c', 'full', [0, 1])
		];
		expect(cells(insertRow(items, 'b', 1, 1))).toEqual([
			['a', 0, 0],
			['b', 1, 1],
			['c', 0, 2]
		]);
	});

	it('moves nothing when a widget narrows, and steps a widening one left, moving down only what it covers', () => {
		const stacked = [widget('a', 'full', [0, 0]), widget('b', 'full', [0, 1])];
		expect(cells(resizeTo(stacked, 'a', 'quarter', 1))).toEqual(cells(stacked));

		const row = [widget('b', 'quarter', [1, 0]), widget('a', 'quarter', [3, 0])];
		expect(cells(resizeTo(row, 'a', 'half', 1))).toEqual([
			['b', 1, 0],
			['a', 2, 0]
		]);
		expect(cells(resizeTo(row, 'a', 'full', 1))).toEqual([
			['a', 0, 0],
			['b', 1, 1]
		]);
	});
});

describe('carrying a widget', () => {
	// three rows, 44px apart; tracks 250px with 28px gaps
	const geometry: DropGeometry = {
		rows: [
			{ row: 0, top: 0, bottom: 200 },
			{ row: 1, top: 244, bottom: 544 },
			{ row: 2, top: 588, bottom: 700 }
		],
		trackPx: 250,
		gapPx: 28
	};

	it('always puts a full-width widget between rows, by which half of a row the pointer is over', () => {
		const items = ['x', 'y', 'z'].map((id, row) => widget(id, 'full', [0, row]));
		const at = (y: number) => findDropTarget(geometry, items, 'z', 500, y);
		expect(at(-30)).toEqual({ kind: 'insert-row', beforeRow: 0, col: 0 });
		expect(at(80)).toEqual({ kind: 'insert-row', beforeRow: 0, col: 0 });
		expect(at(150)).toEqual({ kind: 'insert-row', beforeRow: 1, col: 0 });
		expect(at(222)).toEqual({ kind: 'insert-row', beforeRow: 1, col: 0 });
		expect(at(300)).toEqual({ kind: 'insert-row', beforeRow: 1, col: 0 });
		expect(at(400)).toBeNull();
		expect(at(690)).toBeNull();
		expect(cells(applyDrop(items, 'z', { kind: 'insert-row', beforeRow: 1, col: 0 }))).toEqual([
			['x', 0, 0],
			['z', 0, 1],
			['y', 0, 2]
		]);
	});

	it('puts a narrow widget between rows near a row’s edge and into the tracks under the pointer elsewhere', () => {
		const items = [
			widget('x', 'full', [0, 0]),
			widget('h', 'half', [0, 1]),
			widget('q', 'quarter', [0, 2])
		];
		const at = (x: number, y: number) => findDropTarget(geometry, items, 'q', x, y);
		expect(at(600, 10)).toEqual({ kind: 'insert-row', beforeRow: 0, col: 2 });
		expect(at(600, 100)).toEqual({ kind: 'cell', row: 0, col: 2 });
		expect(at(600, 190)).toEqual({ kind: 'insert-row', beforeRow: 1, col: 2 });
		expect(at(600, 400)).toEqual({ kind: 'cell', row: 1, col: 2 });
		expect(at(10, 650)).toBeNull();
		expect(at(10, 800)).toBeNull();
		expect(at(900, 800)).toEqual({ kind: 'insert-row', beforeRow: 3, col: 3 });
	});

	it('drops a widget of any width straight into an empty row', () => {
		const items = [widget('x', 'full', [0, 0]), widget('z', 'full', [0, 2])];
		const open: DropGeometry = {
			rows: [
				{ row: 0, top: 0, bottom: 200 },
				{ row: 1, top: 244, bottom: 308 },
				{ row: 2, top: 352, bottom: 452 }
			],
			trackPx: 250,
			gapPx: 28
		};
		expect(findDropTarget(open, items, 'z', 500, 276)).toEqual({ kind: 'cell', row: 1, col: 0 });
		expect(findDropTarget(open, items, 'z', 500, 250)).toEqual({
			kind: 'insert-row',
			beforeRow: 1,
			col: 0
		});
	});

	it('leans with the pointer’s speed, rests at -0.6deg, stops at 2.5deg, and stays level under reduced motion', () => {
		expect(tiltTarget(0, false)).toBeCloseTo(-0.6);
		expect(tiltTarget(5, false)).toBe(2.5);
		expect(tiltTarget(-5, false)).toBe(-2.5);
		expect(tiltTarget(5, true)).toBe(0);
		expect(stepTilt(0, 0, false)).toBeCloseTo(-0.108);
		expect(stepTilt(2, 5, true)).toBe(0);
	});

	it('scrolls up to 20px a frame within 88px of the view’s edges', () => {
		expect(autoScrollStep(400, 0, 800)).toBe(0);
		expect(autoScrollStep(0, 0, 800)).toBe(-20);
		expect(autoScrollStep(756, 0, 800)).toBe(10);
		expect(autoScrollStep(900, 0, 800)).toBe(20);
	});
});

describe('pulling the resize corner', () => {
	const genre = widget('genre', 'half', null, { allowedWidths: ['quarter', 'half'], rows: 2 });
	const options = resizeOptions(genre, 'desktop', 1072, 28);
	const base = {
		width: 'half' as const,
		options,
		startWidthPx: options[1].px,
		startHeightPx: 400,
		rows: 2,
		minRows: 1,
		maxRows: 3,
		rowStepPx: 200,
		reduced: false
	};

	it('snaps to the nearest allowed width and row count', () => {
		expect(options.map((o) => [o.width, o.px])).toEqual([
			['quarter', 247],
			['half', 522]
		]);
		expect(computeResizeSnap({ ...base, dx: -200, dy: 180 })).toMatchObject({
			width: 'quarter',
			rows: 3,
			hitMin: false,
			hitMax: false
		});
	});

	it('gives a fifth of a pull past the widest width, at most 12px, and says MAX', () => {
		const slight = computeResizeSnap({ ...base, dx: 20, dy: 0 });
		expect(slight).toMatchObject({ width: 'half', overflowPx: 4, hitMax: false });
		const far = computeResizeSnap({ ...base, dx: 300, dy: 0 });
		expect(far).toMatchObject({ width: 'half', overflowPx: 12, ghostWidthPx: 534, hitMax: true });
		const still = computeResizeSnap({ ...base, dx: 300, dy: 0, reduced: true });
		expect(still).toMatchObject({ overflowPx: 0, ghostWidthPx: 522, hitMax: true });
	});

	it('keeps rows between the widget’s limits and says MIN past the fewest', () => {
		const snap = computeResizeSnap({ ...base, dx: 0, dy: -380 });
		expect(snap).toMatchObject({ rows: 1, hitMin: true, ghostHeightPx: 188 });
	});

	it('with one width to choose, moves only the rows and reports no sideways limit', () => {
		const one = [options[1]];
		const snap = computeResizeSnap({ ...base, options: one, dx: -400, dy: 0 });
		expect(snap).toMatchObject({ width: 'half', hitMin: false, hitMax: false, overflowPx: 0 });
		expect(computeResizeSnap({ ...base, options: [], dx: 90, dy: 0 }).width).toBe('half');
	});

	it('on a tablet stands the wider width in for a shared track, and has no corner without a choice', () => {
		const full = widget('popular', 'full');
		expect(resizeOptions(full, 'tablet', 900, 24).map((o) => o.width)).toEqual(['half', 'full']);
		const quarter = widget('import', 'quarter');
		expect(resizeOptions(quarter, 'tablet', 900, 24).map((o) => o.width)).toEqual([
			'quarter',
			'full'
		]);
		const card = widget('import', 'quarter', null, {
			allowedWidths: ['quarter', 'half'],
			maxRows: 1
		});
		expect(canResize(card, 'tablet')).toBe(false);
		expect(canResize(card, 'desktop')).toBe(true);
	});
});

describe('the keyboard', () => {
	const items = placeGrid([
		widget('Your Music', 'three_quarter', null, { maxRows: 1 }),
		widget('Drop to import', 'quarter', null, { allowedWidths: ['quarter', 'half'], maxRows: 1 }),
		widget('Popular Now', 'full'),
		widget('Recently Added', 'full')
	]);

	it('picks up, moves by rows and columns, resizes and drops with one sentence each', () => {
		let state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Popular Now' });
		expect(state.announcement).toBe('Popular Now picked up. Row 2, column 1.');

		state = reduceKeyboard(state, { type: 'move', dx: 0, dy: -1 });
		expect(state.announcement).toBe('Row 1, column 1.');
		expect(cells(state.items)).toEqual([
			['Popular Now', 0, 0],
			['Your Music', 0, 1],
			['Drop to import', 3, 1],
			['Recently Added', 0, 2]
		]);

		state = reduceKeyboard(state, { type: 'resizeWidth', delta: -1 });
		expect(state.announcement).toBe('Three-quarter width, 1 row.');
		state = reduceKeyboard(state, { type: 'resizeRows', delta: 1 });
		expect(state.announcement).toBe('Three-quarter width, 2 rows.');
		state = reduceKeyboard(state, { type: 'move', dx: 1, dy: 0 });
		expect(state.announcement).toBe('Row 1, column 2.');
		expect(reduceKeyboard(state, { type: 'move', dx: 1, dy: 0 }).announcement).toBe(
			'Already at the right edge.'
		);

		state = reduceKeyboard(state, { type: 'drop' });
		expect(state).toMatchObject({
			carried: null,
			committed: true,
			announcement: 'Popular Now dropped at row 1, column 2.'
		});
		expect(state.items[0]).toMatchObject({ width: 'three_quarter', rows: 2, col: 1, row: 0 });
	});

	it('swaps places with the widget beside it, keeping the row', () => {
		let state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Drop to import' });
		state = reduceKeyboard(state, { type: 'move', dx: -1, dy: 0 });
		expect(cells(state.items).slice(0, 2)).toEqual([
			['Drop to import', 0, 0],
			['Your Music', 1, 0]
		]);
	});

	it('puts a cancelled widget back where and how it was', () => {
		let state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Popular Now' });
		state = reduceKeyboard(state, { type: 'moveEdge', edge: 'start' });
		state = reduceKeyboard(state, { type: 'resizeWidth', delta: -1 });
		state = reduceKeyboard(state, { type: 'cancel' });
		expect(state.items).toBe(items);
		expect(state.announcement).toBe('Move cancelled. Popular Now is back at row 2, column 1.');
		expect(state.committed).toBe(false);
	});

	it('says where a widget cannot go, and widening moves down only what it now covers', () => {
		let state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Your Music' });
		expect(reduceKeyboard(state, { type: 'move', dx: -1, dy: 0 }).announcement).toBe(
			'Already at the left edge.'
		);
		expect(reduceKeyboard(state, { type: 'resizeRows', delta: 1 }).announcement).toBe(
			'This one has one row.'
		);
		state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Recently Added' });
		expect(reduceKeyboard(state, { type: 'move', dx: 0, dy: 1 }).announcement).toBe(
			'Already at the bottom.'
		);
		state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Drop to import' });
		expect(reduceKeyboard(state, { type: 'resizeWidth', delta: -1 }).announcement).toBe(
			'Already as narrow as it goes.'
		);
		const wider = reduceKeyboard(state, { type: 'resizeWidth', delta: 1 });
		expect(wider.announcement).toBe('Half width.');
		expect(cells(wider.items)).toEqual([
			['Drop to import', 2, 0],
			['Your Music', 0, 1],
			['Popular Now', 0, 2],
			['Recently Added', 0, 3]
		]);
		expect(reduceKeyboard(state, { type: 'drop' }).committed).toBe(false);
	});
});

describe('phone slips', () => {
	const items = placeGrid([
		widget('a', 'full'),
		widget('b', 'quarter', null, { allowedWidths: ['quarter', 'half'] }),
		widget('c', 'full')
	]);

	it('moves a slip up and down one place, and not past the ends', () => {
		const up = reduceSlips(items, { type: 'moveUp', id: 'b' });
		expect(cells(up.items)).toEqual([
			['b', 0, 0],
			['a', 0, 1],
			['c', 0, 2]
		]);
		expect(up.announcement).toBe('b moved to 1 of 3.');
		expect(reduceSlips(items, { type: 'moveDown', id: 'c' })).toMatchObject({
			changed: false,
			announcement: 'Already last.'
		});
	});

	it('sets only an allowed width and a row count within the limits', () => {
		expect(reduceSlips(items, { type: 'setWidth', id: 'b', width: 'full' }).changed).toBe(false);
		expect(reduceSlips(items, { type: 'setWidth', id: 'b', width: 'half' }).items[1].width).toBe(
			'half'
		);
		expect(reduceSlips(items, { type: 'setRows', id: 'a', rows: 4 }).changed).toBe(false);
		expect(reduceSlips(items, { type: 'setRows', id: 'a', rows: 3 }).announcement).toBe(
			'a: 3 rows.'
		);
	});

	it('hides a slip and hands focus to the next one, or the one before the last', () => {
		const middle = reduceSlips(items, { type: 'hide', id: 'b' });
		expect(middle.items.map((i) => i.id)).toEqual(['a', 'c']);
		expect(middle.hidden).toEqual({ item: items[1], index: 1 });
		expect(middle.focusId).toBe('c');
		expect(reduceSlips(items, { type: 'hide', id: 'c' }).focusId).toBe('b');
	});
});

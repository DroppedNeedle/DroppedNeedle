import { describe, expect, it } from 'vitest';

import {
	autoScrollStep,
	canResize,
	closeGate,
	computeResizeSnap,
	findInsertIndex,
	mayRetarget,
	openGate,
	reduceKeyboard,
	reduceSlips,
	resizeOptions,
	stepTilt,
	tiltTarget,
	type SlotBox
} from './boardEngine';
import {
	coversAcross,
	packBoard,
	perRowFor,
	resolveLook,
	type BoardItemMeta,
	type BoardWidth
} from './layout';

const ALL: BoardWidth[] = ['quarter', 'half', 'three_quarter', 'full'];

function widget(id: string, width: BoardWidth, more: Partial<BoardItemMeta> = {}): BoardItemMeta {
	return {
		id,
		title: id,
		width,
		rows: 1,
		allowedWidths: ALL,
		minRows: 1,
		maxRows: 3,
		available: true,
		...more
	};
}

const spans = (packed: ReturnType<typeof packBoard>) =>
	packed.map((p) => [p.item.id, p.effectiveSpan, p.row]);

describe('packing', () => {
	it('places widgets in list order on four desktop tracks and never reorders for fit', () => {
		const packed = packBoard(
			[
				widget('music', 'three_quarter'),
				widget('import', 'quarter'),
				widget('a', 'half'),
				widget('wide', 'full'),
				widget('b', 'half')
			],
			'desktop',
			false
		);
		expect(spans(packed)).toEqual([
			['music', 3, 0],
			['import', 1, 0],
			['a', 4, 1],
			['wide', 4, 2],
			['b', 4, 3]
		]);
	});

	it('lets a short row’s last widget fill only as far as its widest allowed width, keeping its stored width', () => {
		const [lone] = packBoard([widget('half', 'half')], 'desktop', false);
		expect(lone).toMatchObject({ span: 2, effectiveSpan: 4, fillsRow: true, look: 'full' });
		expect(lone.item.width).toBe('half');

		const [capped] = packBoard(
			[widget('genre', 'half', { allowedWidths: ['quarter', 'half'] })],
			'desktop',
			false
		);
		expect(capped).toMatchObject({ effectiveSpan: 2, fillsRow: false, look: 'medium' });
	});

	it('leaves a widget that cannot show out before packing in view mode, and keeps its slot while arranging', () => {
		const items = [
			widget('music', 'three_quarter'),
			widget('import', 'quarter', { available: false }),
			widget('popular', 'full')
		];
		const view = packBoard(items, 'desktop', false);
		expect(spans(view)).toEqual([
			['music', 4, 0],
			['popular', 4, 1]
		]);
		expect(view[0].fillsRow).toBe(true);

		const arranging = packBoard(items, 'desktop', true);
		expect(spans(arranging)).toEqual([
			['music', 3, 0],
			['import', 1, 0],
			['popular', 4, 1]
		]);
	});

	it('pairs consecutive quarters 2-up on a phone and runs a lone quarter the full width', () => {
		const packed = packBoard(
			[
				widget('q1', 'quarter'),
				widget('q2', 'quarter'),
				widget('q3', 'quarter'),
				widget('half', 'half', { allowedWidths: ['quarter', 'half'] })
			],
			'phone',
			false
		);
		expect(packed.map((p) => [p.item.id, p.effectiveSpan, p.paired, p.look])).toEqual([
			['q1', 1, true, 'narrow'],
			['q2', 1, true, 'narrow'],
			['q3', 2, false, 'medium'],
			['half', 2, false, 'medium']
		]);
		expect(packed[2].fillsRow).toBe(true);
	});

	it('gives quarters and halves one of two tablet tracks', () => {
		const packed = packBoard(
			[widget('q', 'quarter'), widget('h', 'half'), widget('t', 'three_quarter')],
			'tablet',
			false
		);
		expect(packed.map((p) => [p.item.id, p.effectiveSpan, p.look])).toEqual([
			['q', 1, 'medium'],
			['h', 1, 'medium'],
			['t', 2, 'full']
		]);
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

describe('carrying a widget', () => {
	// Two halves on the first row, a full one under them.
	const slots: SlotBox[] = [
		{ left: 0, top: 0, width: 400, height: 200, fullRow: false },
		{ left: 428, top: 0, width: 400, height: 200, fullRow: false },
		{ left: 0, top: 232, width: 828, height: 300, fullRow: true }
	];

	it('takes a new place only once the pointer crosses a slot’s midpoint', () => {
		expect(findInsertIndex(slots, 500, 100, 0)).toBeNull();
		expect(findInsertIndex(slots, 700, 100, 0)).toBe(1);
		expect(findInsertIndex(slots, 100, 100, 0)).toBeNull();
		expect(findInsertIndex(slots, 100, 100, 2)).toBe(0);
	});

	it('reads a full-row slot’s vertical midpoint, and goes first above the board and last below it', () => {
		expect(findInsertIndex(slots, 600, 300, 0)).toBe(1);
		expect(findInsertIndex(slots, 600, 450, 0)).toBe(2);
		expect(findInsertIndex(slots, 414, 100, 0)).toBeNull();
		expect(findInsertIndex(slots, 600, -40, 2)).toBe(0);
		expect(findInsertIndex(slots, 600, 900, 0)).toBe(2);
	});

	it('holds the next target back for 140ms and until the pointer moves 6px', () => {
		expect(mayRetarget(openGate(), 0, 0, 0)).toBe(true);
		const gate = closeGate(100, 100, 1000);
		expect(mayRetarget(gate, 140, 100, 1100)).toBe(false);
		expect(mayRetarget(gate, 103, 103, 1200)).toBe(false);
		expect(mayRetarget(gate, 110, 100, 1200)).toBe(true);
	});

	it('leans with the pointer’s speed, rests at -0.6deg, stops at 2.5deg, and stays level under reduced motion', () => {
		expect(tiltTarget(0, false)).toBeCloseTo(-0.6);
		expect(tiltTarget(5, false)).toBe(2.5);
		expect(tiltTarget(-5, false)).toBe(-2.5);
		expect(tiltTarget(5, true)).toBe(0);
		expect(stepTilt(0, 0, false)).toBeCloseTo(-0.108);
		expect(stepTilt(2, 5, true)).toBe(0);
	});

	it('scrolls up to 16px a frame within 64px of the view’s edges', () => {
		expect(autoScrollStep(400, 0, 800)).toBe(0);
		expect(autoScrollStep(0, 0, 800)).toBe(-16);
		expect(autoScrollStep(768, 0, 800)).toBe(8);
		expect(autoScrollStep(900, 0, 800)).toBe(16);
	});
});

describe('pulling the resize corner', () => {
	const genre = widget('genre', 'half', { allowedWidths: ['quarter', 'half'], rows: 2 });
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
		const card = widget('import', 'quarter', { allowedWidths: ['quarter', 'half'], maxRows: 1 });
		expect(canResize(card, 'tablet')).toBe(false);
		expect(canResize(card, 'desktop')).toBe(true);
	});
});

describe('the keyboard', () => {
	const items = [
		widget('Your Music', 'three_quarter', { maxRows: 1 }),
		widget('Drop to import', 'quarter', { allowedWidths: ['quarter', 'half'], maxRows: 1 }),
		widget('Popular Now', 'full'),
		widget('Recently Added', 'full')
	];

	it('picks up, moves, resizes and drops with one sentence each', () => {
		let state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Popular Now' });
		expect(state.announcement).toBe('Popular Now picked up. 3 of 4.');

		state = reduceKeyboard(state, { type: 'move', delta: -1 });
		expect(state.announcement).toBe('Moved to 2 of 4.');
		expect(state.items.map((i) => i.id)).toEqual([
			'Your Music',
			'Popular Now',
			'Drop to import',
			'Recently Added'
		]);

		state = reduceKeyboard(state, { type: 'resizeWidth', delta: -1 });
		expect(state.announcement).toBe('Three-quarter width, 1 row.');
		state = reduceKeyboard(state, { type: 'resizeRows', delta: 1 });
		expect(state.announcement).toBe('Three-quarter width, 2 rows.');

		state = reduceKeyboard(state, { type: 'drop' });
		expect(state).toMatchObject({
			carried: null,
			committed: true,
			announcement: 'Popular Now dropped at 2 of 4.'
		});
		expect(state.items[1]).toMatchObject({ width: 'three_quarter', rows: 2 });
	});

	it('puts a cancelled widget back where and how it was', () => {
		let state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Popular Now' });
		state = reduceKeyboard(state, { type: 'moveEdge', edge: 'start' });
		state = reduceKeyboard(state, { type: 'resizeWidth', delta: -1 });
		state = reduceKeyboard(state, { type: 'cancel' });
		expect(state.items).toBe(items);
		expect(state.announcement).toBe('Move cancelled. Popular Now is back at 3 of 4.');
		expect(state.committed).toBe(false);
	});

	it('says where a widget cannot go instead of moving it', () => {
		let state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Your Music' });
		expect(reduceKeyboard(state, { type: 'move', delta: -1 }).announcement).toBe('Already first.');
		expect(reduceKeyboard(state, { type: 'resizeRows', delta: 1 }).announcement).toBe(
			'This one has one row.'
		);
		state = reduceKeyboard({ items, carried: null }, { type: 'grab', id: 'Drop to import' });
		expect(reduceKeyboard(state, { type: 'resizeWidth', delta: 1 }).announcement).toBe(
			'Half width.'
		);
		expect(reduceKeyboard(state, { type: 'resizeWidth', delta: -1 }).announcement).toBe(
			'Already as narrow as it goes.'
		);
		expect(reduceKeyboard(state, { type: 'drop' }).committed).toBe(false);
	});
});

describe('phone slips', () => {
	const items = [
		widget('a', 'full'),
		widget('b', 'quarter', { allowedWidths: ['quarter', 'half'] }),
		widget('c', 'full')
	];

	it('moves a slip up and down one place, and not past the ends', () => {
		const up = reduceSlips(items, { type: 'moveUp', id: 'b' });
		expect(up.items.map((i) => i.id)).toEqual(['b', 'a', 'c']);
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

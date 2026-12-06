import { page, userEvent } from 'vitest/browser';
import { afterAll, beforeAll, describe, expect, it, onTestFinished, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import '../../app.css';
import boardCss from './board/board.css?raw';
import editorCss from './board/board-editor.css?raw';
import ArrangeBar from './ArrangeBar.svelte';
import BoardTestHarness from './BoardTestHarness.svelte';
import type { BoardItemMeta, BoardWidth } from './board/layout';

const ALL: BoardWidth[] = ['quarter', 'half', 'three_quarter', 'full'];

function widget(id: string, title: string, more: Partial<BoardItemMeta>): BoardItemMeta {
	return {
		id,
		title,
		width: 'full',
		rows: 1,
		allowedWidths: ALL,
		minRows: 1,
		maxRows: 3,
		available: true,
		...more
	};
}

const HOME = [
	widget('music', 'Your Music', { width: 'three_quarter', maxRows: 1 }),
	widget('import', 'Drop to import', {
		width: 'quarter',
		allowedWidths: ['quarter', 'half'],
		maxRows: 1,
		available: false,
		unavailableReason: 'Needs a ListenBrainz link'
	}),
	widget('popular', 'Popular Now', {})
];

// The browser project only styles app.css, so the board's own sheets go in by hand.
let sheet: HTMLStyleElement;
beforeAll(() => {
	sheet = document.createElement('style');
	sheet.textContent = boardCss + editorCss;
	document.head.append(sheet);
});
afterAll(() => sheet.remove());

async function desktop() {
	await page.viewport(1440, 900);
	onTestFinished(() => page.viewport(414, 896));
}

const status = () => page.getByRole('status');
const tape = (name: RegExp) => page.getByRole('button', { name });

const nextFrame = () => new Promise((done) => requestAnimationFrame(done));

// A mouse pointer, sent straight to the handle that holds its capture.
function pointer(target: Element, type: string, x: number, y: number) {
	target.dispatchEvent(
		new PointerEvent(type, {
			pointerId: 1,
			pointerType: 'mouse',
			button: 0,
			buttons: type === 'pointerup' ? 0 : 1,
			clientX: x,
			clientY: y,
			bubbles: true,
			cancelable: true
		})
	);
}

async function pull(target: Element, from: { x: number; y: number }, by: { x: number; y: number }) {
	pointer(target, 'pointerdown', from.x, from.y);
	for (let step = 1; step <= 12; step += 1) {
		pointer(target, 'pointermove', from.x + (by.x * step) / 12, from.y + (by.y * step) / 12);
		await nextFrame();
	}
}

const slotOf = (id: string) =>
	page.getByTestId(`widget-${id}`).element().closest('.dn-widget-slot') as HTMLElement;

describe('Board', () => {
	it('draws only the widgets that can show in view mode, unboxed, each body a named container', async () => {
		await desktop();
		await render(BoardTestHarness, { items: HOME });

		// the drop zone cannot show, so Your Music runs into its quarter
		const music = page.getByTestId('widget-music');
		await expect.element(music).toHaveAttribute('data-look', 'full');
		await expect.element(music).toHaveAttribute('data-per-row', '7');
		await expect.element(page.getByTestId('widget-import')).not.toBeInTheDocument();
		await expect.element(page.getByRole('list', { name: 'Home widgets' })).not.toBeInTheDocument();

		const body = music.element().parentElement as HTMLElement;
		const slot = body.parentElement as HTMLElement;
		expect(getComputedStyle(body).containerType).toBe('inline-size');
		expect(getComputedStyle(body).containerName).toBe('widget');
		expect(getComputedStyle(slot).containerType).toBe('normal');
		expect(getComputedStyle(slot).borderTopWidth).toBe('0px');
		expect(slot.style.gridColumn).toBe('1 / span 4');
		expect(slot.style.gridRow).toBe('1');
	});

	it('keeps a free track beside a widget free, stretching nothing', async () => {
		await desktop();
		await render(BoardTestHarness, {
			items: [
				widget('music', 'Your Music', { width: 'three_quarter', maxRows: 1, col: 0, row: 0 }),
				widget('popular', 'Popular Now', { col: 0, row: 1 })
			]
		});

		const music = page.getByTestId('widget-music');
		await expect.element(music).toHaveAttribute('data-look', 'wide');
		await expect.element(music).toHaveAttribute('data-per-row', '5');
		expect((music.element().closest('.dn-widget-slot') as HTMLElement).style.gridColumn).toBe(
			'1 / span 3'
		);
	});

	it('loads the editor when arranging, keeps a hidden-in-view widget’s slot and makes content inert', async () => {
		await desktop();
		const view = await render(BoardTestHarness, { items: HOME });
		await view.rerender({ arranging: true });

		await expect.element(page.getByRole('list', { name: 'Home widgets' })).toBeVisible();
		await expect.element(tape(/^Your Music, three-quarter width, row 1, column 1$/)).toBeVisible();
		await expect.element(page.getByText('Needs a ListenBrainz link')).toBeVisible();
		const play = page.getByTestId('widget-popular');
		await expect.element(play).toHaveAttribute('data-arranging', 'true');
		expect(play.element().closest('[inert]')).not.toBeNull();
	});

	it('moves, resizes and cancels from the keyboard, one sentence each in the status line', async () => {
		await desktop();
		const onchanged = vi.fn();
		await render(BoardTestHarness, { items: HOME, arranging: true, onchanged });

		const popular = tape(/^Popular Now, full width, 1 row, row 2, column 1$/);
		await expect.element(popular).toBeVisible();
		popular.element().focus();

		await userEvent.keyboard(' ');
		await expect.element(status()).toHaveTextContent('Popular Now picked up. Row 2, column 1.');
		await userEvent.keyboard('{ArrowUp}');
		await expect.element(status()).toHaveTextContent('Row 1, column 1.');
		await userEvent.keyboard('{Shift>}{ArrowLeft}{/Shift}');
		await expect.element(status()).toHaveTextContent('Three-quarter width, 1 row.');
		await userEvent.keyboard('{Escape}');
		await expect
			.element(status())
			.toHaveTextContent('Move cancelled. Popular Now is back at row 2, column 1.');
		await expect.element(tape(/^Popular Now, full width, 1 row, row 2, column 1$/)).toHaveFocus();
		expect(onchanged).not.toHaveBeenCalled();

		await userEvent.keyboard(' ');
		await userEvent.keyboard('{ArrowUp}');
		await userEvent.keyboard(' ');
		await expect.element(status()).toHaveTextContent('Popular Now dropped at row 1, column 1.');
		expect(onchanged).toHaveBeenCalledOnce();
		expect(onchanged.mock.calls[0][0].map((item: BoardItemMeta) => item.id)).toEqual([
			'popular',
			'music',
			'import'
		]);
		await expect.element(tape(/^Popular Now, full width, 1 row, row 1, column 1$/)).toHaveFocus();
	});

	it('resizes from the corner’s arrow keys at once', async () => {
		await desktop();
		const onchanged = vi.fn();
		await render(BoardTestHarness, { items: HOME, arranging: true, onchanged });

		const corner = page.getByRole('button', { name: /^Resize Popular Now\./ });
		await expect.element(corner).toBeVisible();
		corner.element().focus();
		await userEvent.keyboard('{ArrowDown}');
		await expect.element(status()).toHaveTextContent('Full width, 2 rows.');
		expect(onchanged.mock.calls[0][0][2]).toMatchObject({ id: 'popular', rows: 2 });
	});

	it('hides a widget and hands focus to the next widget’s tape', async () => {
		await desktop();
		const onhidden = vi.fn();
		await render(BoardTestHarness, { items: HOME, arranging: true, onhidden });

		await page.getByRole('button', { name: 'Hide Your Music' }).click();
		await expect.element(status()).toHaveTextContent('Your Music hidden. Undo is in the message.');
		expect(onhidden).toHaveBeenCalledWith(expect.objectContaining({ id: 'music' }), 0);
		await expect.element(tape(/^Drop to import, quarter width, row 1, column 1$/)).toHaveFocus();
	});

	it('prints a shared layout’s tapes in the page’s text colour', async () => {
		await desktop();
		await render(BoardTestHarness, { items: HOME, arranging: true, tapeLook: 'inverse' });

		const button = tape(/^Popular Now, full width/);
		await expect.element(button).toBeVisible();
		const strip = button.element().firstElementChild as HTMLElement;
		expect(strip.dataset.look).toBe('inverse');
		const probe = document.createElement('span');
		probe.style.backgroundColor = 'var(--color-base-content)';
		probe.style.color = 'var(--color-base-100)';
		document.body.append(probe);
		onTestFinished(() => probe.remove());
		expect(getComputedStyle(strip).backgroundColor).toBe(getComputedStyle(probe).backgroundColor);
		expect(getComputedStyle(strip).color).toBe(getComputedStyle(probe).color);
	});

	it('folds each widget into a slip on a phone, with Move up, Move down and Options', async () => {
		const onchanged = vi.fn();
		const onhidden = vi.fn();
		await render(BoardTestHarness, { items: HOME, arranging: true, onchanged, onhidden });

		// above the row it shared with nothing, past the row Your Music shares with the drop zone
		await page.getByRole('button', { name: 'Move Popular Now up' }).click();
		await expect.element(status()).toHaveTextContent('Popular Now moved to 1 of 3.');
		expect(onchanged.mock.calls[0][0].map((item: BoardItemMeta) => item.id)).toEqual([
			'popular',
			'music',
			'import'
		]);

		const options = page.getByRole('button', { name: 'Options for Popular Now' });
		await options.click();
		await expect.element(options).toHaveAttribute('aria-expanded', 'true');
		await page.getByRole('radiogroup', { name: 'Rows' }).getByText('3', { exact: true }).click();
		expect(onchanged.mock.calls[1][0][0]).toMatchObject({ id: 'popular', rows: 3 });
		await page.getByRole('button', { name: 'Hide', exact: true }).click();
		expect(onhidden).toHaveBeenCalledWith(expect.objectContaining({ id: 'popular' }), 0);
		await expect.element(tape(/^Your Music, three-quarter width/)).toHaveFocus();
	});

	it('compacts rows with zero ghost row-gap when a solo widget collapses, and restores without remounting', async () => {
		await desktop();
		const mounts: Record<string, number> = {};
		const rows = [
			widget('r0', 'Row zero', { col: 0, row: 0 }),
			widget('r1', 'Row one', { col: 0, row: 1 }),
			widget('r2', 'Row two', { col: 0, row: 2 })
		];
		const view = await render(BoardTestHarness, {
			items: rows,
			collapsedIds: ['r0'],
			onmount: (id: string) => {
				mounts[id] = (mounts[id] ?? 0) + 1;
			}
		});

		const boardEl = document.querySelector<HTMLElement>('.dn-board')!;
		const rowGap = parseFloat(getComputedStyle(boardEl).rowGap);

		// Solo collapsed widget on row 0 leaves 0px top gap above row 1.
		await expect.poll(() => slotOf('r0').classList.contains('is-collapsed')).toBe(true);
		expect(slotOf('r1').style.gridRow).toBe('1');
		expect(slotOf('r2').style.gridRow).toBe('2');
		expect(
			Math.abs(slotOf('r1').getBoundingClientRect().top - boardEl.getBoundingClientRect().top)
		).toBeLessThanOrEqual(1);

		// Solo collapsed widget on row 1 between rows 0 and 2 leaves exactly one row-gap (no double gap).
		await view.rerender({ collapsedIds: ['r1'] });
		await expect.poll(() => slotOf('r1').classList.contains('is-collapsed')).toBe(true);
		expect(slotOf('r0').style.gridRow).toBe('1');
		expect(slotOf('r2').style.gridRow).toBe('2');
		const gapBetween =
			slotOf('r2').getBoundingClientRect().top - slotOf('r0').getBoundingClientRect().bottom;
		expect(Math.abs(gapBetween - rowGap)).toBeLessThanOrEqual(1);

		// Uncollapsing restores all rows without unmounting/remounting any child widget.
		await view.rerender({ collapsedIds: [] });
		await expect.poll(() => slotOf('r1').classList.contains('is-collapsed')).toBe(false);
		expect(slotOf('r0').style.gridRow).toBe('1');
		expect(slotOf('r1').style.gridRow).toBe('2');
		expect(slotOf('r2').style.gridRow).toBe('3');
		expect(mounts).toEqual({ r0: 1, r1: 1, r2: 1 });
	});
});

describe('Board with a pointer', () => {
	const box = (id: string) => slotOf(id).getBoundingClientRect();
	const board = () => document.querySelector('.dn-board[data-arranging]') as HTMLElement;

	// A point in a desktop track of a slot's row, clear of its top and bottom edges.
	function inTrack(rowOf: string, track: number) {
		const grid = board();
		const gap = parseFloat(getComputedStyle(grid).columnGap);
		const width = (grid.clientWidth - 3 * gap) / 4;
		const row = box(rowOf);
		return {
			x: grid.getBoundingClientRect().left + track * (width + gap) + width / 2,
			y: row.top + row.height / 2
		};
	}

	async function carry(handle: Element, to: { x: number; y: number }) {
		const start = handle.getBoundingClientRect();
		const from = { x: start.left + 20, y: start.top + 20 };
		await pull(handle, from, { x: to.x - from.x, y: to.y - from.y });
		await nextFrame();
	}

	it('carries a small slip outside the board, never cloned with its inline styles, and Escape puts it back', async () => {
		await desktop();
		const onchanged = vi.fn();
		const items = [
			widget('a', 'Left', { width: 'quarter' }),
			widget('b', 'Right', { width: 'quarter' }),
			widget('c', 'Below', {})
		];
		await render(BoardTestHarness, { items, arranging: true, onchanged });

		const left = tape(/^Left, quarter width/);
		await expect.element(left).toBeVisible();
		const slotA = slotOf('a');
		const before = slotA.getBoundingClientRect();
		const cloned = vi.spyOn(Node.prototype, 'cloneNode');
		onTestFinished(() => cloned.mockRestore());

		await carry(left.element(), inTrack('a', 2));
		const ghost = document.querySelector('.dn-board-ghost');
		expect(ghost?.parentElement).toBe(document.body);
		expect(ghost?.querySelector('[id]')).toBeNull();
		expect(ghost?.firstElementChild?.classList.contains('dn-board-carry')).toBe(true);
		expect((ghost?.firstElementChild as HTMLElement).offsetHeight).toBeLessThanOrEqual(80);
		expect(cloned.mock.contexts.some((node) => slotA.contains(node as Node))).toBe(false);
		// the slot stays where it was while carried, and its landing shows in the third track
		expect(slotA.getBoundingClientRect().top).toBe(before.top);
		await expect.poll(() => document.querySelector('.dn-board-footprint')).not.toBeNull();

		await userEvent.keyboard('{Escape}');
		await expect
			.element(status())
			.toHaveTextContent('Move cancelled. Left is back at row 1, column 1.');
		expect(onchanged).not.toHaveBeenCalled();
		expect(document.querySelector('.dn-board-ghost')).toBeNull();
		expect(document.querySelector('.dn-board-footprint')).toBeNull();
	});

	it('drops a widget into an empty track, leaving a gap, and every other widget stays put', async () => {
		await desktop();
		const onchanged = vi.fn();
		const items = [
			widget('a', 'Left', { width: 'quarter' }),
			widget('b', 'Right', { width: 'quarter' }),
			widget('c', 'Below', {})
		];
		await render(BoardTestHarness, { items, arranging: true, onchanged });

		const right = tape(/^Right, quarter width/);
		await expect.element(right).toBeVisible();
		const left = box('a');
		const below = box('c');
		await carry(right.element(), inTrack('b', 3));
		pointer(right.element(), 'pointerup', inTrack('b', 3).x, inTrack('b', 3).y);

		await expect.element(status()).toHaveTextContent('Right dropped at row 1, column 4.');
		expect(onchanged).toHaveBeenCalledOnce();
		expect(
			onchanged.mock.calls[0][0].map((item: BoardItemMeta) => [item.id, item.col, item.row])
		).toEqual([
			['a', 0, 0],
			['b', 3, 0],
			['c', 0, 1]
		]);
		await expect.poll(() => slotOf('b').style.gridColumn).toBe('4 / span 1');
		expect(box('a')).toEqual(left);
		expect(box('c').top).toBe(below.top);
	});

	it('moves a full-width section between two others, with a bar where it goes', async () => {
		await desktop();
		const onchanged = vi.fn();
		const items = [widget('x', 'First', {}), widget('y', 'Second', {}), widget('z', 'Third', {})];
		await render(BoardTestHarness, { items, arranging: true, onchanged });

		const third = tape(/^Third, full width/);
		await expect.element(third).toBeVisible();
		const second = box('y');
		const to = { x: second.left + second.width / 2, y: second.top + second.height / 4 };
		await carry(third.element(), to);
		await expect.element(page.getByText('Insert row')).toBeVisible();
		pointer(third.element(), 'pointerup', to.x, to.y);

		await expect.element(status()).toHaveTextContent('Third dropped at row 2, column 1.');
		expect(
			onchanged.mock.calls[0][0].map((item: BoardItemMeta) => [item.id, item.col, item.row])
		).toEqual([
			['x', 0, 0],
			['z', 0, 1],
			['y', 0, 2]
		]);
		expect(document.querySelector('.dn-board-insert')).toBeNull();
	});

	it('changes nothing on a click of the corner, and resizes once on a pull', async () => {
		await desktop();
		const onchanged = vi.fn();
		await render(BoardTestHarness, {
			items: [widget('popular', 'Popular Now', { width: 'half' })],
			arranging: true,
			onchanged
		});

		const corner = page.getByRole('button', { name: /^Resize Popular Now\./ });
		await expect.element(corner).toBeVisible();
		const handle = corner.element().getBoundingClientRect();
		const at = { x: handle.left + 22, y: handle.top + 22 };
		pointer(corner.element(), 'pointerdown', at.x, at.y);
		pointer(corner.element(), 'pointerup', at.x, at.y);
		expect(onchanged).not.toHaveBeenCalled();

		await pull(corner.element(), at, { x: 400, y: 0 });
		pointer(corner.element(), 'pointerup', at.x + 400, at.y);
		expect(onchanged).toHaveBeenCalledOnce();
		expect(onchanged.mock.calls[0][0][0]).toMatchObject({ width: 'three_quarter', rows: 1 });
		await expect.element(status()).toHaveTextContent('Popular Now: three-quarter width, 1 row.');
	});
});

describe('ArrangeBar', () => {
	it('says how many changes there are and runs each action', async () => {
		const actions = { onadd: vi.fn(), onreset: vi.fn(), oncancel: vi.fn(), ondone: vi.fn() };
		const view = await render(ArrangeBar, {
			status: 'Arranging the house layout',
			changes: 0,
			doneLabel: 'Save house layout',
			...actions
		});

		const line = page.getByText('Arranging the house layout');
		await expect.element(page.getByText('No changes')).toBeVisible();
		expect(line.element().parentElement?.textContent).toBe(
			'Arranging the house layout\u00a0·\u00a0No changes'
		);
		await expect.element(page.getByRole('status')).not.toBeInTheDocument();
		await view.rerender({ changes: 1 });
		await expect.element(page.getByText('1 change', { exact: true })).toBeVisible();
		await view.rerender({ changes: 2 });
		await expect.element(page.getByText('2 changes')).toBeVisible();

		await page.getByRole('button', { name: 'Add widgets' }).click();
		await page.getByRole('button', { name: 'Reset' }).click();
		await page.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Save house layout' }).click();
		for (const action of Object.values(actions)) expect(action).toHaveBeenCalledOnce();
	});
});

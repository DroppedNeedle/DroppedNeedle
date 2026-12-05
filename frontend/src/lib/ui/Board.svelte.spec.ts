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

		const music = page.getByTestId('widget-music');
		await expect.element(music).toHaveAttribute('data-look', 'full');
		await expect.element(music).toHaveAttribute('data-fills', 'true');
		await expect.element(music).toHaveAttribute('data-per-row', '7');
		await expect.element(page.getByTestId('widget-import')).not.toBeInTheDocument();
		await expect.element(page.getByRole('list', { name: 'Home widgets' })).not.toBeInTheDocument();

		const body = music.element().parentElement as HTMLElement;
		const slot = body.parentElement as HTMLElement;
		expect(getComputedStyle(body).containerType).toBe('inline-size');
		expect(getComputedStyle(body).containerName).toBe('widget');
		expect(getComputedStyle(slot).containerType).toBe('normal');
		expect(getComputedStyle(slot).borderTopWidth).toBe('0px');
	});

	it('loads the editor when arranging, keeps a hidden-in-view widget’s slot and makes content inert', async () => {
		await desktop();
		const view = await render(BoardTestHarness, { items: HOME });
		await view.rerender({ arranging: true });

		await expect.element(page.getByRole('list', { name: 'Home widgets' })).toBeVisible();
		await expect.element(tape(/^Your Music, three-quarter width, 1 of 3$/)).toBeVisible();
		await expect.element(page.getByText('Needs a ListenBrainz link')).toBeVisible();
		const play = page.getByTestId('widget-popular');
		await expect.element(play).toHaveAttribute('data-arranging', 'true');
		expect(play.element().closest('[inert]')).not.toBeNull();
	});

	it('moves, resizes and cancels from the keyboard, one sentence each in the status line', async () => {
		await desktop();
		const onchanged = vi.fn();
		await render(BoardTestHarness, { items: HOME, arranging: true, onchanged });

		const popular = tape(/^Popular Now, full width, 1 row, 3 of 3$/);
		await expect.element(popular).toBeVisible();
		popular.element().focus();

		await userEvent.keyboard(' ');
		await expect.element(status()).toHaveTextContent('Popular Now picked up. 3 of 3.');
		await userEvent.keyboard('{ArrowUp}');
		await expect.element(status()).toHaveTextContent('Moved to 2 of 3.');
		await userEvent.keyboard('{Shift>}{ArrowLeft}{/Shift}');
		await expect.element(status()).toHaveTextContent('Three-quarter width, 1 row.');
		await userEvent.keyboard('{Escape}');
		await expect
			.element(status())
			.toHaveTextContent('Move cancelled. Popular Now is back at 3 of 3.');
		await expect.element(tape(/^Popular Now, full width, 1 row, 3 of 3$/)).toHaveFocus();
		expect(onchanged).not.toHaveBeenCalled();

		await userEvent.keyboard(' ');
		await userEvent.keyboard('{ArrowUp}');
		await userEvent.keyboard(' ');
		await expect.element(status()).toHaveTextContent('Popular Now dropped at 2 of 3.');
		expect(onchanged).toHaveBeenCalledOnce();
		expect(onchanged.mock.calls[0][0].map((item: BoardItemMeta) => item.id)).toEqual([
			'music',
			'popular',
			'import'
		]);
		await expect.element(tape(/^Popular Now, full width, 1 row, 2 of 3$/)).toHaveFocus();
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
		expect(onhidden).toHaveBeenCalledWith(HOME[0], 0);
		await expect
			.element(tape(/^Drop to import, quarter width, fills its row, 1 of 2$/))
			.toHaveFocus();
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

		await page.getByRole('button', { name: 'Move Popular Now up' }).click();
		await expect.element(status()).toHaveTextContent('Popular Now moved to 2 of 3.');
		expect(onchanged.mock.calls[0][0].map((item: BoardItemMeta) => item.id)).toEqual([
			'music',
			'popular',
			'import'
		]);

		const options = page.getByRole('button', { name: 'Options for Popular Now' });
		await options.click();
		await expect.element(options).toHaveAttribute('aria-expanded', 'true');
		await page.getByRole('radiogroup', { name: 'Rows' }).getByText('3', { exact: true }).click();
		expect(onchanged.mock.calls[1][0][1]).toMatchObject({ id: 'popular', rows: 3 });
		await page.getByRole('button', { name: 'Hide', exact: true }).click();
		expect(onhidden).toHaveBeenCalledWith(expect.objectContaining({ id: 'popular' }), 1);
		await expect.element(tape(/^Drop to import, quarter width/)).toHaveFocus();
	});
});

describe('Board with a pointer', () => {
	const PAIR = [
		widget('a', 'Left', { width: 'half' }),
		widget('b', 'Right', { width: 'half' }),
		widget('c', 'Below', {})
	];

	it('carries a copy outside the board, never cloned with its inline styles, and Escape puts it back', async () => {
		await desktop();
		const onchanged = vi.fn();
		await render(BoardTestHarness, { items: PAIR, arranging: true, onchanged });

		const left = tape(/^Left, half width/);
		await expect.element(left).toBeVisible();
		const start = left.element().getBoundingClientRect();
		const slotA = slotOf('a');
		const right = slotOf('b').getBoundingClientRect();
		const cloned = vi.spyOn(Node.prototype, 'cloneNode');
		onTestFinished(() => cloned.mockRestore());

		await pull(
			left.element(),
			{ x: start.left + 20, y: start.top + 20 },
			{ x: right.left + right.width * 0.8 - start.left - 20, y: 40 }
		);
		const ghost = document.querySelector('.dn-board-ghost');
		expect(ghost?.parentElement).toBe(document.body);
		expect(ghost?.querySelector('[id]')).toBeNull();
		expect(ghost?.firstElementChild?.classList.contains('is-lifted')).toBe(true);
		expect(cloned.mock.contexts.some((node) => slotA.contains(node as Node))).toBe(false);
		await expect.poll(() => slotA.style.order).toBe('1');

		await userEvent.keyboard('{Escape}');
		await expect.element(status()).toHaveTextContent('Move cancelled. Left is back at 1 of 3.');
		expect(onchanged).not.toHaveBeenCalled();
		expect(document.querySelector('.dn-board-ghost')).toBeNull();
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
		const box = corner.element().getBoundingClientRect();
		const at = { x: box.left + 22, y: box.top + 22 };
		pointer(corner.element(), 'pointerdown', at.x, at.y);
		pointer(corner.element(), 'pointerup', at.x, at.y);
		expect(onchanged).not.toHaveBeenCalled();

		await pull(corner.element(), at, { x: -400, y: 0 });
		pointer(corner.element(), 'pointerup', at.x - 400, at.y);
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

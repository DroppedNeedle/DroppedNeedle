import { page, userEvent } from 'vitest/browser';
import { afterEach, describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { createRawSnippet } from 'svelte';
import '../../app.css';

import VirtualRows from './VirtualRows.svelte';

const loaded = (upTo: number) =>
	createRawSnippet((index: () => number) => ({
		render: () =>
			index() < upTo
				? `<div role="cell"><button type="button">Row ${index()}</button></div>`
				: `<div role="cell" data-placeholder tabindex="-1" aria-busy="true">Loading</div>`
	}));

const row = createRawSnippet((index: () => number) => ({
	render: () => `<div role="cell"><button type="button">Row ${index()}</button></div>`
}));

afterEach(() => window.scrollTo(0, 0));

describe('VirtualRows', () => {
	it('moves focus by position and keeps the focused row mounted', async () => {
		await render(VirtualRows, { count: 10000, pitch: 40, label: 'Rows', item: row });
		const table = page.getByRole('table', { name: 'Rows' });
		await expect.element(table).toHaveAttribute('aria-rowcount', '10000');

		await page.getByRole('button', { name: 'Row 0', exact: true }).click();
		await userEvent.keyboard('{ArrowDown}');
		await expect.element(page.getByRole('button', { name: 'Row 1', exact: true })).toHaveFocus();

		await userEvent.keyboard('{End}');
		// The jump scrolls the page, and the moved rows paint on a later frame.
		const focused = () => document.activeElement?.textContent;
		await expect.poll(focused, { timeout: 5000, interval: 100 }).toBe('Row 9999');
		expect(document.activeElement?.closest('[role="row"]')?.getAttribute('aria-rowindex')).toBe(
			'10000'
		);

		// Scrolled back to the top, the focused row is still there.
		window.scrollTo(0, 0);
		await expect
			.poll(() => document.querySelector('[data-index="0"]'), { timeout: 5000, interval: 100 })
			.not.toBeNull();
		expect(focused()).toBe('Row 9999');
		await userEvent.keyboard('{Home}');
		await expect.poll(focused, { timeout: 5000, interval: 100 }).toBe('Row 0');
	});

	it('keeps focus on a row that has not loaded and hands it over once it does', async () => {
		const view = await render(VirtualRows, {
			count: 10000,
			pitch: 40,
			label: 'Rows',
			item: loaded(50)
		});
		await page.getByRole('button', { name: 'Row 0', exact: true }).click();
		await userEvent.keyboard('{End}');
		const focusedRow = () =>
			document.activeElement?.closest('[role="row"]')?.getAttribute('aria-rowindex');
		await expect.poll(focusedRow, { timeout: 5000, interval: 100 }).toBe('10000');

		// Its block arrives: the row's own target takes the focus.
		view.rerender({ item: loaded(10000) });
		const focused = () => document.activeElement?.textContent;
		await expect.poll(focused, { timeout: 5000, interval: 100 }).toBe('Row 9999');
	});

	it("counts a header row as the table's first row and re-measures when pitch changes", async () => {
		const header = createRawSnippet(() => ({
			render: () => `<div role="row" aria-rowindex="1"><div role="columnheader">Name</div></div>`
		}));
		let rowCount = $state(100);
		let rowPitch = $state(80);
		let tallTail = $state(false);
		const dynamicRow = createRawSnippet((index: () => number) => ({
			render: () => `<div role="cell"><button type="button">Row ${index()}</button></div>`,
			setup: (node) => {
				$effect(() => {
					node.className = rowPitch === 80 || (tallTail && index() >= 50) ? 'h-20' : 'h-10';
				});
			}
		}));
		await render(VirtualRows, {
			get count() {
				return rowCount;
			},
			get pitch() {
				return rowPitch;
			},
			label: 'Rows',
			item: dynamicRow,
			header
		});
		const table = page.getByRole('table', { name: 'Rows' });
		await expect.element(table).toHaveAttribute('aria-rowcount', '101');
		await expect.element(table.getByRole('columnheader', { name: 'Name' })).toBeVisible();
		await expect
			.element(table.getByRole('row').filter({ hasText: 'Row 0' }))
			.toHaveAttribute('aria-rowindex', '2');

		const box = table.getByRole('rowgroup').element().parentElement as HTMLElement;
		await expect.poll(() => Math.round(box.getBoundingClientRect().height)).toBe(8000);

		// Measure a band of rows in the middle, then scroll back so those rows unmount.
		window.scrollTo(0, 4000);
		await expect.element(page.getByRole('button', { name: 'Row 50', exact: true })).toBeVisible();
		await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
		window.scrollTo(0, 0);
		await expect.element(page.getByRole('button', { name: 'Row 0', exact: true })).toBeVisible();
		await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));

		// Changing pitch must discard stale heights from unmounted rows too.
		rowPitch = 40;
		await expect.poll(() => Math.round(box.getBoundingClientRect().height)).toBe(4000);

		// Shrinking count must trim measured tail rows so their heights no longer bias the mean.
		tallTail = true;
		window.scrollTo(0, 3200);
		await expect.element(page.getByRole('button', { name: 'Row 80', exact: true })).toBeVisible();
		await expect.poll(() => Math.round(box.getBoundingClientRect().height)).toBeGreaterThan(4000);
		window.scrollTo(0, 0);
		rowCount = 50;
		await expect.poll(() => Math.round(box.getBoundingClientRect().height)).toBe(2000);
	});

	it('places rows of mixed heights by their own heights, end included', async () => {
		// Every third row takes two lines, as a playlist row with a status chip does.
		const mixed = createRawSnippet((index: () => number) => ({
			render: () =>
				`<div role="cell" class="${index() % 3 === 2 ? 'h-20' : 'h-10'}"><button type="button">Row ${index()}</button></div>`
		}));
		const firstView = await render(VirtualRows, {
			count: 300,
			pitch: 40,
			label: 'Rows',
			item: mixed
		});
		const frames = () =>
			new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
		const pageTop = (index: number) =>
			document.querySelector(`[data-index="${index}"]`)!.getBoundingClientRect().top +
			window.scrollY;

		// A row keeps its place on the page while the window moves past rows above it.
		await expect.element(page.getByRole('button', { name: 'Row 0', exact: true })).toBeVisible();
		for (let y = 200; y <= 3000; y += 200) {
			const rows = document.querySelectorAll('[data-index]');
			const middle = Number(rows[rows.length >> 1].getAttribute('data-index'));
			const at = pageTop(middle);
			window.scrollTo(0, y);
			await frames();
			expect(pageTop(middle)).toBeCloseTo(at, 0);
		}

		// The box ends where the last row does.
		await page.getByRole('button', { name: 'Row 60', exact: true }).click();
		await userEvent.keyboard('{End}');
		const focused = () => document.activeElement?.textContent;
		await expect.poll(focused, { timeout: 5000, interval: 100 }).toBe('Row 299');
		const box = document.querySelector('[data-index="299"]')!.parentElement!.parentElement!;
		const last = () => document.querySelector('[data-index="299"]')!.getBoundingClientRect();
		await expect.poll(() => box.getBoundingClientRect().bottom - last().bottom).toBeCloseTo(0, 0);

		// Tall top rows and short bottom rows: jumping to End shrinks the box
		// and must not double-scroll away from the last row.
		firstView.unmount();
		window.scrollTo(0, 0);
		const topHeavy = createRawSnippet((index: () => number) => ({
			render: () =>
				`<div role="cell" class="${index() < 200 ? 'h-20' : 'h-10'}"><button type="button">Row ${index()}</button></div>`
		}));
		await render(VirtualRows, { count: 300, pitch: 40, label: 'Top heavy', item: topHeavy });
		await page.getByRole('button', { name: 'Row 0', exact: true }).click();
		await frames();
		await userEvent.keyboard('{End}');
		await expect.poll(focused, { timeout: 5000, interval: 100 }).toBe('Row 299');
		await frames();
		await frames();
		const bottomBox = document.querySelector('[data-index="299"]')!.parentElement!.parentElement!;
		await expect
			.poll(() => bottomBox.getBoundingClientRect().bottom - last().bottom)
			.toBeCloseTo(0, 0);
		const lastRect = last();
		expect(lastRect.top).toBeGreaterThanOrEqual(0);
		expect(lastRect.bottom).toBeLessThanOrEqual(window.innerHeight + 1);
	});
});

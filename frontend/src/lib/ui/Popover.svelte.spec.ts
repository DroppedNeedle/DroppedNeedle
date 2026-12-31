import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { cleanup, render } from 'vitest-browser-svelte';

import '../../app.css';
import PopoverTestHarness from './PopoverTestHarness.svelte';

const opener = () => page.getByRole('button', { name: /Filter/ });
const panel = () => page.getByRole('dialog', { name: 'Filters' });

describe('Popover', () => {
	it('keeps the menu inside the clipped page beside the sidebar as the view narrows', async () => {
		const { innerWidth, innerHeight } = window;
		onTestFinished(() => page.viewport(innerWidth, innerHeight));
		await page.viewport(960, 720);
		await render(PopoverTestHarness, { clipped: true });
		await opener().click();
		await expect.element(panel()).toBeVisible();

		const fitsPage = () => {
			const bounds = page.getByTestId('clip').element().getBoundingClientRect();
			const rect = panel().element().getBoundingClientRect();
			return rect.left >= bounds.left && rect.right <= bounds.right;
		};
		await expect.poll(fitsPage).toBe(true);
		await page.viewport(490, 720);
		await expect.poll(fitsPage).toBe(true);
		await page.getByRole('button', { name: 'Done' }).click();
		await expect.element(panel()).not.toBeInTheDocument();
	});

	it('opens with focus on its first control, and closes on Escape or a tab out', async () => {
		{
			// Opens with focus on its first control and names the panel it opened.
			await render(PopoverTestHarness);
			await expect.element(opener()).not.toHaveAttribute('aria-controls');

			await opener().click();

			await expect.element(panel()).toBeVisible();
			await expect.element(page.getByRole('textbox', { name: 'Minimum' })).toHaveFocus();
			await expect.element(opener()).toHaveAttribute('aria-expanded', 'true');
			await expect.element(opener()).toHaveAttribute('aria-controls');
		}

		{
			// Closes on Escape with focus back on the button.
			cleanup();
			await render(PopoverTestHarness);
			await opener().click();
			await expect.element(panel()).toBeVisible();

			await userEvent.keyboard('{Escape}');

			await expect.element(panel()).not.toBeInTheDocument();
			await expect.element(opener()).toHaveFocus();
		}

		{
			// Closes when focus tabs out of it.
			cleanup();
			await render(PopoverTestHarness);
			await opener().click();
			await expect.element(panel()).toBeVisible();

			await userEvent.tab();
			await userEvent.tab();

			await expect.element(page.getByRole('button', { name: 'Next on the page' })).toHaveFocus();
			await expect.element(panel()).not.toBeInTheDocument();
		}
	});

	it('runs onclose on an outside click', async () => {
		const onclose = vi.fn();
		await render(PopoverTestHarness, { onclose });
		await opener().click();
		await expect.element(panel()).toBeVisible();
		expect(onclose).not.toHaveBeenCalled();

		await page.getByRole('button', { name: 'Outside the popover' }).click();

		await expect.element(panel()).not.toBeInTheDocument();
		await expect.poll(() => onclose.mock.calls.length).toBe(1);
	});
});

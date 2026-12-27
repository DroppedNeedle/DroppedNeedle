import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { cleanup, render } from 'vitest-browser-svelte';

import '../../app.css';
import SideDrawerTestHarness from './SideDrawerTestHarness.svelte';

const opener = () => page.getByRole('button', { name: 'Open drawer' });
const drawer = () => page.getByRole('dialog', { name: 'Track inspector' });

describe('SideDrawer', () => {
	it('sets aria-modal, focuses the first visible control, traps Tab/Shift+Tab, and restores focus on Escape', async () => {
		const onclose = vi.fn();
		await render(SideDrawerTestHarness, { onclose });

		await opener().click();

		const dialog = drawer();
		await expect.element(dialog).toBeVisible();
		await expect.element(dialog).toHaveAttribute('aria-modal', 'true');

		// Skips display:none, hidden, inert, and input[type=hidden]; lands on textarea.
		const notes = page.getByRole('textbox', { name: 'Notes' });
		const custom = page.getByRole('button', { name: 'Custom focusable' });
		const nestedBtn = page.getByRole('button', { name: 'Open nested modal' });
		const closeNoOpener = page.getByRole('button', { name: 'Close without opener' });
		const techSummary = page.getByText('Technical details');
		await expect.element(notes).toHaveFocus();

		// Shift+Tab from first visible control wraps to trailing <details><summary> inside drawer.
		await userEvent.keyboard('{Shift>}{Tab}{/Shift}');
		await expect.element(techSummary).toHaveFocus();

		// Tab from trailing <details><summary> wraps back to first visible control inside drawer.
		await userEvent.keyboard('{Tab}');
		await expect.element(notes).toHaveFocus();

		// Normal forward Tab walks through tabindex=0, buttons, and reaches <details><summary>.
		await userEvent.keyboard('{Tab}');
		await expect.element(custom).toHaveFocus();
		await userEvent.keyboard('{Tab}');
		await expect.element(nestedBtn).toHaveFocus();
		await userEvent.keyboard('{Tab}');
		await expect.element(closeNoOpener).toHaveFocus();
		await userEvent.keyboard('{Tab}');
		await expect.element(techSummary).toHaveFocus();
		await userEvent.keyboard('{Tab}');
		await expect.element(notes).toHaveFocus();

		// Escape closes the drawer and restores focus to the opener.
		await userEvent.keyboard('{Escape}');
		await expect.element(dialog).not.toBeInTheDocument();
		await expect.element(opener()).toHaveFocus();
		expect(onclose).toHaveBeenCalledOnce();
	});

	it('keeps focus inside the drawer when zero focusable controls exist and handles detached openers safely', async () => {
		{
			await render(SideDrawerTestHarness, { empty: true });
			await opener().click();

			const dialog = drawer();
			await expect.element(dialog).toBeVisible();
			await expect.element(dialog).toHaveFocus();

			await userEvent.keyboard('{Tab}');
			await expect.element(dialog).toHaveFocus();

			await userEvent.keyboard('{Shift>}{Tab}{/Shift}');
			await expect.element(dialog).toHaveFocus();
		}

		{
			cleanup();
			await render(SideDrawerTestHarness);
			await opener().click();
			await expect.element(drawer()).toBeVisible();

			await page.getByRole('button', { name: 'Close without opener' }).click();
			await expect.element(drawer()).not.toBeInTheDocument();
			await expect.element(opener()).not.toBeInTheDocument();
		}
	});

	it('yields Escape and Tab focus trapping to a nested Modal opened over the drawer', async () => {
		await render(SideDrawerTestHarness);
		await opener().click();
		await expect.element(drawer()).toBeVisible();

		const nestedBtn = page.getByRole('button', { name: 'Open nested modal' });
		await nestedBtn.click();

		const modal = page.getByRole('dialog', { name: 'Confirm undo' });
		const reasonInput = page.getByRole('textbox', { name: 'Reason' });
		await expect.element(modal).toBeVisible();
		await expect.element(reasonInput).toHaveFocus();

		// Tab stays inside the nested Modal (SideDrawer yields when dialog:modal is open).
		await userEvent.keyboard('{Tab}');
		await expect.element(modal.getByRole('button', { name: 'Cancel' })).toHaveFocus();

		// Escape closes only the nested Modal, leaving SideDrawer open with focus back on its button.
		await userEvent.keyboard('{Escape}');
		await expect.element(modal).not.toBeInTheDocument();
		await expect.element(drawer()).toBeVisible();
		await expect.element(nestedBtn).toHaveFocus();

		// A second Escape closes SideDrawer.
		await userEvent.keyboard('{Escape}');
		await expect.element(drawer()).not.toBeInTheDocument();
		await expect.element(opener()).toHaveFocus();
	});
});

import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { cleanup, render } from 'vitest-browser-svelte';

import '../../app.css';
import ContextMenuTestHarness from './ContextMenuTestHarness.svelte';

const trigger = (name = 'Track actions') => page.getByLabelText(name);
const menu = (name = 'Track actions') => page.getByRole('menu', { name });
const menuItem = (name: string) => page.getByRole('menuitem', { name });

describe('ContextMenu', () => {
	it('exposes ARIA menu button attributes, border-edge surface, and triggerVariant', async () => {
		await render(ContextMenuTestHarness, { trigger: 'icon', triggerVariant: 'neutral' });
		const btn = trigger();
		await expect.element(btn).toHaveAttribute('aria-haspopup', 'menu');
		await expect.element(btn).toHaveAttribute('aria-expanded', 'false');
		await expect.element(btn).not.toHaveAttribute('aria-controls');
		await expect.element(btn).toHaveClass(/dn-btn-neutral/);

		await btn.click();

		const list = menu();
		await expect.element(list).toBeVisible();
		await expect.element(list).toHaveClass(/border-edge/);
		await expect.element(btn).toHaveAttribute('aria-expanded', 'true');
		const menuId = list.element().id;
		expect(menuId).toBeTruthy();
		await expect.element(btn).toHaveAttribute('aria-controls', menuId);

		// Pointer open lands on the menu container so Escape/Arrows work without flashing item 1.
		await expect.element(list).toHaveFocus();

		await userEvent.keyboard('{Escape}');
		await expect.element(list).not.toBeInTheDocument();
		await expect.element(btn).toHaveAttribute('aria-expanded', 'false');
		await expect.element(btn).not.toHaveAttribute('aria-controls');
		await expect.element(btn).toHaveFocus();
	});

	it('supports keyboard open (Enter, Space, ArrowDown, ArrowUp), roving wrap past disabled items, Home/End, Escape, and Tab', async () => {
		{
			// ArrowDown opens and focuses first enabled item, skipping a leading disabled item.
			await render(ContextMenuTestHarness, { leadingDisabled: true, middleDisabled: true });
			const btn = trigger();
			(btn.element() as HTMLElement).focus();

			await userEvent.keyboard('{ArrowDown}');
			await expect.element(menu()).toBeVisible();
			await expect.element(menuItem('Copy link')).toHaveFocus();

			// ArrowDown moves to Remove, then wraps back to Copy link (skipping disabled items).
			await userEvent.keyboard('{ArrowDown}');
			await expect.element(menuItem('Remove')).toHaveFocus();

			await userEvent.keyboard('{ArrowDown}');
			await expect.element(menuItem('Copy link')).toHaveFocus();

			// ArrowUp wraps to the last enabled item.
			await userEvent.keyboard('{ArrowUp}');
			await expect.element(menuItem('Remove')).toHaveFocus();

			// Home and End jump to the first and last enabled items.
			await userEvent.keyboard('{Home}');
			await expect.element(menuItem('Copy link')).toHaveFocus();
			await userEvent.keyboard('{End}');
			await expect.element(menuItem('Remove')).toHaveFocus();

			// Modified Tab (Ctrl/Alt/Meta+Tab) is never intercepted by the menu.
			const modifiedTab = new KeyboardEvent('keydown', {
				key: 'Tab',
				ctrlKey: true,
				bubbles: true,
				cancelable: true
			});
			menu().element().dispatchEvent(modifiedTab);
			expect(modifiedTab.defaultPrevented).toBe(false);
			await expect.element(menu()).toBeVisible();

			// Tab closes the menu and restores focus to the trigger.
			await userEvent.keyboard('{Tab}');
			await expect.element(menu()).not.toBeInTheDocument();
			await expect.element(btn).toHaveFocus();
		}

		{
			// ArrowUp from closed trigger opens on the last enabled item.
			cleanup();
			await render(ContextMenuTestHarness, { leadingDisabled: true });
			const btn = trigger();
			(btn.element() as HTMLElement).focus();

			await userEvent.keyboard('{ArrowUp}');
			await expect.element(menuItem('Remove')).toHaveFocus();

			// Escape from trigger or outside focus still closes via capture listener and returns focus.
			(page.getByRole('button', { name: 'Outside control' }).element() as HTMLElement).focus();
			await userEvent.keyboard('{Escape}');
			await expect.element(menu()).not.toBeInTheDocument();
			await expect.element(btn).toHaveFocus();
		}

		{
			// Enter and Space open the trigger menu on the first enabled item.
			cleanup();
			await render(ContextMenuTestHarness, { trigger: 'text', label: 'Import' });
			const btn = page.getByText('Import', { exact: true });
			(btn.element() as HTMLElement).focus();

			await userEvent.keyboard('{Enter}');
			await expect.element(menu('Import')).toBeVisible();
			await expect.element(menuItem('Play next')).toHaveFocus();

			await userEvent.keyboard('{Escape}');
			await expect.element(menu('Import')).not.toBeInTheDocument();
			await expect.element(btn).toHaveFocus();

			await userEvent.keyboard(' ');
			await expect.element(menu('Import')).toBeVisible();
			await expect.element(menuItem('Play next')).toHaveFocus();
		}

		{
			// Pointer open + ArrowDown / ArrowUp navigates from the focused menu container.
			cleanup();
			await render(ContextMenuTestHarness, { middleDisabled: true });
			await trigger().click();
			await expect.element(menu()).toHaveFocus();

			await userEvent.keyboard('{ArrowDown}');
			await expect.element(menuItem('Play next')).toHaveFocus();

			await userEvent.keyboard('{ArrowDown}');
			await expect.element(menuItem('Copy link')).toHaveFocus();
		}
	});

	it('restores focus to trigger before invoking item action and across opened modals', async () => {
		const onaction = vi.fn();
		await render(ContextMenuTestHarness, { onaction });
		const btn = trigger();
		(btn.element() as HTMLElement).focus();

		// Immediate action keeps focus on trigger instead of dropping to document.body.
		await userEvent.keyboard('{ArrowDown}');
		await expect.element(menuItem('Play next')).toHaveFocus();
		await userEvent.keyboard('{Enter}');

		expect(onaction).toHaveBeenCalledWith('play-next');
		await expect.element(menu()).not.toBeInTheDocument();
		await expect.element(btn).toHaveFocus();

		// Action that opens a Modal records the connected trigger as the modal's opener.
		await userEvent.keyboard('{ArrowDown}');
		await userEvent.keyboard('{ArrowDown}');
		await expect.element(menuItem('Add to playlist')).toHaveFocus();
		await userEvent.keyboard('{Enter}');

		const actionDialog = page.getByRole('dialog', { name: 'Action dialog' });
		await expect.element(actionDialog).toBeVisible();
		await expect.element(page.getByRole('textbox', { name: 'Playlist title' })).toHaveFocus();

		await userEvent.keyboard('{Escape}');
		await expect.element(actionDialog).not.toBeInTheDocument();
		await expect.element(btn).toHaveFocus();
	});

	it('portals inside an open Modal dialog top layer and isolates Escape from closing the dialog', async () => {
		const onaction = vi.fn();
		await render(ContextMenuTestHarness, { onaction });

		await page.getByRole('button', { name: 'Open host modal' }).click();
		const hostDialog = page.getByRole('dialog', { name: 'Host dialog' });
		await expect.element(hostDialog).toBeVisible();

		const dialogTrigger = page.getByLabelText('Dialog actions');
		await dialogTrigger.click();

		const dialogMenu = menu('Dialog actions');
		await expect.element(dialogMenu).toBeVisible();
		// Portaled inside the open <dialog> top layer, never document.body.
		expect(dialogMenu.element().closest('dialog[open]')).toBe(hostDialog.element());

		await userEvent.keyboard('{ArrowDown}');
		await expect.element(menuItem('Inspect source')).toHaveFocus();

		// First Escape closes only the ContextMenu and returns focus to its trigger inside the dialog.
		await userEvent.keyboard('{Escape}');
		await expect.element(dialogMenu).not.toBeInTheDocument();
		await expect.element(hostDialog).toBeVisible();
		await expect.element(dialogTrigger).toHaveFocus();

		// Second Escape closes the enclosing Modal.
		await userEvent.keyboard('{Escape}');
		await expect.element(hostDialog).not.toBeInTheDocument();
	});

	it('supports pointMode focus entry, keyboard navigation, and focus restoration on Escape and Tab', async () => {
		await render(ContextMenuTestHarness, { trigger: 'point', leadingDisabled: true });
		const opener = page.getByRole('button', { name: 'Open point menu' });
		await opener.click();

		const list = menu();
		await expect.element(list).toBeVisible();
		await expect.element(menuItem('Add to playlist')).toHaveFocus();

		await userEvent.keyboard('{End}');
		await expect.element(menuItem('Remove')).toHaveFocus();
		await userEvent.keyboard('{Home}');
		await expect.element(menuItem('Add to playlist')).toHaveFocus();

		await userEvent.keyboard('{Escape}');
		await expect.element(list).not.toBeInTheDocument();
		await expect.element(opener).toHaveFocus();

		await opener.click();
		await expect.element(menuItem('Add to playlist')).toHaveFocus();
		await userEvent.keyboard('{Tab}');
		await expect.element(list).not.toBeInTheDocument();
		await expect.element(opener).toHaveFocus();
	});
});

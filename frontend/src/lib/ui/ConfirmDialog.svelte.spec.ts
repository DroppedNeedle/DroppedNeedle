import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import '../../app.css';
import ConfirmDialog from './ConfirmDialog.svelte';

describe('ConfirmDialog', () => {
	it('supports 1-click paper warning confirmation when phrase is omitted', async () => {
		const onconfirm = vi.fn();
		await render(ConfirmDialog, {
			open: true,
			title: 'Turn on automatic writes?',
			message: 'Files in this folder will be updated.',
			confirmLabel: 'Turn on',
			tone: 'warning',
			paper: true,
			onconfirm
		});

		const dialog = page.getByRole('dialog', { name: 'Turn on automatic writes?' });
		await expect.element(dialog).toBeVisible();
		await expect.element(page.getByRole('textbox')).not.toBeInTheDocument();

		const confirm = page.getByRole('button', { name: 'Turn on' });
		await expect.element(confirm).toBeEnabled();
		expect(confirm.element().classList.contains('btn-warning')).toBe(true);

		await confirm.click();
		expect(onconfirm).toHaveBeenCalledOnce();
		await expect.element(dialog).not.toBeInTheDocument();
	});

	it('treats an empty phrase the same as an omitted phrase', async () => {
		const onconfirm = vi.fn();
		await render(ConfirmDialog, {
			open: true,
			title: 'Continue?',
			confirmLabel: 'Continue',
			tone: 'warning',
			paper: true,
			phrase: '',
			onconfirm
		});

		const dialog = page.getByRole('dialog', { name: 'Continue?' });
		await expect.element(dialog).toBeVisible();
		await expect.element(page.getByRole('textbox')).not.toBeInTheDocument();

		const confirm = page.getByRole('button', { name: 'Continue' });
		await expect.element(confirm).toBeEnabled();

		await confirm.click();
		expect(onconfirm).toHaveBeenCalledOnce();
		await expect.element(dialog).not.toBeInTheDocument();
	});

	it('requires an exact typed phrase on an empty paper input when phrase is passed', async () => {
		const onconfirm = vi.fn();
		await render(ConfirmDialog, {
			open: true,
			title: 'Apply changes to files?',
			confirmLabel: 'Apply now',
			tone: 'warning',
			paper: true,
			phrase: 'CONFIRM',
			onconfirm
		});

		const dialog = page.getByRole('dialog', { name: 'Apply changes to files?' });
		const input = page.getByRole('textbox', { name: 'Type CONFIRM to continue' });
		const confirm = page.getByRole('button', { name: 'Apply now' });
		await expect.element(input).toBeVisible();
		await expect.element(input).toHaveValue('');
		expect(input.element().getAttribute('placeholder')).toBeNull();
		expect(input.element().classList.contains('dn-input-paper')).toBe(true);
		await expect.element(confirm).toBeDisabled();

		await input.fill('confirm');
		await expect.element(confirm).toBeDisabled();

		await input.fill('CONFIRM');
		await expect.element(confirm).toBeEnabled();

		await confirm.click();
		expect(onconfirm).toHaveBeenCalledOnce();
		await expect.element(dialog).not.toBeInTheDocument();
	});

	it('calls oncancel and onclose once on Cancel, and only onclose once on Confirm', async () => {
		const onconfirm = vi.fn();
		const oncancel = vi.fn();
		const onclose = vi.fn();
		await render(ConfirmDialog, {
			open: true,
			title: 'Proceed?',
			confirmLabel: 'Yes',
			onconfirm,
			oncancel,
			onclose
		});

		await page.getByRole('button', { name: 'Cancel' }).click();
		expect(oncancel).toHaveBeenCalledOnce();
		expect(onclose).toHaveBeenCalledOnce();
		expect(onconfirm).not.toHaveBeenCalled();

		const onconfirm2 = vi.fn();
		const oncancel2 = vi.fn();
		const onclose2 = vi.fn();
		await render(ConfirmDialog, {
			open: true,
			title: 'Proceed again?',
			confirmLabel: 'Yes again',
			onconfirm: onconfirm2,
			oncancel: oncancel2,
			onclose: onclose2
		});

		await page.getByRole('button', { name: 'Yes again' }).click();
		expect(onconfirm2).toHaveBeenCalledOnce();
		expect(oncancel2).not.toHaveBeenCalled();
		expect(onclose2).toHaveBeenCalledOnce();
	});
});

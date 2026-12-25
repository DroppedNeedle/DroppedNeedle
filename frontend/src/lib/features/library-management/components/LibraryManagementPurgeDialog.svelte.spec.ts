import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

import LibraryManagementPurgeDialog from './LibraryManagementPurgeDialog.svelte';

beforeEach(() => {
	signInAs('admin');
});

describe('LibraryManagementPurgeDialog', () => {
	it('keeps irreversible baseline purge behind impact and typed CONFIRM', async () => {
		const api = fakeApi({
			'POST /api/v3/library/management/baselines/purge-impact': {
				baseline_count: 14,
				referenced_blob_count: 9,
				referenced_blob_bytes: 4096,
				blocked_journal_count: 0,
				active_restore_count: 0,
				impact_token: 'impact-token'
			},
			'POST /api/v3/library/management/baselines/purge': {
				purged_baseline_count: 14,
				detached_reference_count: 9,
				cleaned_blob_count: 9,
				existing: false
			}
		});

		await renderWithQuery(LibraryManagementPurgeDialog, { onerror: vi.fn() });
		await page.getByRole('button', { name: 'Purge backups...' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Purge original backups?' }))
			.toHaveFocus();
		await expect.element(page.getByText(/saved backups for\s+14 tracks/)).toBeVisible();
		await expect
			.element(page.getByText(/Restore originals can no longer put these tracks back/))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Purge backups', exact: true }))
			.toBeDisabled();
		await page.getByRole('textbox', { name: /CONFIRM/ }).fill('PURGE BACKUPS');
		await expect
			.element(page.getByRole('button', { name: 'Purge backups', exact: true }))
			.toBeDisabled();
		await page.getByRole('textbox', { name: /CONFIRM/ }).fill('CONFIRM');
		await page.getByRole('button', { name: 'Purge backups', exact: true }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/library/management/baselines/purge').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/library/management/baselines/purge')[0]?.body).toMatchObject({
			impact_token: 'impact-token',
			typed_confirmation: 'CONFIRM'
		});
	});
});

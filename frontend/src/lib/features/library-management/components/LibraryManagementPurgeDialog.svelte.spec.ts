import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

import { h, roots, resetLibraryManagementMocks } from './libraryManagementTestFixtures';

vi.mock(
	'$lib/features/library-management/queries/LibraryManagementPreviewTokens',
	async () => (await import('./libraryManagementTestFixtures')).previewTokensMock
);
vi.mock(
	'$lib/features/library-management/queries/LibraryManagementQueries.svelte',
	async () => (await import('./libraryManagementTestFixtures')).queriesMock
);
vi.mock(
	'$lib/features/library-management/queries/LibraryManagementMutations.svelte',
	async () => (await import('./libraryManagementTestFixtures')).mutationsMock
);

import SettingsLibraryManagement from './SettingsLibraryManagement.svelte';

beforeEach(resetLibraryManagementMocks);

describe('LibraryManagementPurgeDialog', () => {
	it('keeps irreversible baseline purge in advanced retention with impact and typed confirmation', async () => {
		h.purgeData = {
			baseline_count: 14,
			referenced_blob_count: 9,
			referenced_blob_bytes: 4096,
			blocked_journal_count: 0,
			active_restore_count: 0,
			impact_token: 'impact-token'
		};
		h.purgeImpact.mockResolvedValue(h.purgeData);
		h.purge.mockResolvedValue({
			purged_baseline_count: 14,
			detached_reference_count: 9,
			cleaned_blob_count: 9,
			existing: false
		});

		await render(SettingsLibraryManagement, { roots, policyRevision: 'policy-1' });
		await page.getByText('Retention and refresh').click();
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

		expect(h.purge).toHaveBeenCalledWith(
			expect.objectContaining({
				impact_token: 'impact-token',
				typed_confirmation: 'CONFIRM'
			})
		);
	});
});

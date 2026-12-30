import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';

import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

import ImportFolderLine from './ImportFolderLine.svelte';

describe('the import folder line on the Downloads page', () => {
	it('points an admin with no folder at the setting', async () => {
		signInAs('admin');
		fakeApi({
			'GET /api/v3/settings/library/import-folder': { path: '' },
			'GET /api/v3/settings/library/import-folder/status': {
				state: 'off',
				overlap: null,
				overlap_path: null,
				waiting: 0
			}
		});
		await renderWithQuery(ImportFolderLine, {});

		await expect.element(page.getByText('Bringing in a whole library?')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Set an import folder' }))
			.toHaveAttribute('href', expect.stringContaining('tab=library#import-folder'));
	});

	it('shows the folder and what it is doing', async () => {
		signInAs('admin');
		fakeApi({
			'GET /api/v3/settings/library/import-folder': { path: '/data/import' },
			'GET /api/v3/settings/library/import-folder/status': {
				state: 'importing',
				overlap: null,
				overlap_path: null,
				waiting: 12
			}
		});
		await renderWithQuery(ImportFolderLine, {});

		await expect.element(page.getByText('/data/import')).toBeVisible();
		await expect.element(page.getByText('Importing · 12 albums left')).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Settings' })).toBeVisible();
	});

	it('shows nothing to anyone else', async () => {
		signInAs('trusted');
		fakeApi({});
		const screen = await renderWithQuery(ImportFolderLine, {});

		await expect.element(page.getByText('Import folder')).not.toBeInTheDocument();
		expect(screen.container.textContent?.trim()).toBe('');
	});
});

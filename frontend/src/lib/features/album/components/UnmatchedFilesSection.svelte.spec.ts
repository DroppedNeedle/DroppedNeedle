import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type { UnmatchedFile } from './albumEdition';

import UnmatchedFilesSection from './UnmatchedFilesSection.svelte';

function orphan(overrides: Partial<UnmatchedFile> = {}): UnmatchedFile {
	return {
		id: 'f-wrong',
		rowRevision: 6,
		title: 'Arrival in Ashford',
		artistName: 'Dan Romer',
		format: 'flac',
		lengthMs: 137240,
		label: 'Another version of track 2',
		note: null,
		...overrides
	};
}

beforeEach(() => {
	signInAs('admin');
});

describe('UnmatchedFilesSection', () => {
	it('removes a file only after a second, confirming click, and backing out keeps it', async () => {
		const api = fakeApi({
			'DELETE /api/v3/library/tracks/{id}': ({ params }) => ({
				id: params.id,
				removed_track_ids: [params.id]
			})
		});
		await renderWithQuery(UnmatchedFilesSection, {
			files: [orphan()],
			albumMbid: 'rg-1',
			albumId: 'local-1',
			canRemove: true
		});

		await page.getByRole('button', { name: /^Remove$/ }).click();
		await page.getByRole('button', { name: /Keep this file/ }).click();
		await expect.element(page.getByRole('button', { name: /^Remove$/ })).toBeVisible();
		expect(api.calls('DELETE /api/v3/library/tracks/{id}')).toHaveLength(0);

		await page.getByRole('button', { name: /^Remove$/ }).click();
		await expect.element(page.getByRole('button', { name: /Remove file/ })).toBeVisible();
		expect(api.calls('DELETE /api/v3/library/tracks/{id}')).toHaveLength(0);

		await page.getByRole('button', { name: /Remove file/ }).click();
		await expect.poll(() => api.calls('DELETE /api/v3/library/tracks/{id}').length).toBe(1);
		const [call] = api.calls('DELETE /api/v3/library/tracks/{id}');
		expect(call?.params).toEqual({ id: 'f-wrong' });
		expect(call?.query.get('expected_revision')).toBe('6');
	});

	it('asks an admin before removing a file someone else has too', async () => {
		const api = fakeApi({
			'DELETE /api/v3/library/tracks/{id}': ({ params, query }) =>
				query.get('for_everyone') === 'true'
					? { id: params.id, removed_track_ids: [params.id] }
					: apiError(409, 'OTHERS_HAVE_IT', 'Someone else has this music.')
		});
		await renderWithQuery(UnmatchedFilesSection, {
			files: [orphan()],
			albumMbid: 'rg-1',
			albumId: 'local-1',
			canRemove: true
		});
		await page.getByRole('button', { name: /^Remove$/ }).click();
		await page.getByRole('button', { name: /Remove file/ }).click();

		await expect
			.element(page.getByRole('heading', { name: 'Remove for everyone?' }))
			.toBeVisible();
		await expect
			.element(page.getByText(/takes them out of everyone's library/i))
			.toBeVisible();
		await page.getByRole('button', { name: 'Remove for everyone' }).click();
		await expect
			.poll(() =>
				api
					.calls('DELETE /api/v3/library/tracks/{id}')
					.map((call) => call.query.get('for_everyone'))
			)
			.toEqual(['false', 'true']);
	});

	it('offers no removal for a file the status does not list', async () => {
		fakeApi({});
		await renderWithQuery(UnmatchedFilesSection, {
			files: [orphan({ rowRevision: null })],
			albumMbid: 'rg-1',
			albumId: 'local-1',
			canRemove: true
		});
		await expect.element(page.getByText(/Arrival in Ashford/)).toBeVisible();
		expect(page.getByRole('button', { name: /^Remove$/ }).elements()).toHaveLength(0);
	});
});

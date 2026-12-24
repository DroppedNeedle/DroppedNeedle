import { flushSync } from 'svelte';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import DropImportMatchModal from './DropImportMatchModal.svelte';

const SEARCH = 'GET /api/v3/search/{bucket}';
type Page = RouteData<typeof SEARCH>;

function answer(status: Page['status'], titles: string[] = []): Page {
	return {
		bucket: 'albums',
		limit: 20,
		offset: 0,
		status,
		results: titles.map((title, index) => ({
			art_missing: true,
			artist: 'Portishead',
			in_library: false,
			place: 'not_held',
			kind: 'album',
			musicbrainz_id: `release-group-${index}`,
			requested: false,
			score: 90,
			title
		}))
	};
}

function openModal() {
	return renderWithQuery(DropImportMatchModal, {
		entryId: 8,
		name: 'Dummy.zip',
		search: 'Dummy',
		fileCount: 11,
		onclose: () => {}
	});
}

beforeEach(() => {
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'Admin',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'admin',
			username_display: 'Admin'
		})
	);
});

describe('the match dialog when MusicBrainz cannot answer', () => {
	it('says the search failed, not that no album exists, and finds the album on Retry', async () => {
		let up = false;
		fakeApi({ [SEARCH]: () => (up ? answer('ok', ['Dummy']) : answer('error')) });
		await openModal();

		await expect
			.element(page.getByText('MusicBrainz album search is temporarily unavailable.'))
			.toBeVisible();
		await expect
			.element(page.getByText('No albums found', { exact: false }))
			.not.toBeInTheDocument();

		up = true;
		await page.getByRole('button', { name: 'Retry' }).click();

		await expect.element(page.getByText('Dummy', { exact: true })).toBeVisible();
		await expect
			.element(page.getByText('MusicBrainz album search is temporarily unavailable.'))
			.not.toBeInTheDocument();
	});

	it('says the search timed out', async () => {
		fakeApi({ [SEARCH]: answer('timeout') });
		await openModal();

		await expect.element(page.getByText('MusicBrainz album search timed out.')).toBeVisible();
		await expect
			.element(page.getByText('No albums found', { exact: false }))
			.not.toBeInTheDocument();
	});

	it('says the search failed when the request itself fails', async () => {
		fakeApi({ [SEARCH]: apiError(503, 'unavailable') });
		await openModal();

		await expect
			.element(page.getByText('MusicBrainz album search is temporarily unavailable.'))
			.toBeVisible();
		await expect
			.element(page.getByText('No albums found', { exact: false }))
			.not.toBeInTheDocument();
	});

	it('lists the library albums under the notice when MusicBrainz failed', async () => {
		fakeApi({ [SEARCH]: answer('error', ['Dummy']) });
		await openModal();

		await expect.element(page.getByText('Dummy', { exact: true })).toBeVisible();
		await expect
			.element(page.getByText('MusicBrainz album search is temporarily unavailable.'))
			.toBeVisible();
	});

	it('still says no albums found when MusicBrainz answered with none', async () => {
		fakeApi({ [SEARCH]: answer('ok') });
		await openModal();

		await expect.element(page.getByText('No albums found', { exact: false })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Retry' })).not.toBeInTheDocument();
	});
});

describe('the match dialog search', () => {
	it('searches once the typing pauses, not on every change', async () => {
		const api = fakeApi({ [SEARCH]: answer('ok', ['Dummy']) });
		await openModal();
		await expect.element(page.getByText('Dummy', { exact: true })).toBeVisible();

		// In one go, so a slow machine cannot pause between two letters.
		const input = page.getByLabelText('Search for an album').element() as HTMLInputElement;
		for (const typed of ['Pri', 'Prin', 'Pride']) {
			input.value = typed;
			input.dispatchEvent(new Event('input', { bubbles: true }));
			flushSync();
		}

		await expect
			.poll(() => api.calls(SEARCH).map((call) => call.query.get('q')))
			.toEqual(['Dummy', 'Pride']);
	});
});

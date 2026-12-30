import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import YourTopPage from './+page.svelte';

const EMPTY_PAGE = {
	items: [],
	offset: 0,
	limit: 10,
	has_more: false,
	label: 'This Week',
	range_key: 'this_week' as const
};

describe('/your-top empty states', () => {
	beforeEach(() => {
		signInAs('user');
	});

	it('prompts to connect ListenBrainz when unlinked and all ranges are empty', async () => {
		fakeApi({
			'GET /api/v3/home/your-top/albums': EMPTY_PAGE,
			'GET /api/v3/me/connections': { connections: [] }
		});
		await renderWithQuery(YourTopPage, {});

		await expect.element(page.getByRole('heading', { name: 'Connect ListenBrainz' })).toBeVisible();
		const cta = page.getByRole('link', { name: 'Connect ListenBrainz' });
		await expect.element(cta).toBeVisible();
		await expect.element(cta).toHaveAttribute('href', '/profile#my-listenbrainz');
		await expect.element(page.getByRole('heading', { name: 'This Week' })).not.toBeInTheDocument();
	});

	it('offers Browse your library when ListenBrainz is linked with zero listens', async () => {
		fakeApi({
			'GET /api/v3/home/your-top/albums': EMPTY_PAGE,
			'GET /api/v3/me/connections': {
				connections: [{ service: 'listenbrainz', enabled: true, username: 'ada' }]
			}
		});
		await renderWithQuery(YourTopPage, {});

		await expect.element(page.getByRole('heading', { name: 'No top albums yet' })).toBeVisible();
		const cta = page.getByRole('link', { name: 'Browse your library' });
		await expect.element(cta).toBeVisible();
		await expect.element(cta).toHaveAttribute('href', '/library/local');
	});
});

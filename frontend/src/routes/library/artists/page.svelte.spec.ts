import { page, userEvent } from 'vitest/browser';
import { expect, it, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import ArtistsPage from './+page.svelte';
import { testPage } from '$lib/test/page.svelte';

it('sorts the server list from a header and follows the chosen column order', async () => {
	testPage.url = new URL('http://localhost/library/artists?layout=list');
	const api = fakeApi({
		'GET /api/v3/library/artists': {
			items: [
				{
					id: 'artist-1',
					name: 'First Artist',
					artist_mbid: null,
					identity_state: 'local_only',
					album_count: 4,
					track_count: 17,
					led_track_count: 17,
					appearance_album_count: 0,
					appearance_track_count: 0,
					date_added: 1_700_000_000,
					my_plays: 27,
					last_played: 1_725_000_000,
					art_missing: true,
					favorite: false,
					disambiguation: null
				}
			],
			total: 1,
			album_artist_total: 1,
			contributor_total: 0,
			next: null
		},
		'GET /api/v3/library/artists/letters': { letters: [{ key: 'F', position: 0, count: 1 }] }
	});
	await renderWithQuery(ArtistsPage, {});

	const list = page.getByRole('table', { name: 'Album artists' });
	const sortMenu = page.getByRole('combobox', { name: 'Sort artists' });
	await expect.element(list.getByRole('link', { name: 'First Artist' })).toBeVisible();
	await expect.element(sortMenu).not.toBeInTheDocument();
	await list.getByRole('button', { name: 'Releases' }).click();
	await expect
		.poll(() => api.calls('GET /api/v3/library/artists').at(-1)?.query.get('sort'))
		.toBe('album_count');
	await expect
		.element(list.getByRole('columnheader', { name: 'Releases' }))
		.toHaveAttribute('aria-sort', 'ascending');

	await page.getByRole('button', { name: 'Columns' }).click();
	await page.getByRole('button', { name: 'Move Date added earlier' }).click();
	await expect.element(list.getByRole('columnheader').nth(1)).toHaveTextContent('Date added');
	await page.getByRole('checkbox', { name: 'Releases' }).click();
	await expect
		.element(list.getByRole('columnheader', { name: 'Releases' }))
		.not.toBeInTheDocument();
	expect(testPage.url.searchParams.get('columns')).toBe('added,plays');
	await expect.element(list.getByRole('cell', { name: '27' })).toBeVisible();
	await page.getByRole('checkbox', { name: 'Last played', exact: true }).click();
	await page.getByRole('checkbox', { name: 'My plays', exact: true }).click();
	const lastPlay = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' }).format(
		1_725_000_000_000
	);
	await expect.element(list.getByRole('cell', { name: lastPlay, exact: true })).toBeVisible();
	await expect
		.element(list.getByRole('columnheader', { name: 'My plays' }))
		.not.toBeInTheDocument();
	expect(api.calls('GET /api/v3/library/artists').at(-1)?.query.get('include_my_plays')).toBe(
		'true'
	);
	await page.getByRole('checkbox', { name: 'My plays', exact: true }).click();
	await page.getByRole('button', { name: 'Columns' }).click();
	await list.getByRole('button', { name: 'My plays' }).click();
	await expect
		.poll(() => {
			const query = api.calls('GET /api/v3/library/artists').at(-1)?.query;
			return [query?.get('sort'), query?.get('include_my_plays')];
		})
		.toEqual(['my_plays', 'true']);
	await page.getByRole('button', { name: 'Columns' }).click();
	await page.getByRole('checkbox', { name: 'Tracks', exact: true }).click();
	await expect.element(list.getByRole('columnheader', { name: 'Tracks' })).toBeVisible();
	await expect.element(list.getByRole('cell', { name: '17', exact: true })).toBeVisible();
	await userEvent.keyboard('{Escape}');
	await page.getByRole('button', { name: 'Show artist grid' }).click();
	await expect.element(sortMenu).toHaveValue('my_plays:asc');
});

import { page } from 'vitest/browser';
import { beforeEach, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { signInAs } from '$lib/test/fixtures';
import { toastStore } from '$lib/stores/toast';
import LabelPage from './LabelPage.svelte';
import LabelSearchResults from './LabelSearchResults.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
const id = '11111111-1111-4111-8111-111111111111';
type Release = RouteData<'GET /api/v3/labels/{label_mbid}/releases'>['items'][number];
const label = { id, name: 'Example Records', country: 'GB', disambiguation: 'UK imprint' };
function release(name: string, local: string | null, place: Release['place']): Release {
	return {
		release_mbid: name,
		release_group_mbid: 'group-one',
		title: name,
		artist_name: 'Example Artist',
		date: '2020',
		country: 'GB',
		release_type: 'EP',
		labels: [{ id, name: label.name, catalog_number: 'EX001' }],
		local_album_id: local,
		place
	};
}

beforeEach(() => {
	signInAs('user');
	toastStore.hide();
});

it('keeps same-name label search results navigable by their separate identities', async () => {
	const other = '22222222-2222-4222-8222-222222222222';
	fakeApi({
		'GET /api/v3/labels': {
			items: [label, { ...label, id: other, country: 'US', disambiguation: 'US imprint' }],
			total: 2,
			next_cursor: null
		}
	});
	await renderWithQuery(LabelSearchResults, { query: 'Example' });
	const links = page.getByRole('link', { name: 'Example Records', exact: true });
	await expect.element(links.nth(0)).toHaveAttribute('href', `/labels/${id}`);
	await expect.element(links.nth(1)).toHaveAttribute('href', `/labels/${other}`);
	await expect.element(page.getByText('GB · UK imprint')).toBeVisible();
});

it('loads every catalogue page before confirmation and adds only unique unowned local albums', async () => {
	const api = fakeApi({
		'GET /api/v3/labels/{label_mbid}': label,
		'GET /api/v3/labels/{label_mbid}/releases': ({ query }) =>
			query.get('cursor') === 'next'
				? {
						items: [
							release('Second EP', 'local-b', 'on_server'),
							release('Other pressing', 'local-a', 'on_server')
						],
						total: 5,
						next_cursor: null
					}
				: {
						items: [
							release('First EP', 'local-a', 'on_server'),
							release('Owned EP', 'local-owned', 'yours'),
							release('Missing EP', null, 'not_held')
						],
						total: 5,
						next_cursor: 'next'
					},
		'POST /api/v3/me/library/albums/held': { added: 2, waiting: 0 }
	});
	await renderWithQuery(LabelPage, { id });
	await expect.element(page.getByRole('heading', { name: label.name, exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Add all available to library' }).click();
	await expect.element(page.getByText(/2 albums can be added from the server/)).toBeVisible();
	await expect
		.element(page.getByRole('link', { name: 'Second EP', exact: true }))
		.not.toBeInTheDocument();
	expect(api.calls('POST /api/v3/me/library/albums/held')).toHaveLength(0);
	await page.getByRole('button', { name: 'Add to library', exact: true }).click();
	await expect.poll(() => api.calls('POST /api/v3/me/library/albums/held').length).toBe(1);
	expect(api.calls('POST /api/v3/me/library/albums/held')[0].body).toEqual({
		album_ids: ['local-a', 'local-b']
	});
});

it('keeps an unreadable next page from producing an incomplete bulk add', async () => {
	const api = fakeApi({
		'GET /api/v3/labels/{label_mbid}': label,
		'GET /api/v3/labels/{label_mbid}/releases': ({ query }) =>
			query.get('cursor')
				? apiError(503, 'SERVICE_UNAVAILABLE')
				: {
						items: [release('First EP', 'local-a', 'on_server')],
						total: 2,
						next_cursor: 'next'
					}
	});
	await renderWithQuery(LabelPage, { id });
	await expect.element(page.getByRole('link', { name: 'First EP', exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Add all available to library' }).click();
	await expect.poll(() => api.calls('GET /api/v3/labels/{label_mbid}/releases').length).toBe(3);
	await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
	expect(api.calls('POST /api/v3/me/library/albums/held')).toHaveLength(0);
});

it('cancels a pending bulk preview when the account changes', async () => {
	let complete!: (page: RouteData<'GET /api/v3/labels/{label_mbid}/releases'>) => void;
	const later = new Promise<RouteData<'GET /api/v3/labels/{label_mbid}/releases'>>((resolve) => {
		complete = resolve;
	});
	const api = fakeApi({
		'GET /api/v3/labels/{label_mbid}': label,
		'GET /api/v3/labels/{label_mbid}/releases': ({ query }) =>
			query.get('cursor')
				? later
				: {
						items: [release('First EP', 'local-a', 'on_server')],
						total: 2,
						next_cursor: 'next'
					}
	});
	await renderWithQuery(LabelPage, { id });
	await expect.element(page.getByRole('link', { name: 'First EP', exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Add all available to library' }).click();
	await expect.poll(() => api.calls('GET /api/v3/labels/{label_mbid}/releases').length).toBe(3);
	signInAs('user', { id: 'another-account' });
	complete({ items: [release('Second EP', 'local-b', 'on_server')], total: 2, next_cursor: null });
	await expect
		.element(page.getByRole('button', { name: 'Add all available to library' }))
		.not.toBeDisabled();
	await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
	expect(api.calls('POST /api/v3/me/library/albums/held')).toHaveLength(0);
});

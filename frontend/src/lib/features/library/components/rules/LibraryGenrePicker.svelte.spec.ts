import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import LibraryGenrePicker from './LibraryGenrePicker.svelte';

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Someone',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'someone',
			username_display: 'Someone'
		})
	);
});

describe('LibraryGenrePicker', () => {
	it('filters genres accent-insensitively with NFKD and shows empty search copy', async () => {
		const onselect = vi.fn();
		fakeApi({
			'GET /api/v3/library/genres': {
				items: [
					{ name: 'Indie rock', track_count: 12, album_count: 3 },
					{ name: 'Café Rock', track_count: 1, album_count: 1 },
					{ name: 'Zero Tracks', track_count: 0, album_count: 0 }
				]
			}
		});

		await renderWithQuery(LibraryGenrePicker, {
			value: '',
			countKind: 'tracks',
			onselect,
			onclear: vi.fn()
		});

		await expect
			.element(page.getByRole('button', { name: /Indie rock/ }))
			.toHaveTextContent('12 tracks');
		await expect
			.element(page.getByRole('button', { name: /Café Rock/ }))
			.toHaveTextContent('1 track');
		expect(page.getByRole('button', { name: /Zero Tracks/ }).elements()).toHaveLength(0);

		const search = page.getByRole('textbox', { name: 'Search genres' });
		await search.fill('cafe');
		await expect.element(page.getByRole('button', { name: /Café Rock/ })).toBeVisible();
		expect(page.getByRole('button', { name: /Indie rock/ }).elements()).toHaveLength(0);

		await search.fill('no match');
		await expect.element(page.getByText('No matching genres.')).toBeVisible();

		await search.fill('cafe');
		await page.getByRole('button', { name: /Café Rock/ }).click();
		expect(onselect).toHaveBeenCalledWith('Café Rock');
	});

	it('uses album counts, hides zero-album genres, and sorts by album_count desc then name', async () => {
		fakeApi({
			'GET /api/v3/library/genres': {
				items: [
					{ name: 'Single Track Only', track_count: 40, album_count: 0 },
					{ name: 'Shoegaze', track_count: 25, album_count: 1 },
					{ name: 'Post-punk', track_count: 18, album_count: 3 },
					{ name: 'Ambient', track_count: 12, album_count: 3 }
				]
			}
		});

		await renderWithQuery(LibraryGenrePicker, {
			value: '',
			countKind: 'albums',
			onselect: vi.fn(),
			onclear: vi.fn()
		});

		await expect
			.element(page.getByRole('button', { name: /Ambient/ }))
			.toHaveTextContent('3 albums');
		await expect
			.element(page.getByRole('button', { name: /Shoegaze/ }))
			.toHaveTextContent('1 album');
		expect(page.getByRole('button', { name: /Single Track Only/ }).elements()).toHaveLength(0);

		const listItems = page.getByRole('listitem').elements();
		expect(listItems.map((el) => el.textContent?.replace(/\s+/g, ' ').trim())).toEqual([
			'Ambient 3 albums',
			'Post-punk 3 albums',
			'Shoegaze 1 album'
		]);
	});

	it('renders NameTag for a pre-selected genre even when absent from the library and clears on remove', async () => {
		const onclear = vi.fn();
		const api = fakeApi({
			'GET /api/v3/library/genres': {
				items: [{ name: 'Jazz', track_count: 5, album_count: 1 }]
			}
		});

		await renderWithQuery(LibraryGenrePicker, {
			value: 'Removed Genre',
			countKind: 'tracks',
			onselect: vi.fn(),
			onclear
		});

		await expect.element(page.getByText('Removed Genre')).toBeVisible();
		expect(api.calls('GET /api/v3/library/genres')).toHaveLength(0);

		await page.getByRole('button', { name: 'Remove Removed Genre' }).click();
		expect(onclear).toHaveBeenCalledOnce();
	});

	it('shows error state with Retry and recovers on refetch', async () => {
		let fail = true;
		const api = fakeApi({
			'GET /api/v3/library/genres': () => {
				if (fail) {
					fail = false;
					return apiError(500, 'INTERNAL', 'Database busy');
				}
				return {
					items: [{ name: 'Electronic', track_count: 8, album_count: 2 }]
				};
			}
		});

		await renderWithQuery(LibraryGenrePicker, {
			value: '',
			countKind: 'tracks',
			onselect: vi.fn(),
			onclear: vi.fn()
		});

		await expect.element(page.getByText("Couldn't load genres.")).toBeVisible();
		await page.getByRole('button', { name: 'Retry' }).click();

		await expect
			.element(page.getByRole('button', { name: /Electronic/ }))
			.toHaveTextContent('8 tracks');
		expect(api.calls('GET /api/v3/library/genres')).toHaveLength(2);
	});

	it('shows empty state when the library has no eligible genres for the countKind', async () => {
		fakeApi({
			'GET /api/v3/library/genres': {
				items: [{ name: 'Singles', track_count: 3, album_count: 0 }]
			}
		});

		await renderWithQuery(LibraryGenrePicker, {
			value: '',
			countKind: 'albums',
			onselect: vi.fn(),
			onclear: vi.fn()
		});

		await expect.element(page.getByText('No genres in your library yet.')).toBeVisible();
	});
});

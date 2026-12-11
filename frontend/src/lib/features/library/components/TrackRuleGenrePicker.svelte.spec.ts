import { afterEach, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import TrackRuleGenrePicker from './TrackRuleGenrePicker.svelte';

afterEach(() => authStore.clear());

it('finds library genres by name, shows counts, and keeps a saved genre selected', async () => {
	authStore.setUser(
		toAuthUser({
			id: 'listener',
			username: 'listener',
			username_display: 'Listener',
			display_name: 'Listener',
			role: 'user',
			email: null,
			avatar_url: null
		})
	);
	fakeApi({
		'GET /api/v3/library/genres': {
			items: [
				{ name: 'Rock', track_count: 12, album_count: 3 },
				{ name: 'Bóssa Nova', track_count: 7, album_count: 2 },
				{ name: 'Jazz', track_count: 3, album_count: 1 }
			]
		}
	});
	const onSelect = vi.fn();
	await renderWithQuery(TrackRuleGenrePicker, { value: 'jazz', onSelect });
	const select = page.getByRole('combobox', { name: 'Genre', exact: true });

	await expect.element(select).toHaveValue('Jazz');
	await page.getByRole('searchbox', { name: 'Search library genres' }).fill('bossa');
	await expect
		.element(select.getByRole('option', { name: 'Bóssa Nova · 7 tracks' }))
		.toBeInTheDocument();
	await expect
		.element(select.getByRole('option', { name: 'Rock · 12 tracks' }))
		.not.toBeInTheDocument();
	await expect.element(select).toHaveValue('Jazz');
	await userEvent.selectOptions(select, 'Bóssa Nova');
	expect(onSelect).toHaveBeenCalledWith('Bóssa Nova');
});

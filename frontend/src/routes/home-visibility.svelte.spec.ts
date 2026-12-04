import { page } from 'vitest/browser';
import { expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import Home from './+page.svelte';

it('leaves the Customise link when all Home content is turned off', async () => {
	const api = fakeApi({
		'GET /api/v3/me/section-prefs': {
			pages: {
				home: [
					'recently_added',
					'your_music_card',
					'import_card',
					'now_playing_card',
					'discover_preview_card',
					'year_in_review_card',
					'setup_cards'
				].map((key) => ({
					key,
					title: key,
					description: '',
					zone: 'Home cards',
					available: true,
					turned_off: false,
					enabled: false
				}))
			}
		},
		'GET /api/v3/home': {
			sections: [
				{
					key: 'recently_added',
					zone: 'for_you',
					content: {
						shape: 'shelf',
						shelf: { title: 'Old cached shelf', type: 'albums', items: [] }
					}
				}
			],
			service_prompts: [],
			genre_artwork: {},
			genre_artwork_schema_version: '',
			refreshing: false
		}
	});
	await renderWithQuery(Home, {});

	await expect.poll(() => api.calls('GET /api/v3/me/section-prefs').length).toBe(1);
	await expect.element(page.getByRole('link', { name: 'Customise' })).toBeVisible();
	await expect
		.element(page.getByText('Discover music, explore your library', { exact: false }))
		.not.toBeInTheDocument();
	await expect.element(page.getByText('Old cached shelf')).not.toBeInTheDocument();
	expect(api.calls('GET /api/v3/library/stats')).toHaveLength(0);
});

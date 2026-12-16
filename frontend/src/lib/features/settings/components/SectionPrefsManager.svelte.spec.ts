import { page } from 'vitest/browser';
import { expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SectionPrefsManager from './SectionPrefsManager.svelte';

const pref = (key: string, enabled: boolean, available = true) => ({
	key,
	title: key,
	description: '',
	zone: 'Your library',
	available,
	turned_off: false,
	enabled
});

it('counts only the switches a person can use', async () => {
	fakeApi({
		'GET /api/v3/me/section-prefs': {
			pages: {
				discover: [
					pref('weekly_set', true),
					pref('daily_mixes', false),
					pref('sound_bench', true, false)
				]
			}
		}
	});
	await renderWithQuery(SectionPrefsManager, {
		block: 'discover-sections',
		page: 'discover',
		title: 'Discover',
		description: ''
	});

	await expect.element(page.getByText('1 of 2 sections shown')).toBeVisible();
});

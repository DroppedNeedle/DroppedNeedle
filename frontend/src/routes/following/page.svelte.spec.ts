import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { Concert } from '$lib/features/following/queries/types';

import FollowingPage from './+page.svelte';
import EventsPage from './events/+page.svelte';

const JAMBASE = 'https://www.jambase.com/';

const gig: Concert = {
	artist_mbid: '10adbe5e-0000-4000-8000-000000000082',
	artist_name: 'Floating Points',
	city: 'London',
	country_code: 'GB',
	distance_km: 3.2,
	event_name: 'Floating Points live',
	local_date: '2027-03-14',
	matched_city: 'London',
	source: 'jambase',
	source_event_id: 'jambase:1',
	status: 'scheduled',
	ticket_url: null,
	venue_name: 'Printworks'
};

const concerts = { configured: true, total: 1, items: [gig] };

describe('the JamBase credit', () => {
	it('shows on the events page when a listed gig comes from JamBase', async () => {
		fakeApi({
			'GET /api/v3/following/concerts': concerts,
			'GET /api/v3/following/concerts/cities': {
				items: [{ city_name: 'London', latitude: 51.5, longitude: -0.12, radius_km: 32 }]
			},
			'POST /api/v3/following/concerts/seen': undefined
		});
		await renderWithQuery(EventsPage, {});

		const credit = page.getByRole('link', { name: 'JamBase', exact: true });
		await expect.element(credit).toHaveAttribute('href', JAMBASE);
		await expect.element(credit).toHaveAttribute('target', '_blank');
		await expect.element(page.getByText('Concert data by')).toBeVisible();
	});

	it("shows in the hub's Coming up panel, above the panel's own link", async () => {
		fakeApi({
			'GET /api/v3/following/artists': { artists: [] },
			'GET /api/v3/following/new-releases/recent': { items: [], total: 0 },
			'GET /api/v3/following/concerts': concerts
		});
		await renderWithQuery(FollowingPage, {});

		const credit = page
			.getByRole('region', { name: /Coming up/ })
			.getByRole('link', { name: 'JamBase', exact: true });
		await expect.element(credit).toHaveAttribute('href', JAMBASE);

		const link = credit.element() as HTMLElement;
		link.scrollIntoView({ block: 'center' });
		const box = link.getBoundingClientRect();
		expect(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2)).toBe(link);
	});
});

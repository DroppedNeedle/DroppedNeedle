import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import NewReleasesPage from './+page.svelte';

const RG_RELEASED = '11111111-1111-4111-8111-111111111111';
const RG_EXACT = '22222222-2222-4222-8222-222222222222';
const RG_PARTIAL = '33333333-3333-4333-8333-333333333333';
const RG_PERSISTED = '44444444-4444-4444-8444-444444444444';
const ARTIST_ID = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';

function futureIsoDays(daysFromNow: number): string {
	const d = new Date(Date.now() + daysFromNow * 86_400_000);
	const y = d.getUTCFullYear();
	const m = String(d.getUTCMonth() + 1).padStart(2, '0');
	const day = String(d.getUTCDate()).padStart(2, '0');
	return `${y}-${m}-${day}`;
}

beforeEach(() => {
	localStorage.clear();
	window.history.replaceState({}, '', '/following/new-releases');
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Tris',
			role: 'trusted',
			email: null,
			avatar_url: null,
			username: 'tris',
			username_display: 'Tris'
		})
	);
});

afterEach(() => {
	vi.restoreAllMocks();
});

describe('/following/new-releases Released & Upcoming radar', () => {
	it('switches to Upcoming, hides Time period, renders honest exact/partial stamps, and persists Pre-request state', async () => {
		const in12Days = futureIsoDays(12);
		const in25Days = futureIsoDays(25);
		const api = fakeApi({
			'POST /api/v3/following/new-releases/seen': { count: 0 },
			'GET /api/v3/following/new-releases/recent': ({ query }) => {
				if (query.get('window') === 'upcoming') {
					return {
						items: [
							{
								release_group_mbid: RG_EXACT,
								title: 'Exact Drop',
								artist_name: 'Lumen',
								artist_mbid: ARTIST_ID,
								primary_type: 'Album',
								first_release_date: in12Days,
								in_library: false,
								place: 'not_held',
								local_album_id: null
							},
							{
								release_group_mbid: RG_PARTIAL,
								title: 'Autumn Tape',
								artist_name: 'Lumen',
								artist_mbid: ARTIST_ID,
								primary_type: 'Album',
								first_release_date: '2029-11',
								in_library: false,
								place: 'not_held',
								local_album_id: null
							},
							{
								release_group_mbid: RG_PERSISTED,
								title: 'Already Scheduled LP',
								artist_name: 'Lumen',
								artist_mbid: ARTIST_ID,
								primary_type: 'Album',
								first_release_date: in25Days,
								in_library: false,
								place: 'not_held',
								local_album_id: null
							}
						],
						total: 3
					};
				}
				return {
					items: [
						{
							release_group_mbid: RG_RELEASED,
							title: 'Out Now',
							artist_name: 'Lumen',
							artist_mbid: ARTIST_ID,
							primary_type: 'Album',
							first_release_date: '2025-05-01',
							in_library: false,
							place: 'not_held',
							local_album_id: null
						}
					],
					total: 1
				};
			},
			'GET /api/v3/requests/active': {
				count: 1,
				items: [
					{
						musicbrainz_id: RG_PERSISTED,
						artist_name: 'Lumen',
						album_title: 'Already Scheduled LP',
						requested_at: 1_700_000_000,
						status: 'queued',
						waiting_reason: 'scheduled_for_release',
						scheduled_for: in25Days,
						request_kind: 'album',
						origin: 'user',
						user_id: 'user-1',
						requester_count: 0
					}
				]
			},
			'POST /api/v3/requests/albums': {
				success: true,
				message: `Scheduled for ${in12Days}`,
				musicbrainz_id: RG_EXACT,
				status: 'queued',
				place: null,
				scheduled_for: in12Days
			}
		});

		await renderWithQuery(NewReleasesPage, {});

		await expect.element(page.getByText('Out Now')).toBeVisible();
		await expect.element(page.getByLabelText('Time period')).toBeVisible();

		await page.getByRole('tab', { name: /Upcoming/ }).click();

		await expect.element(page.getByLabelText('Time period')).not.toBeInTheDocument();
		await expect.element(page.getByText('Exact Drop')).toBeVisible();
		await expect.element(page.getByText(/IN 12 DAYS/)).toBeVisible();
		await expect.element(page.getByText('NOV 2029 · MONTH TBA')).toBeVisible();
		await expect.element(page.getByText('NOV 1')).not.toBeInTheDocument();

		// Persisted active scheduled request already renders Scheduled chip.
		await expect.element(page.getByText(/Scheduled\s*·/i).first()).toBeVisible();

		// Only the soonest unrequested Upcoming tile uses the primary filled CTA;
		// subsequent unrequested tiles stay outline so the grid never shouts.
		const preRequestButtons = page.getByRole('button', { name: 'Pre-request' }).elements();
		expect(preRequestButtons).toHaveLength(2);
		expect(preRequestButtons[0]?.className).toContain('dn-btn-action');
		expect(preRequestButtons[1]?.className).toContain('dn-btn-outline');

		// Pre-request sends release_date and transitions immediately to Scheduled chip.
		await page.getByRole('button', { name: 'Pre-request' }).first().click();
		await expect.poll(() => api.calls('POST /api/v3/requests/albums').length).toBe(1);
		expect(api.calls('POST /api/v3/requests/albums')[0]?.body).toMatchObject({
			musicbrainz_id: RG_EXACT,
			release_date: in12Days
		});
		await expect.poll(() => page.getByText(/Scheduled\s*·/i).elements().length).toBe(2);
	});

	it('renders the Upcoming empty state and retryable error state', async () => {
		window.history.replaceState({}, '', '/following/new-releases?tab=upcoming');
		let failUpcoming = true;
		fakeApi({
			'POST /api/v3/following/new-releases/seen': { count: 0 },
			'GET /api/v3/requests/active': { count: 0, items: [] },
			'GET /api/v3/following/new-releases/recent': ({ query }) => {
				if (query.get('window') === 'upcoming' && failUpcoming) {
					throw apiError(500, 'SERVER_ERROR', 'Database busy');
				}
				return { items: [], total: 0 };
			}
		});

		await renderWithQuery(NewReleasesPage, {});

		await expect.element(page.getByRole('button', { name: /Try again/i })).toBeVisible();
		failUpcoming = false;
		await page.getByRole('button', { name: /Try again/i }).click();

		await expect.element(page.getByText('Nothing on the horizon')).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Your Artists' })).toBeVisible();
	});
});

import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { queryClient } from '$lib/queries/QueryClient';

import { formatShareDate } from '$lib/features/profile/queries/shares.svelte';
import ProfileShareLinks from './ProfileShareLinks.svelte';

type Shares = RouteData<'GET /api/v3/me/shares'>;

const SHARE: Shares['shares'][number] = {
	id: 7,
	url: null,
	path: '/share/7?sig=abc',
	title: 'Glass Weather',
	song_count: 1,
	created_at: Date.UTC(2026, 10, 1),
	expires_at: Date.UTC(2027, 10, 1),
	last_visited_at: null,
	visit_count: 2
};

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Someone',
			role: 'trusted',
			email: null,
			avatar_url: null,
			username: 'someone',
			username_display: 'Someone'
		})
	);
});

describe('ProfileShareLinks', () => {
	it('lists the links and deletes one after a confirm', async () => {
		let shares = [SHARE];
		const api = fakeApi({
			'GET /api/v3/me/shares': () => ({ can_share: true, max_days: 365, shares }),
			'DELETE /api/v3/me/shares/{share_id}': () => {
				shares = [];
			}
		});
		await renderWithQuery(ProfileShareLinks, {}, { client: queryClient });

		// The list folds away once it holds a link.
		await page.getByRole('button', { name: /Share links/ }).click();
		await expect.element(page.getByText('Glass Weather')).toBeVisible();
		await expect.element(page.getByText(formatShareDate(SHARE.created_at))).toBeVisible();
		await expect.element(page.getByText(formatShareDate(SHARE.expires_at))).toBeVisible();
		await page.getByRole('button', { name: 'Delete the link to Glass Weather' }).click();
		await page.getByRole('button', { name: 'Delete', exact: true }).click();
		await expect.element(page.getByText(/No share links yet/)).toBeVisible();
		expect(api.calls('DELETE /api/v3/me/shares/{share_id}')[0]?.params.share_id).toBe('7');
	});

	it('names a link with no title "Shared songs"', async () => {
		fakeApi({
			'GET /api/v3/me/shares': { can_share: true, max_days: 365, shares: [{ ...SHARE, title: '' }] }
		});
		await renderWithQuery(ProfileShareLinks, {});
		await page.getByRole('button', { name: /Share links/ }).click();
		await expect
			.element(page.getByRole('button', { name: 'Copy the link to Shared songs' }))
			.toBeVisible();
	});

	it('shows nothing to someone who may not share and has no links', async () => {
		const api = fakeApi({
			'GET /api/v3/me/shares': { can_share: false, max_days: 365, shares: [] }
		});
		await renderWithQuery(ProfileShareLinks, {});
		await expect.poll(() => api.calls('GET /api/v3/me/shares').length).toBe(1);
		await expect.element(page.getByText('Share links')).not.toBeInTheDocument();
	});
});

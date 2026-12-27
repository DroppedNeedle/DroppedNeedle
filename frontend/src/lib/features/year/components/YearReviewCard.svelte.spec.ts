import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import YearReviewCard from './YearReviewCard.svelte';

beforeEach(() => {
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'listener-1',
			display_name: 'Listener',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'listener',
			username_display: 'Listener'
		})
	);
});

describe('YearReviewCard summary read', () => {
	it('renders plays, hours, and ListenBrainz label from the years summary without fetching the full review', async () => {
		const year = new Date().getFullYear();
		const api = fakeApi({
			'GET /api/v3/me/year-in-review': {
				zone: 'UTC',
				has_imported_listens: true,
				listens_enabled: true,
				years: [
					{
						year,
						plays: 42,
						state: 'complete',
						listened_ms: 4 * 3_600_000,
						includes_listens: true
					}
				]
			}
		});

		await renderWithQuery(YearReviewCard, {});

		await expect.element(page.getByText(String(year))).toBeVisible();
		await expect.element(page.getByText('Your year')).toBeVisible();
		await expect
			.element(page.getByText('42 plays · 4 library hours · with ListenBrainz'))
			.toBeVisible();
		expect(api.calls('GET /api/v3/me/year-in-review')).toHaveLength(1);
		expect(api.calls('GET /api/v3/me/year-in-review/{year}')).toHaveLength(0);
	});

	it('omits hours while below the review minimum', async () => {
		const year = new Date().getFullYear();
		const api = fakeApi({
			'GET /api/v3/me/year-in-review': {
				zone: 'UTC',
				has_imported_listens: false,
				listens_enabled: false,
				years: [
					{
						year,
						plays: 5,
						state: 'too_few_plays',
						listened_ms: 2 * 3_600_000,
						includes_listens: false
					}
				]
			}
		});

		await renderWithQuery(YearReviewCard, {});

		await expect.element(page.getByText('Your year so far')).toBeVisible();
		await expect.element(page.getByText('5 plays')).toBeVisible();
		expect(api.calls('GET /api/v3/me/year-in-review/{year}')).toHaveLength(0);
	});
});

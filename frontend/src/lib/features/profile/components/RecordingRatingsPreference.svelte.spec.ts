import { page } from 'vitest/browser';
import { expect, it, onTestFinished } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import RecordingRatingsPreference from './RecordingRatingsPreference.svelte';

it('loads and updates the current account’s recording rating preference', async () => {
	authStore.setUser(
		toAuthUser({
			id: 'listener',
			display_name: 'Listener',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'listener',
			username_display: 'Listener'
		})
	);
	onTestFinished(() => authStore.clear());
	const put = 'PUT /api/v3/me/recording-ratings' as const;
	const api = fakeApi({
		'GET /api/v3/me/recording-ratings': { enabled: false },
		[put]: { enabled: true }
	});
	await renderWithQuery(RecordingRatingsPreference, {});
	const setting = page.getByRole('checkbox', { name: 'Share my ratings across recording copies' });
	await expect.element(setting).toBeEnabled();
	await expect.element(setting).not.toBeChecked();
	await setting.click();
	await expect.poll(() => api.calls(put)[0]?.body).toEqual({ enabled: true });
	await expect.element(setting).toBeChecked();
});

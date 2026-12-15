import { page } from 'vitest/browser';
import { expect, it, onTestFinished } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import EqualizerAssignmentDialog from './EqualizerAssignmentDialog.svelte';

it('replaces only the assignment for the selected library item', async () => {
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
	const target = { scope: 'album', value: 'album-one' } as const;
	const independent = { scope: 'playlist', value: 'playlist-one' } as const;
	const warm = {
		id: 'warm',
		name: 'Warm',
		gains_db: Array(10).fill(2),
		targets: [target, independent]
	};
	const bright = { id: 'bright', name: 'Bright', gains_db: Array(10).fill(3) };
	const put = 'PUT /api/v3/me/equalizer-presets' as const;
	const api = fakeApi({
		'GET /api/v3/me/equalizer-presets': { presets: [warm, bright], revision: 'one' },
		[put]: ({ body }) => ({
			...(body as RouteData<'GET /api/v3/me/equalizer-presets'>),
			revision: 'two'
		})
	});
	await renderWithQuery(EqualizerAssignmentDialog, {
		name: 'First Album',
		target,
		onclose: () => {}
	});
	const selector = page.getByRole('combobox', { name: 'Saved preset' });
	await expect.element(selector).toHaveValue('warm');
	await selector.selectOptions('bright');
	await page.getByRole('button', { name: 'Save assignment' }).click();
	await expect
		.poll(() => api.calls(put)[0]?.body)
		.toEqual({
			revision: 'one',
			presets: [
				{ ...warm, targets: [independent] },
				{ ...bright, targets: [target] }
			]
		});
});

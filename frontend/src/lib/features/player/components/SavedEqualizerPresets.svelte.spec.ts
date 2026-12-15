import { QueryClient } from '@tanstack/svelte-query';
import { expect, it, onTestFinished } from 'vitest';
import { page } from 'vitest/browser';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { eqStore } from '../state/eq.svelte';
import SavedEqualizerPresets from './SavedEqualizerPresets.svelte';

function signIn() {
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
}

it('applies a saved account curve and saves the current curve at the read revision', async () => {
	signIn();
	const existing = {
		id: '00000000-0000-4000-8000-000000000001',
		name: 'Warm',
		gains_db: Array(10).fill(2)
	};
	const saveRoute = 'PUT /api/v3/me/equalizer-presets' as const;
	const api = fakeApi({
		'GET /api/v3/me/equalizer-presets': { revision: 'first', presets: [existing] },
		'GET /api/v3/library/genres': {
			items: [
				{ name: 'Jazz', album_count: 1, track_count: 4 },
				{ name: 'Rock', album_count: 2, track_count: 7 }
			]
		},
		[saveRoute]: ({ body }) => ({
			...(body as RouteData<'GET /api/v3/me/equalizer-presets'>),
			revision: 'second'
		})
	});
	try {
		await renderWithQuery(SavedEqualizerPresets, { locked: false });
		const picker = page.getByRole('combobox', { name: 'Saved equalizer preset' });
		await picker.selectOptions(existing.id);
		await page.getByRole('button', { name: 'Apply' }).click();
		expect(eqStore.gains).toEqual(existing.gains_db);

		await page.getByRole('textbox', { name: 'New equalizer preset name' }).fill('Desk');
		await page.getByRole('button', { name: 'Save current curve' }).click();
		await expect.element(picker.getByRole('option', { name: 'Desk' })).toBeInTheDocument();
		expect(api.calls(saveRoute)[0]?.body).toEqual({
			revision: 'first',
			presets: [existing, { id: expect.any(String), name: 'Desk', gains_db: existing.gains_db }]
		});
		await picker.selectOptions(existing.id);
		await page.getByRole('button', { name: 'Adaptive assignments' }).click();
		await page.getByRole('combobox', { name: 'Apply preset to' }).selectOptions('genre');
		await page.getByRole('searchbox', { name: 'Search library genres' }).fill('jaz');
		const genres = page.getByRole('combobox', { name: 'Genre', exact: true });
		await expect
			.element(genres.getByRole('option', { name: 'Jazz · 4 tracks' }))
			.toBeInTheDocument();
		await expect
			.element(genres.getByRole('option', { name: 'Rock · 7 tracks' }))
			.not.toBeInTheDocument();
		await genres.selectOptions('Jazz');
		await page.getByRole('spinbutton', { name: 'Genre priority' }).fill('5');
		await page.getByRole('button', { name: 'Assign', exact: true }).click();
		await expect
			.poll(() => api.calls(saveRoute)[1]?.body)
			.toMatchObject({
				revision: 'second',
				presets: [
					{ ...existing, targets: [{ scope: 'genre', value: { name: 'Jazz', priority: 5 } }] },
					{ name: 'Desk' }
				]
			});
	} finally {
		eqStore.resetToFlat();
		authStore.clear();
	}
});

it('reloads a committed revision when the preset pane closes before its save response', async () => {
	signIn();
	const client = new QueryClient({ defaultOptions: { queries: { staleTime: 60_000 } } });
	const read = 'GET /api/v3/me/equalizer-presets';
	const write = 'PUT /api/v3/me/equalizer-presets';
	let server: RouteData<typeof read> = { revision: 'before', presets: [] };
	const response = Promise.withResolvers<never>();
	const committed = Promise.withResolvers<AbortSignal | undefined>();
	const transport = fakeApi({
		[read]: () => server,
		[write]: ({ body, signal }) => {
			server = { ...(body as RouteData<typeof read>), revision: 'committed' };
			signal?.addEventListener('abort', () => response.reject(signal.reason), { once: true });
			committed.resolve(signal);
			return response.promise;
		}
	});
	onTestFinished(() => {
		authStore.clear();
	});
	const pane = await renderWithQuery(SavedEqualizerPresets, { locked: false }, { client });
	await page.getByRole('textbox', { name: 'New equalizer preset name' }).fill('Desk');
	await page.getByRole('button', { name: 'Save current curve' }).click();
	const signal = await committed.promise;
	pane.unmount();
	await expect.poll(() => signal?.aborted).toBe(true);
	await expect.poll(() => client.isMutating()).toBe(0);

	await renderWithQuery(SavedEqualizerPresets, { locked: false }, { client });
	const picker = page.getByRole('combobox', { name: 'Saved equalizer preset' });
	await expect.element(picker.getByRole('option', { name: 'Desk' })).toBeInTheDocument();
	expect(transport.calls(read)).toHaveLength(2);
});

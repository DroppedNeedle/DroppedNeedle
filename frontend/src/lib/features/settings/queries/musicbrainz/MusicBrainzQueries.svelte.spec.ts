import { createQuery } from '@tanstack/svelte-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { queryClient } from '$lib/queries/QueryClient';
import {
	getMusicBrainzSourceScope,
	resetMusicBrainzSourceScope,
	subscribeMusicBrainzSourceScope
} from '$lib/queries/musicbrainz/sourceScope.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import { createSaveMusicBrainzSettingsMutation } from './MusicBrainzMutations.svelte';
import { getMusicBrainzSettingsQuery } from './MusicBrainzQueries.svelte';
import { MusicBrainzQueryKeyFactory } from './MusicBrainzQueryKeyFactory';
import type { MusicBrainzSettingsResponse, MusicBrainzSettingsUpdate } from './types';

type SettingsWire = RouteData<'GET /api/v3/settings/musicbrainz'>;

const scopeStorageKey = (userId: string) =>
	`droppedneedle:musicbrainz-source:${encodeURIComponent(userId)}`;

function persistScope(
	userId: string,
	sourceMode: string,
	sourceId: string,
	generation: number
): void {
	localStorage.setItem(
		scopeStorageKey(userId),
		JSON.stringify({ sourceMode, sourceId, generation })
	);
}

const settings: MusicBrainzSettingsResponse = {
	source_mode: 'official',
	api_url: 'https://musicbrainz.org/ws/2',
	rate_limit: 1,
	community_acknowledged: null,
	selected_source_mode: 'brainzmash',
	source_id: 'official-source',
	generation: 1,
	pending_brainzmash: null
};

const update: MusicBrainzSettingsUpdate = {
	source_mode: 'brainzmash',
	api_url: null,
	rate_limit: 1,
	community_acknowledged: null
};

function wire(value: MusicBrainzSettingsResponse): SettingsWire {
	return value as unknown as SettingsWire;
}

function reset(): void {
	localStorage.clear();
	queryClient.clear();
	authStore.clear();
	resetMusicBrainzSourceScope();
}

beforeEach(reset);

afterEach(() => {
	vi.restoreAllMocks();
	authStore.clear();
});

describe('getMusicBrainzSettingsQuery', () => {
	it('uses the registry endpoint and updates source scope', async () => {
		const api = fakeApi({
			'GET /api/v3/settings/musicbrainz': wire({
				...settings,
				source_id: 'source-a'
			})
		});

		const { result } = await mountQueryHook(() => getMusicBrainzSettingsQuery(), {
			client: queryClient
		});
		await vi.waitFor(() => expect(result.isSuccess).toBe(true));

		expect(api.calls('GET /api/v3/settings/musicbrainz')).toHaveLength(1);
		expect(queryClient.getQueryData(MusicBrainzQueryKeyFactory.settings(null))).toMatchObject({
			source_id: 'source-a'
		});
	});

	it('publishes a read source only while the user who asked is signed in', async () => {
		{
			// Does not publish a response to a different active user.
			reset();
			persistScope('user-b', 'community', 'community-b', 9);
			const gateA = Promise.withResolvers<SettingsWire>();
			const gateB = Promise.withResolvers<SettingsWire>();
			let calls = 0;
			const api = fakeApi({
				'GET /api/v3/settings/musicbrainz': () => {
					calls += 1;
					return calls === 1 ? gateA.promise : gateB.promise;
				}
			});

			signInAs('admin', { id: 'user-a' });
			const mounted = await mountQueryHook(() => getMusicBrainzSettingsQuery(), {
				client: queryClient
			});
			// Keep user-a's query observed across the user switch so TanStack Query does not
			// cancel it before queryFn reaches its active-user scope guard.
			const keepObserved = await mountQueryHook(
				() =>
					createQuery(() => ({
						queryKey: MusicBrainzQueryKeyFactory.settings('user-a'),
						enabled: false
					})),
				{ client: queryClient }
			);
			const onScopeChange = vi.fn();
			const unsubscribe = subscribeMusicBrainzSourceScope(onScopeChange);
			try {
				await vi.waitFor(() =>
					expect(api.calls('GET /api/v3/settings/musicbrainz')).toHaveLength(1)
				);

				signInAs('admin', { id: 'user-b' });
				onScopeChange.mockClear();
				gateA.resolve(wire({ ...settings, source_id: 'source-a' }));
				await vi.waitFor(() =>
					expect(
						queryClient.getQueryData(MusicBrainzQueryKeyFactory.settings('user-a'))
					).toMatchObject({
						source_id: 'source-a'
					})
				);

				expect(onScopeChange).not.toHaveBeenCalled();
				expect(localStorage.getItem(scopeStorageKey('user-a'))).toBeNull();
				expect(getMusicBrainzSourceScope()).toEqual({
					userId: 'user-b',
					sourceMode: 'community',
					sourceId: 'community-b',
					generation: 9
				});
				expect(localStorage.getItem(scopeStorageKey('user-b'))).toBe(
					JSON.stringify({ sourceMode: 'community', sourceId: 'community-b', generation: 9 })
				);
			} finally {
				unsubscribe();
				keepObserved.unmount();
				mounted.unmount();
				gateB.resolve(
					wire({
						...settings,
						source_mode: 'community',
						source_id: 'community-b',
						generation: 9
					})
				);
			}
		}

		{
			// Publishes a response when the initiating user remains active.
			reset();
			fakeApi({
				'GET /api/v3/settings/musicbrainz': wire({ ...settings, source_id: 'source-a' })
			});
			signInAs('admin', { id: 'user-a' });
			const mounted = await mountQueryHook(() => getMusicBrainzSettingsQuery(), {
				client: queryClient
			});
			await vi.waitFor(() => expect(mounted.result.isSuccess).toBe(true));

			expect(getMusicBrainzSourceScope()).toEqual({
				userId: 'user-a',
				sourceMode: 'official',
				sourceId: 'source-a',
				generation: 1
			});
			expect(localStorage.getItem(scopeStorageKey('user-a'))).toBe(
				JSON.stringify({ sourceMode: 'official', sourceId: 'source-a', generation: 1 })
			);
			mounted.unmount();
		}
	});
});

describe('MusicBrainz settings mutations', () => {
	it('publishes a saved source only while the user who saved it is signed in', async () => {
		{
			// Does not publish user A response after authentication switches to user B.
			reset();
			persistScope('user-b', 'community', 'community-b', 9);
			const gate = Promise.withResolvers<SettingsWire>();
			const api = fakeApi({
				'PUT /api/v3/settings/musicbrainz': () => gate.promise
			});

			signInAs('admin', { id: 'user-a' });
			const mounted = await mountQueryHook(() => createSaveMusicBrainzSettingsMutation(), {
				client: queryClient
			});

			const pending = mounted.result.mutateAsync(update);
			await vi.waitFor(() => expect(api.calls('PUT /api/v3/settings/musicbrainz')).toHaveLength(1));

			signInAs('admin', { id: 'user-b' });
			gate.resolve(wire(settings));
			await pending;

			expect(api.calls('PUT /api/v3/settings/musicbrainz')[0]?.body).toEqual(update);
			expect(getMusicBrainzSourceScope()).toEqual({
				userId: 'user-b',
				sourceMode: 'community',
				sourceId: 'community-b',
				generation: 9
			});
			expect(localStorage.getItem(scopeStorageKey('user-b'))).toBe(
				JSON.stringify({ sourceMode: 'community', sourceId: 'community-b', generation: 9 })
			);
			expect(
				queryClient.getQueryData(MusicBrainzQueryKeyFactory.settings('user-a'))
			).toBeUndefined();
			mounted.unmount();
		}

		{
			// Publishes and persists a mutation response when the initiating user remains active.
			reset();
			fakeApi({
				'PUT /api/v3/settings/musicbrainz': wire(settings)
			});
			signInAs('admin', { id: 'user-a' });
			const mounted = await mountQueryHook(() => createSaveMusicBrainzSettingsMutation(), {
				client: queryClient
			});

			await mounted.result.mutateAsync(update);

			expect(getMusicBrainzSourceScope()).toEqual({
				userId: 'user-a',
				sourceMode: 'official',
				sourceId: 'official-source',
				generation: 1
			});
			expect(localStorage.getItem(scopeStorageKey('user-a'))).toBe(
				JSON.stringify({ sourceMode: 'official', sourceId: 'official-source', generation: 1 })
			);
			expect(queryClient.getQueryData(MusicBrainzQueryKeyFactory.settings('user-a'))).toMatchObject(
				{
					source_id: 'official-source'
				}
			);
			mounted.unmount();
		}
	});

	it('keeps concurrent mutation responses bound to their initiating users', async () => {
		persistScope('user-b', 'community', 'community-b', 9);
		const gateA = Promise.withResolvers<SettingsWire>();
		const gateB = Promise.withResolvers<SettingsWire>();
		let calls = 0;
		const api = fakeApi({
			'PUT /api/v3/settings/musicbrainz': () => {
				calls += 1;
				return calls === 1 ? gateA.promise : gateB.promise;
			}
		});

		signInAs('admin', { id: 'user-a' });
		const mountedA = await mountQueryHook(() => createSaveMusicBrainzSettingsMutation(), {
			client: queryClient
		});
		const reqA = mountedA.result.mutateAsync(update);
		await vi.waitFor(() => expect(api.calls('PUT /api/v3/settings/musicbrainz')).toHaveLength(1));

		signInAs('admin', { id: 'user-b' });
		const mountedB = await mountQueryHook(() => createSaveMusicBrainzSettingsMutation(), {
			client: queryClient
		});
		const reqB = mountedB.result.mutateAsync(update);
		await vi.waitFor(() => expect(api.calls('PUT /api/v3/settings/musicbrainz')).toHaveLength(2));

		gateA.resolve(wire(settings));
		await reqA;
		expect(queryClient.getQueryData(MusicBrainzQueryKeyFactory.settings('user-a'))).toBeUndefined();

		const userBSettings = { ...settings, source_id: 'source-b', generation: 2 };
		gateB.resolve(wire(userBSettings));
		await reqB;

		expect(getMusicBrainzSourceScope()).toEqual({
			userId: 'user-b',
			sourceMode: 'official',
			sourceId: 'source-b',
			generation: 2
		});
		expect(queryClient.getQueryData(MusicBrainzQueryKeyFactory.settings('user-b'))).toMatchObject({
			source_id: 'source-b',
			generation: 2
		});
		mountedA.unmount();
		mountedB.unmount();
	});

	it('keeps the committed source in memory when persisting the response fails', async () => {
		fakeApi({
			'PUT /api/v3/settings/musicbrainz': wire(settings)
		});
		vi.spyOn(queryClient, 'setQueryData').mockImplementationOnce(() => {
			throw new Error('IndexedDB unavailable');
		});
		signInAs('admin', { id: 'user-a' });
		const mounted = await mountQueryHook(() => createSaveMusicBrainzSettingsMutation(), {
			client: queryClient
		});

		await expect(mounted.result.mutateAsync(update)).resolves.toMatchObject({
			source_id: 'official-source'
		});
		expect(getMusicBrainzSourceScope()).toEqual({
			userId: 'user-a',
			sourceMode: 'official',
			sourceId: 'official-source',
			generation: 1
		});
		mounted.unmount();
	});
});

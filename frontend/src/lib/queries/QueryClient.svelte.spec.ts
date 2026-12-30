import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { entries, get, set } from 'idb-keyval';
import { notifyManager } from '@tanstack/svelte-query';
import { PERSISTER_KEY_PREFIX } from '@tanstack/svelte-query-persist-client';
import { fakeApi, type FakeRoutes } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import { clearPersistedQueryCache } from './IndexedDbPersister.svelte';
import { anyArtistChanged, applyEffects, createAppMutation } from './effects';
import { createRevokeSessionMutation } from '$lib/features/profile/queries/sessions.svelte';
import { createSourcePlaylistImportMutation } from '$lib/features/remote-library/queries/source-playlists.svelte';
import { createCancelRequestMutation } from '$lib/features/requests/queries/RequestMutations.svelte';
import {
	invalidateMusicBrainzProviderQueries,
	invalidateQueriesWithPersister,
	queryClient,
	setQueryDataWithPersister
} from './QueryClient';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import {
	PERSIST,
	PERSIST_PROVIDER,
	PERSISTED_CACHE_BUSTER,
	type StoredQuery
} from './persistedCache';
import { setDownloadScope } from '$lib/features/downloads/queries/downloadScope.svelte';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import { authStore, type AuthUser } from '$lib/stores/authStore.svelte';
import { ArtistQueryKeyFactory } from '$lib/features/artist/queries/ArtistQueryKeyFactory';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import {
	resetMusicBrainzSourceScope,
	setMusicBrainzSourceScope
} from './musicbrainz/sourceScope.svelte';

const keyPrefix = `${PERSISTER_KEY_PREFIX}-`;

function persistedQuery(
	queryKey: readonly unknown[],
	data: unknown,
	provider?: string
): StoredQuery {
	return {
		buster: PERSISTED_CACHE_BUSTER,
		provider,
		queryHash: JSON.stringify(queryKey),
		queryKey,
		state: {
			data,
			dataUpdateCount: 1,
			dataUpdatedAt: Date.now(),
			error: null,
			errorUpdateCount: 0,
			errorUpdatedAt: 0,
			fetchFailureCount: 0,
			fetchFailureReason: null,
			fetchMeta: null,
			isInvalidated: false,
			status: 'success',
			fetchStatus: 'idle'
		}
	};
}

beforeEach(async () => {
	queryClient.clear();
	authStore.clear();
	resetMusicBrainzSourceScope();
	await clearPersistedQueryCache();
});

afterEach(async () => {
	vi.restoreAllMocks();
	queryClient.clear();
	authStore.clear();
	await clearPersistedQueryCache();
});

/** A query that asks to be saved, fetched once so its row is written. */
async function savedQuery(queryKey: readonly unknown[], data: unknown, meta = PERSIST) {
	await queryClient.fetchQuery({ queryKey, meta, queryFn: async () => data });
	const hash = queryClient.getQueryCache().find({ queryKey, exact: true })?.queryHash;
	const storageKey = `${keyPrefix}${hash}`;
	await vi.waitFor(async () => expect(await get(storageKey)).toBeDefined());
	return storageKey;
}

it('removes only provider rows on a source sweep and keeps unrelated or malformed rows', async () => {
	const providerKey = `${keyPrefix}provider-artist`;
	const profileKey = `${keyPrefix}profile`;
	const malformedKey = `${keyPrefix}malformed`;
	const numericKey = 42;
	const unrelatedKey = 'unrelated-application-row';
	const artist = ArtistQueryKeyFactory.basic('u', 'artist-1');
	const catalog = LibraryQueryKeyFactory.catalog.stats('u');

	await Promise.all([
		set(providerKey, persistedQuery(artist, { name: 'Artist' }, 'musicbrainz:mirror:a:1')),
		set(profileKey, persistedQuery(catalog, { albums: 1 })),
		set(malformedKey, { malformed: true }),
		set(numericKey, { malformed: true }),
		set(unrelatedKey, { unrelated: true })
	]);

	await invalidateMusicBrainzProviderQueries();

	expect(await get(providerKey)).toBeUndefined();
	expect(await get(profileKey)).toEqual(expect.objectContaining({ queryKey: catalog }));
	expect(await get(malformedKey)).toEqual({ malformed: true });
	expect(await get(numericKey)).toEqual({ malformed: true });
	expect(await get(unrelatedKey)).toEqual({ unrelated: true });
});

it('removes admin task state on demotion and fences late responses through role round trips', async () => {
	setDownloadScope('role-user', 'admin');
	const adminKey = DownloadQueryKeyFactory.tasks('role-user');
	let resolve!: (value: unknown) => void;
	const pending = queryClient
		.fetchQuery({
			queryKey: adminKey,
			staleTime: 0,
			queryFn: () =>
				new Promise((settle) => {
					resolve = settle;
				})
		})
		.catch(() => undefined);
	await vi.waitFor(() => expect(resolve).toBeTypeOf('function'));
	setDownloadScope('role-user', 'user');
	expect(queryClient.getQueryData(adminKey)).toBeUndefined();
	expect(queryClient.getQueryData(DownloadQueryKeyFactory.tasks('role-user'))).toBeUndefined();
	resolve({ items: ['other-user-task'] });
	await pending;
	expect(queryClient.getQueryData(adminKey)).toBeUndefined();
	setDownloadScope('role-user', 'admin');
	expect(DownloadQueryKeyFactory.tasks('role-user')).not.toEqual(adminKey);
	expect(queryClient.getQueryData(DownloadQueryKeyFactory.tasks('role-user'))).toBeUndefined();
	queryClient.clear();
});

it('retains persisted data for ordinary invalidation and removes it for an explicit clear', async () => {
	const key = LibraryQueryKeyFactory.catalog.stats('u');
	const storageKey = await savedQuery(key, { albums: 1 });
	await setQueryDataWithPersister(key, { albums: 2 });
	await invalidateQueriesWithPersister({ queryKey: key });
	expect(await get(storageKey)).toEqual(
		expect.objectContaining({ state: expect.objectContaining({ data: { albums: 2 } }) })
	);
	await invalidateQueriesWithPersister({ queryKey: key }, undefined, { removePersisted: true });
	expect(await get(storageKey)).toBeUndefined();
});

it('clears memory and persisted user data on account switch', async () => {
	const key = LibraryQueryKeyFactory.catalog.stats('old-user');
	const storageKey = await savedQuery(key, { albums: 1 });
	await clearUserSessionState();
	expect(queryClient.getQueryData(key)).toBeUndefined();
	expect(await get(storageKey)).toBeUndefined();
});

it('fences an unawaited scheduled save when clearUserSessionState runs before it flushes', async () => {
	const key = LibraryQueryKeyFactory.catalog.stats('user-a-race');
	await queryClient.fetchQuery({
		queryKey: key,
		meta: PERSIST,
		queryFn: async () => ({ albums: 7 })
	});
	const hash = queryClient.getQueryCache().find({ queryKey: key, exact: true })?.queryHash;
	const storageKey = `${keyPrefix}${hash}`;

	// Do NOT wait for notifyManager.schedule's setTimeout(0) save: switch accounts immediately.
	await clearUserSessionState();
	await new Promise<void>((resolve) => notifyManager.schedule(resolve));
	await Promise.resolve();

	expect(await get(storageKey)).toBeUndefined();
	expect(await entries()).toEqual([]);
});

it('serializes rapid A -> B -> A switches while an IndexedDB write is in flight without deadlocking', async () => {
	const keyA1 = LibraryQueryKeyFactory.catalog.stats('rapid-a1');
	const keyB = LibraryQueryKeyFactory.catalog.stats('rapid-b');
	const keyA2 = LibraryQueryKeyFactory.catalog.stats('rapid-a2');

	// Register queries in memory with PERSIST meta so setQueryDataWithPersister saves them.
	for (const [k, v] of [
		[keyA1, { v: 'seed' }],
		[keyB, { v: 'seed' }],
		[keyA2, { v: 'seed' }]
	] as const) {
		await queryClient.fetchQuery({ queryKey: k, meta: PERSIST, queryFn: async () => v });
	}
	await clearPersistedQueryCache();
	await new Promise<void>((resolve) => notifyManager.schedule(resolve));

	const hashA1 = queryClient.getQueryCache().find({ queryKey: keyA1, exact: true })!.queryHash;
	const hashB = queryClient.getQueryCache().find({ queryKey: keyB, exact: true })!.queryHash;
	const hashA2 = queryClient.getQueryCache().find({ queryKey: keyA2, exact: true })!.queryHash;
	const storageA1 = `${keyPrefix}${hashA1}`;
	const storageB = `${keyPrefix}${hashB}`;
	const storageA2 = `${keyPrefix}${hashA2}`;

	const putStarted = Promise.withResolvers<void>();
	let released = false;
	const originalPut = IDBObjectStore.prototype.put;
	vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (
		this: IDBObjectStore,
		value: unknown,
		key?: IDBValidKey
	) {
		const req = originalPut.call(this, value, key);
		if (key === storageA1 && !released) {
			putStarted.resolve();
			const hold = () => {
				if (!released) this.get('__hold__').onsuccess = hold;
			};
			this.get('__hold__').onsuccess = hold;
		}
		return req;
	});

	const writeA1 = setQueryDataWithPersister(keyA1, { v: 'a1' });
	await putStarted.promise;

	const clear1 = clearPersistedQueryCache();
	const writeB = setQueryDataWithPersister(keyB, { v: 'b' });
	const clear2 = clearPersistedQueryCache();
	const writeA2 = setQueryDataWithPersister(keyA2, { v: 'a2' });

	await Promise.resolve();
	released = true;

	await Promise.all([writeA1, clear1, writeB, clear2, writeA2]);

	expect(await get(storageA1)).toBeUndefined();
	expect(await get(storageB)).toBeUndefined();
	expect(await get(storageA2)).toEqual(
		expect.objectContaining({ state: expect.objectContaining({ data: { v: 'a2' } }) })
	);
});

it('recovers cleanly when an IDB write or clear throws during concurrent clear barriers', async () => {
	const key = LibraryQueryKeyFactory.catalog.stats('quota-user');
	await queryClient.fetchQuery({ queryKey: key, meta: PERSIST, queryFn: async () => ({ n: 0 }) });
	await new Promise<void>((resolve) => notifyManager.schedule(resolve));
	await clearPersistedQueryCache();

	const hash = queryClient.getQueryCache().find({ queryKey: key, exact: true })!.queryHash;
	const storageKey = `${keyPrefix}${hash}`;

	const unhandled: unknown[] = [];
	const onUnhandled = (event: PromiseRejectionEvent) => {
		event.preventDefault();
		unhandled.push(event.reason);
	};
	window.addEventListener('unhandledrejection', onUnhandled);
	try {
		const quotaError = new DOMException('Quota exceeded', 'QuotaExceededError');
		const originalPut = IDBObjectStore.prototype.put;
		let failedPutOnce = false;
		let concurrentClear: Promise<void> | undefined;
		const putSpy = vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (
			this: IDBObjectStore,
			value: unknown,
			k?: IDBValidKey
		) {
			if (!failedPutOnce && k === storageKey) {
				failedPutOnce = true;
				concurrentClear = clearPersistedQueryCache();
				throw quotaError;
			}
			return originalPut.call(this, value, k);
		});

		const failingWrite = setQueryDataWithPersister(key, { n: 1 });
		await expect(failingWrite).rejects.toBe(quotaError);
		expect(concurrentClear).toBeDefined();
		await expect(concurrentClear).resolves.toBeUndefined();
		putSpy.mockRestore();

		const clearError = new DOMException('Clear failed', 'UnknownError');
		const originalClear = IDBObjectStore.prototype.clear;
		let failedClearOnce = false;
		const clearSpy = vi.spyOn(IDBObjectStore.prototype, 'clear').mockImplementation(function (
			this: IDBObjectStore
		) {
			if (!failedClearOnce) {
				failedClearOnce = true;
				throw clearError;
			}
			return originalClear.call(this);
		});

		await expect(clearPersistedQueryCache()).rejects.toBe(clearError);
		clearSpy.mockRestore();

		// Subsequent write and clear both succeed; the barrier is not wedged.
		await setQueryDataWithPersister(key, { n: 2 });
		expect(await get(storageKey)).toEqual(
			expect.objectContaining({ state: expect.objectContaining({ data: { n: 2 } }) })
		);
		await clearPersistedQueryCache();
		expect(await get(storageKey)).toBeUndefined();
		expect(unhandled).toEqual([]);
	} finally {
		window.removeEventListener('unhandledrejection', onUnhandled);
	}
});

it('continues selective cleanup and invalidates memory after an individual deletion fails', async () => {
	const retained = `${keyPrefix}a-failed`;
	const removed = `${keyPrefix}b-removed`;
	const key = ArtistQueryKeyFactory.basic('u', 'fixture');
	await queryClient.fetchQuery({
		queryKey: key,
		meta: PERSIST_PROVIDER,
		queryFn: async () => ({ name: 'Artist' })
	});
	await set(retained, persistedQuery(key, { name: 'Artist' }, 'musicbrainz:a'));
	await set(
		removed,
		persistedQuery(ArtistQueryKeyFactory.basic('u', 'second'), {}, 'musicbrainz:a')
	);
	const failure = new DOMException('Fixture deletion failure', 'UnknownError');
	const originalDelete = IDBObjectStore.prototype.delete;
	vi.spyOn(IDBObjectStore.prototype, 'delete').mockImplementation(function (
		this: IDBObjectStore,
		item
	) {
		if (item === retained) throw failure;
		return originalDelete.call(this, item);
	});
	await expect(invalidateMusicBrainzProviderQueries()).rejects.toBe(failure);
	expect(await get(retained)).toEqual(expect.objectContaining({ queryKey: key }));
	expect(await get(removed)).toBeUndefined();
	expect(queryClient.getQueryState(key)?.isInvalidated).toBe(true);
});

it('drops answers from before a source switch, in memory and in the browser copy', async () => {
	const user: AuthUser = {
		id: 'source-user',
		role: 'admin',
		display_name: 'Source user',
		username: 'source-user',
		username_display: 'source-user',
		email: 'source@example.test',
		avatar_url: null,
		providers: []
	};
	authStore.setUser(user);
	setMusicBrainzSourceScope({ source_mode: 'mirror', source_id: 'a-first', generation: 1 });
	const key = ArtistQueryKeyFactory.basic('u', 'artist-1');
	const storageKey = await savedQuery(key, { name: 'Old source' }, PERSIST_PROVIDER);
	let settle!: (value: { name: string }) => void;
	const pending = queryClient
		.fetchQuery({
			queryKey: key,
			meta: PERSIST_PROVIDER,
			staleTime: 0,
			queryFn: () =>
				new Promise<{ name: string }>((resolve) => {
					settle = resolve;
				})
		})
		.catch(() => undefined);
	await vi.waitFor(() => expect(settle).toBeTypeOf('function'));

	setMusicBrainzSourceScope({ source_mode: 'mirror', source_id: 'b', generation: 2 });
	expect(queryClient.getQueryData(key)).toBeUndefined();
	settle({ name: 'Late old source' });
	await pending;
	expect(queryClient.getQueryData(key)).toBeUndefined();
	await vi.waitFor(async () => expect(await get(storageKey)).toBeUndefined());

	const fresh = await queryClient.fetchQuery({
		queryKey: key,
		meta: PERSIST_PROVIDER,
		queryFn: async () => ({ name: 'Current source' })
	});
	expect(fresh).toEqual({ name: 'Current source' });
});

it('drops a finished mutation once its component is gone', async () => {
	let mutation!: ReturnType<typeof createAppMutation<string>>;
	const dispose = $effect.root(() => {
		mutation = createAppMutation(
			() => ({ effects: () => [], mutationFn: async () => 'ok' }),
			queryClient
		);
	});
	mutation.mutate();
	await vi.waitFor(() => expect(mutation.status).toBe('success'));
	dispose();
	await vi.waitFor(() => expect(queryClient.getMutationCache().getAll()).toHaveLength(0), {
		timeout: 3000
	});
});

it('drops persisted artist releases from IndexedDB when anyArtistChanged runs', async () => {
	const releasesKey = ArtistQueryKeyFactory.releases('u', 'artist-1');
	const unrelatedKey = LibraryQueryKeyFactory.catalog.stats('u');
	const releasesStorageKey = await savedQuery(
		releasesKey,
		{ albums: [{ id: 'live-comp' }] },
		PERSIST_PROVIDER
	);
	const unrelatedStorageKey = await savedQuery(unrelatedKey, { albums: 1 });

	await applyEffects(anyArtistChanged());

	expect(await get(releasesStorageKey)).toBeUndefined();
	expect(await get(unrelatedStorageKey)).toEqual(
		expect.objectContaining({ queryKey: unrelatedKey })
	);
});

describe('mid-flight user-switch mutation guards', () => {
	type GuardCase = {
		name: string;
		routes: (gate: Promise<void>) => FakeRoutes;
		mount: () => Promise<{ fire: () => Promise<unknown>; unmount: () => void }>;
	};

	const CASES: GuardCase[] = [
		{
			name: 'revoke session',
			routes: (gate) => ({
				'DELETE /api/v3/auth/sessions/{id}': async () => {
					await gate;
					return undefined;
				}
			}),
			mount: async () => {
				const { result, unmount } = await mountQueryHook(() => createRevokeSessionMutation(), {
					client: queryClient
				});
				return {
					fire: () => result.mutateAsync({ id: 'sess-9', label: 'Office laptop' }),
					unmount
				};
			}
		},
		{
			name: 'import source playlist',
			routes: (gate) => ({
				'POST /api/v3/remotes/{source}/playlists/{id}/import': async () => {
					await gate;
					return {
						already_imported: false,
						local_playlist_id: 'pl-local-1',
						tracks_imported: 1,
						tracks_failed: 0
					};
				}
			}),
			mount: async () => {
				const { result, unmount } = await mountQueryHook(
					() => createSourcePlaylistImportMutation(() => 'plex'),
					{ client: queryClient }
				);
				return {
					fire: () => result.mutateAsync('pl-1'),
					unmount
				};
			}
		},
		{
			name: 'cancel request',
			routes: (gate) => ({
				'DELETE /api/v3/requests/active/{musicbrainz_id}': async () => {
					await gate;
					return { success: true, message: 'Cancelled' };
				}
			}),
			mount: async () => {
				const { result, unmount } = await mountQueryHook(() => createCancelRequestMutation(), {
					client: queryClient
				});
				return {
					fire: () => result.mutateAsync({ mbid: 'mbid-1', kind: 'album' }),
					unmount
				};
			}
		}
	];

	it.each(CASES)(
		'$name skips cache invalidations when the signed-in user changes mid-flight, and sweeps when unchanged',
		async ({ routes, mount }) => {
			for (const switched of [true, false]) {
				const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');
				const gate = Promise.withResolvers<void>();
				const api = fakeApi(routes(gate.promise));
				signInAs('user', { id: 'user-a' });

				const { fire, unmount } = await mount();
				try {
					const pending = fire();
					await vi.waitFor(() => expect(api.calls()).toHaveLength(1));
					if (switched) signInAs('user', { id: 'user-b' });
					gate.resolve();
					await pending;

					if (switched) expect(invalidateSpy).not.toHaveBeenCalled();
					else expect(invalidateSpy).toHaveBeenCalled();
				} finally {
					unmount();
					invalidateSpy.mockRestore();
				}
			}
		}
	);
});

import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import { AlbumQueryKeyFactory } from '$lib/features/album/queries/AlbumQueryKeyFactory';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { queryClient } from '$lib/queries/QueryClient';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import {
	createAcquireEditionMutation,
	createChooseAlbumEditionMutation,
	createHandBackAlbumEditionMutation,
	createMatchEditionFileMutation,
	createUnmatchEditionFileMutation,
	getAlbumEditionStatusQuery,
	getAlbumEditionsQuery
} from './EditionQueries.svelte';

beforeEach(() => {
	queryClient.clear();
	signInAs('user', { id: 'user-a' });
});

afterEach(() => {
	vi.restoreAllMocks();
});

it('keys the editions by user and drops them on a source switch', async () => {
	fakeApi({
		'GET /api/v3/albums/{album_id}/editions': {
			items: []
		} as unknown as RouteData<'GET /api/v3/albums/{album_id}/editions'>
	});

	const userA = AlbumQueryKeyFactory.editions('user-a', 'release-group');
	const userB = AlbumQueryKeyFactory.editions('user-b', 'release-group');
	expect(userA).not.toEqual(userB);

	const mounted = await mountQueryHook(
		() => ({
			a: getAlbumEditionsQuery(
				() => 'user-a',
				() => 'release-group',
				() => true
			),
			b: getAlbumEditionsQuery(
				() => 'user-b',
				() => 'release-group',
				() => true
			)
		}),
		{ client: queryClient }
	);
	await vi.waitFor(() => {
		expect(mounted.result.a.isSuccess).toBe(true);
		expect(mounted.result.b.isSuccess).toBe(true);
	});

	const entryA = queryClient.getQueryCache().find({ queryKey: userA });
	const entryB = queryClient.getQueryCache().find({ queryKey: userB });
	expect(entryA?.queryKey).toEqual(userA);
	expect(entryB?.queryKey).toEqual(userB);
	expect(entryA?.meta).toEqual({ provider: 'musicbrainz' });
});

it('polls the status while the files are placed or written, and only then', async () => {
	fakeApi({
		'GET /api/v3/library/albums/{album_id}/edition': {
			placing: null,
			writing: false,
			identifying: false
		} as unknown as RouteData<'GET /api/v3/library/albums/{album_id}/edition'>
	});

	const { client, result } = await mountQueryHook(() =>
		getAlbumEditionStatusQuery(
			() => 'user-a',
			() => 'local-1'
		)
	);
	await vi.waitFor(() => expect(result.isSuccess).toBe(true));

	const queryKey = LibraryQueryKeyFactory.catalog.edition('user-a', 'local-1');
	const observer = client.getQueryCache().find({ queryKey })?.observers[0] as unknown as {
		options: { refetchInterval: (query: { state: { data?: unknown } }) => number | false };
	};
	const poll = (data: Record<string, unknown>) =>
		observer.options.refetchInterval({ state: { data } });

	expect(poll({ placing: { attempts: 0 }, writing: false, identifying: false })).toBe(2000);
	expect(poll({ placing: null, writing: true, identifying: false })).toBe(2000);
	expect(poll({ placing: null, writing: false, identifying: true })).toBe(2000);
	expect(poll({ placing: null, writing: false, identifying: false })).toBe(false);
});

it('marks the plans stale once the files are placed', async () => {
	const invalidate = vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined);
	const plans = ['user:user-a', 'library', 'catalog', 'edition', 'local-1', 'plan'];
	const plansInvalidated = () =>
		invalidate.mock.calls.some(
			([arg]) => JSON.stringify((arg as { queryKey?: unknown })?.queryKey) === JSON.stringify(plans)
		);

	const editionKey = LibraryQueryKeyFactory.catalog.edition('user-a', 'local-1');
	queryClient.setQueryData(editionKey, { release_mbid: 'release', placing: { attempts: 0 } });

	let nextStatus = {
		release_mbid: 'release',
		placing: { attempts: 1 } as { attempts: number } | null
	};
	fakeApi({
		'GET /api/v3/library/albums/{album_id}/edition': () =>
			nextStatus as unknown as RouteData<'GET /api/v3/library/albums/{album_id}/edition'>
	});

	const { result } = await mountQueryHook(
		() =>
			getAlbumEditionStatusQuery(
				() => 'user-a',
				() => 'local-1'
			),
		{ client: queryClient }
	);

	await result.refetch();
	expect(plansInvalidated()).toBe(false);

	nextStatus = { release_mbid: 'release', placing: null };
	await result.refetch();
	await vi.waitFor(() => expect(plansInvalidated()).toBe(true));
});

it('sends each edition write with its revision, then refreshes what it moved for this user', async () => {
	const invalidate = vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined);

	{
		// A choice refreshes the copy, its plans and pages and both groups.
		const api = fakeApi({
			'PUT /api/v3/library/albums/{album_id}/edition': {
				release_group_mbid: 'new-group',
				joined_copy_count: 0,
				joined_into_album_id: null
			} as unknown as RouteData<'PUT /api/v3/library/albums/{album_id}/edition'>
		});
		const mounted = await mountQueryHook(() => createChooseAlbumEditionMutation(), {
			client: queryClient
		});

		await mounted.result.mutateAsync({
			userId: 'user-a',
			localId: 'local-1',
			rgMbid: 'old-group',
			releaseMbid: 'release',
			identityRevision: 3
		});

		const call = api.calls('PUT /api/v3/library/albums/{album_id}/edition')[0];
		expect(call?.params).toEqual({ album_id: 'local-1' });
		expect(call?.body).toEqual({
			release_mbid: 'release',
			expected_identity_revision: 3
		});
		const invalidated = invalidate.mock.calls.map(
			([arg]) => (arg as { queryKey?: unknown })?.queryKey
		);
		expect(invalidated).toEqual(
			expect.arrayContaining([
				['user:user-a', 'library', 'catalog', 'edition', 'local-1'],
				['user:user-a', 'library', 'catalog', 'album-detail', 'local-1'],
				['user:user-a', 'library', 'catalog', 'album-tracks', 'local-1'],
				['user:user-a', 'library', 'catalog', 'album-copies'],
				['user:user-a', 'library', 'album'],
				AlbumQueryKeyFactory.editions('user-a', 'old-group'),
				AlbumQueryKeyFactory.editions('user-a', 'new-group'),
				AlbumQueryKeyFactory.basic('user-a', 'old-group'),
				AlbumQueryKeyFactory.basic('user-a', 'new-group'),
				AlbumQueryKeyFactory.tracks('user-a', 'new-group')
			])
		);
		mounted.unmount();
	}

	invalidate.mockClear();
	{
		// An acquire refreshes the download queue and the album.
		const api = fakeApi({
			'POST /api/v3/albums/{album_id}/edition/acquire': {
				status: 'started',
				message: 'ok',
				task_id: null
			}
		});
		const mounted = await mountQueryHook(() => createAcquireEditionMutation(), {
			client: queryClient
		});

		await mounted.result.mutateAsync({ mbid: 'release-group' });
		await mounted.result.mutateAsync({
			mbid: 'release-group',
			copyId: 'copy-1',
			replaceVersions: true
		});

		const calls = api.calls('POST /api/v3/albums/{album_id}/edition/acquire');
		expect(calls).toHaveLength(2);
		expect(calls[0]?.params).toEqual({ album_id: 'release-group' });
		expect([...calls[0]!.query.entries()]).toEqual([]);
		expect(calls[1]?.params).toEqual({ album_id: 'release-group' });
		expect(calls[1]?.query.get('album_id')).toBe('copy-1');
		expect(calls[1]?.query.get('replace_versions')).toBe('true');

		const keys = invalidate.mock.calls.map(([arg]) =>
			JSON.stringify((arg as { queryKey?: unknown })?.queryKey)
		);
		expect(keys).toContain(JSON.stringify(['user:user-a', 'downloads', 'tasks']));
		expect(keys).toContain(JSON.stringify(['user:user-a', 'library', 'album', 'release-group']));
		mounted.unmount();
	}

	invalidate.mockClear();
	{
		// A match by hand and its undo refresh what the carry can move, refused or not.
		let failWrites = false;
		const api = fakeApi({
			'PUT /api/v3/library/albums/{album_id}/edition/files/{track_id}': () =>
				failWrites
					? apiError(409, 'CONFLICT', 'refused')
					: ({} as RouteData<'PUT /api/v3/library/albums/{album_id}/edition/files/{track_id}'>),
			'DELETE /api/v3/library/albums/{album_id}/edition/files/{track_id}': () =>
				failWrites
					? apiError(409, 'CONFLICT', 'refused')
					: ({} as RouteData<'DELETE /api/v3/library/albums/{album_id}/edition/files/{track_id}'>)
		});
		const mounted = await mountQueryHook(
			() => ({
				match: createMatchEditionFileMutation(),
				unmatch: createUnmatchEditionFileMutation()
			}),
			{ client: queryClient }
		);
		const variables = {
			localId: 'local-1',
			trackId: 'file-9',
			releaseTrackMbid: 'track-3',
			identityRevision: 4
		};

		const expectedScope = expect.arrayContaining([
			['user:user-a', 'library', 'catalog', 'edition', 'local-1'],
			['user:user-a', 'library', 'catalog', 'album-detail', 'local-1'],
			['user:user-a', 'library', 'catalog', 'album-tracks', 'local-1'],
			['user:user-a', 'library', 'catalog', 'album-copies'],
			['user:user-a', 'library', 'catalog', 'album-history', 'local-1'],
			['user:user-a', 'library', 'catalog'],
			['user:user-a', 'playlists']
		]);

		for (const shouldFail of [false, true]) {
			failWrites = shouldFail;
			invalidate.mockClear();
			if (shouldFail) {
				await expect(mounted.result.match.mutateAsync(variables)).rejects.toThrow('refused');
			} else {
				await mounted.result.match.mutateAsync(variables);
			}
			expect(
				invalidate.mock.calls.map(([arg]) => (arg as { queryKey?: unknown })?.queryKey)
			).toEqual(expectedScope);

			invalidate.mockClear();
			if (shouldFail) {
				await expect(mounted.result.unmatch.mutateAsync(variables)).rejects.toThrow('refused');
			} else {
				await mounted.result.unmatch.mutateAsync(variables);
			}
			expect(
				invalidate.mock.calls.map(([arg]) => (arg as { queryKey?: unknown })?.queryKey)
			).toEqual(expectedScope);
		}

		const putCall = api.calls('PUT /api/v3/library/albums/{album_id}/edition/files/{track_id}')[0];
		expect(putCall?.params).toEqual({ album_id: 'local-1', track_id: 'file-9' });
		expect(putCall?.body).toEqual({
			release_track_mbid: 'track-3',
			expected_identity_revision: 4
		});
		const delCall = api.calls(
			'DELETE /api/v3/library/albums/{album_id}/edition/files/{track_id}'
		)[0];
		expect(delCall?.params).toEqual({ album_id: 'local-1', track_id: 'file-9' });
		expect(delCall?.query.get('expected_identity_revision')).toBe('4');
		mounted.unmount();
	}
});

it('refuses edition choices carrying an RG MBID or a missing local id', async () => {
	const api = fakeApi({});
	const mounted = await mountQueryHook(
		() => ({
			choose: createChooseAlbumEditionMutation(),
			handBack: createHandBackAlbumEditionMutation()
		}),
		{ client: queryClient }
	);

	await expect(
		mounted.result.choose.mutateAsync({
			userId: 'user-a',
			localId: 'release-group',
			rgMbid: 'release-group',
			releaseMbid: 'release',
			identityRevision: 1
		})
	).rejects.toThrow('Choose the edition on the library copy, not the release group.');

	await expect(
		mounted.result.handBack.mutateAsync({
			userId: 'user-a',
			localId: '',
			rgMbid: 'release-group',
			identityRevision: 1
		})
	).rejects.toThrow('Missing local album id for the edition.');

	expect(api.calls()).toHaveLength(0);
});

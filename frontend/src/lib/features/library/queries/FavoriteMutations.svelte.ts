import { untrack } from 'svelte';
import { v3 } from '$lib/api/v3/endpoint';
import { createInfiniteQuery, useQueryClient, type QueryKey } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { catalogChanged, createAppMutation, favoritesChanged } from '$lib/queries/effects';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { captureUserContext, isSameUser } from '$lib/queries/userContext';
import { LibraryQueryKeyFactory } from './LibraryQueryKeyFactory';
import { withFavorite, type FavoriteChange } from './favoriteRows';

// The caller's favourite tracks, the most a page holds at a time. It sits
// under the catalog's key, so `favoritesChanged` refetches any mounted copy
// without reacting to unrelated `mark: true` catalog sweeps.
const FAVORITE_TRACKS_PARAMS = { limit: 500, favorites: true } as const;
// A list longer than this many pages is not read further.
const MAX_FAVORITE_TRACK_PAGES = 20;

/**
 * The caller's favourite library tracks, fetched across cursor pages (up to
 * `MAX_FAVORITE_TRACK_PAGES`) so player and playlist views share one cached
 * list instead of firing per-row lookups. Stops on read or next-page failure.
 */
export function createFavoriteTracksQuery(getEnabled: () => boolean) {
	const enabled = () => Boolean(authStore.user?.id && getEnabled());
	const query = createInfiniteQuery(() => ({
		queryKey: LibraryQueryKeyFactory.catalog.tracks(authStore.user?.id, FAVORITE_TRACKS_PARAMS),
		enabled: enabled(),
		initialPageParam: null as string | null,
		queryFn: ({ pageParam, signal }) =>
			api.v3.GET(
				v3('/api/v3/library/tracks', {
					query: { ...FAVORITE_TRACKS_PARAMS, ...(pageParam ? { after: pageParam } : {}) }
				}),
				{ signal }
			),
		getNextPageParam: (page, pages) =>
			pages.length < MAX_FAVORITE_TRACK_PAGES ? (page.next ?? undefined) : undefined
	}));

	$effect(() => {
		if (
			enabled() &&
			query.hasNextPage &&
			!query.isFetching &&
			!query.isFetchingNextPage &&
			!query.isError &&
			!query.isFetchNextPageError
		) {
			void untrack(() => query.fetchNextPage({ cancelRefetch: false }));
		}
	});

	return query;
}

// Every cached read that carries the caller's favourite flags.
function flaggedRoots(userId: string): QueryKey[] {
	return [LibraryQueryKeyFactory.catalog.root(userId), LibraryQueryKeyFactory.albumPrefix(userId)];
}

/**
 * Heart or unheart an album, track or artist: the caller's favourites,
 * the same ones player apps star. The heart changes at once and goes back
 * if the save fails. Saves run one at a time, so quick clicks end on the
 * last one.
 */
export function createSetFavoriteMutation() {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			scope: { id: 'favorites' },
			mutationFn: ({ kind, itemId, favorited }: FavoriteChange) =>
				api.v3.PUT(v3('/api/v3/favorites/{kind}/{item_id}', { path: { kind, item_id: itemId } }), {
					favorited
				}),
			onMutate: async (vars: FavoriteChange) => {
				const { userId } = captureUserContext();
				const previous: [QueryKey, unknown][] = [];
				if (!userId) return { userId, previous };
				const roots = flaggedRoots(userId);
				await Promise.all(roots.map((root) => client.cancelQueries({ queryKey: root })));
				if (!isSameUser(userId)) return { userId, previous };
				for (const root of roots) {
					for (const [key, data] of client.getQueriesData({ queryKey: root })) {
						if (!isSameUser(userId)) return { userId, previous };
						const next = withFavorite(data, vars);
						if (next === data) continue;
						previous.push([key, data]);
						await setQueryDataWithPersister(key, next, undefined, client);
					}
				}
				return { userId, previous };
			},
			onError: (error, _vars, context) => {
				if (!context || !isSameUser(context)) return;
				for (const [key, data] of context.previous) {
					void setQueryDataWithPersister(key, data, undefined, client);
				}
				toastStore.fromError(error, "Couldn't save the favourite.");
			},
			// The item was merged: move the page to its current ids.
			effects: (answer, vars, context) => {
				if (!isSameUser(context)) return [];
				return [
					favoritesChanged(context.userId),
					...(answer.item_id !== vars.itemId ? [catalogChanged(context.userId)] : [])
				];
			}
		}),
		client
	);
}

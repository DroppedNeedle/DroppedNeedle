import { createInfiniteQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { LibraryQueryKeyFactory as keys } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { authStore } from '$lib/stores/authStore.svelte';

export function getRecordingCopiesQuery(trackId: () => string) {
	return createInfiniteQuery(() => ({
		queryKey: [...keys.catalog.root(authStore.user?.id), 'recording-copies', trackId()],
		initialPageParam: undefined as string | undefined,
		queryFn: ({ pageParam: cursor, signal }) =>
			api.v3.GET(
				v3('/api/v3/library/tracks/{track_id}/recording-copies', {
					path: { track_id: trackId() },
					query: { cursor }
				}),
				{ signal }
			),
		getNextPageParam: (page) => page.next_cursor ?? undefined
	}));
}

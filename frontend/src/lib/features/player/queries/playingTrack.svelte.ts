import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { STALE_SLOW } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';

/** One library track, read only while there is an id. */
export const getLibraryTrackQuery = (getTrackId: Getter<string | null>) =>
	createQuery(() => {
		const id = getTrackId();
		return {
			queryKey: LibraryQueryKeyFactory.catalog.trackDetail(authStore.user?.id, id ?? ''),
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/library/tracks/{id}', { path: { id: id ?? '' } }), { signal }),
			enabled: Boolean(authStore.user?.id && id),
			staleTime: STALE_SLOW
		};
	});

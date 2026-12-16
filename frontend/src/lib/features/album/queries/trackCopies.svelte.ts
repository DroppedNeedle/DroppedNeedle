import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';

import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { authStore } from '$lib/stores/authStore.svelte';

/**
 * The playable copies of the recording a track is verified as, the track
 * itself first. Under the catalog root, so a match or catalog change
 * refreshes it.
 */
export const getTrackCopiesQuery = (getTrackId: Getter<string>) =>
	createQuery(() => {
		const trackId = getTrackId();
		return {
			queryKey: LibraryQueryKeyFactory.catalog.trackCopies(authStore.user?.id, trackId),
			enabled: !!trackId,
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(v3('/api/v3/library/tracks/{id}/copies', { path: { id: trackId } }), {
					signal
				})
		};
	});

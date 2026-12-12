import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { createAppMutation, ratingsChanged } from '$lib/queries/effects';
import { key, userScope } from '$lib/queries/keys';
import { authStore } from '$lib/stores/authStore.svelte';

const path = v3('/api/v3/me/recording-ratings');
const preferenceKey = (userId: string | undefined) => key(userScope(userId), 'recording-ratings');

export function getRecordingRatingsQuery() {
	return createQuery(() => ({
		queryKey: preferenceKey(authStore.user?.id),
		enabled: Boolean(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(path, { signal })
	}));
}

export function createRecordingRatingsMutation() {
	const queryClient = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: ({ enabled, user }: { enabled: boolean; user: string }) => {
				if (authStore.user?.id !== user) throw new Error('The account changed before saving.');
				return api.v3.PUT(path, { enabled });
			},
			onSuccess: (value, { user }) => {
				if (authStore.user?.id === user)
					return setQueryDataWithPersister(preferenceKey(user), value, undefined, queryClient);
			},
			effects: (_value, { user }) => [ratingsChanged(user)]
		}),
		queryClient
	);
}

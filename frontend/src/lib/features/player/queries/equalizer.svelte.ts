import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { applyEffectsIn, createAppMutation, equalizerPresetsStale } from '$lib/queries/effects';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { EqualizerQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';

export type Preset = components['schemas']['EqualizerPreset'];
const endpoint = v3('/api/v3/me/equalizer-presets');
export const equalizerKey = EqualizerQueryKeyFactory.presets;

export function useEqualizerPresets() {
	const cache = useQueryClient();
	const query = createQuery(() => ({
		queryKey: equalizerKey(authStore.user?.id),
		enabled: Boolean(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(endpoint, { signal })
	}));

	let pending: { userId: string; controller: AbortController } | undefined;
	$effect(() => {
		const userId = authStore.user?.id;
		return () => {
			if (pending?.userId === userId) pending?.controller.abort();
		};
	});
	type Save = {
		userId: string;
		revision: string | null;
		presets: Preset[];
		signal: AbortSignal;
	};
	const mutation = createAppMutation(
		() => ({
			mutationFn: ({ userId, revision, presets, signal }: Save) => {
				if (signal.aborted || authStore.user?.id !== userId)
					throw new DOMException('The listener changed.', 'AbortError');
				return api.v3.PUT(endpoint, { revision, presets }, { signal });
			},
			onSuccess: (saved, { userId, signal }) => {
				if (authStore.user?.id !== userId) return;
				if (signal.aborted) return applyEffectsIn(cache, [equalizerPresetsStale(userId)]);
				return setQueryDataWithPersister(equalizerKey(userId), saved, undefined, cache);
			},
			// An aborted request can still have committed on the server.
			onError: (_, { userId }) =>
				authStore.user?.id === userId
					? applyEffectsIn(cache, [equalizerPresetsStale(userId)])
					: undefined,
			effects: () => []
		}),
		cache
	);

	return {
		query,
		async save(presets: Preset[]) {
			const userId = authStore.user?.id;
			if (!userId || !query.data) throw new Error('Reload your presets and try again.');
			pending?.controller.abort();
			const controller = new AbortController();
			pending = { userId, controller };
			try {
				await mutation.mutateAsync({
					userId,
					revision: query.data.revision ?? null,
					presets,
					signal: controller.signal
				});
			} finally {
				if (pending?.controller === controller) pending = undefined;
			}
		}
	};
}

import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import {
	applyEffectsIn,
	createAppMutation,
	equalizerPresetsStale,
	equalizerAssignmentsChanged
} from '$lib/queries/effects';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { EqualizerQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';

export type Preset = components['schemas']['EqualizerPreset'];
export type EqualizerTarget = components['schemas']['EqualizerTarget'];

export function genreKey(name: string): string {
	return name
		.normalize('NFKD')
		.replace(/\p{M}/gu, '')
		.toLowerCase()
		.replace(/ß/g, 'ss')
		.replace(/ς/g, 'σ')
		.trim()
		.replace(/\s+/g, ' ');
}

export function targetKey(target: EqualizerTarget): string {
	if (target.scope === 'default') return target.scope;
	const value = typeof target.value === 'string' ? target.value : target.value.name;
	return `${target.scope}:${target.scope === 'genre' ? genreKey(value) : value}`;
}

export function assignPreset(
	presets: Preset[],
	target: EqualizerTarget,
	presetId: string
): Preset[] {
	const assigned = targetKey(target);
	return presets.map((preset) => {
		const previous = preset.targets ?? [];
		const targets = previous.filter((rule) => targetKey(rule) !== assigned);
		if (preset.id === presetId) targets.push(target);
		return preset.id === presetId || previous.length !== targets.length
			? { ...preset, targets }
			: preset;
	});
}
const endpoint = v3('/api/v3/me/equalizer-presets');
export const equalizerKey = EqualizerQueryKeyFactory.presets;

export const resolveEqualizerKey = (userId: string | null | undefined) =>
	EqualizerQueryKeyFactory.resolve(userId);

export const resolveEqualizer = (trackIds: string[], playlistId?: string, signal?: AbortSignal) =>
	api.v3.POST(
		v3('/api/v3/me/equalizer-presets/resolve'),
		{ track_ids: trackIds, playlist_id: playlistId },
		{ signal }
	);

export function getEqualizerGenresQuery(isEnabled: () => boolean) {
	return createQuery(() => ({
		queryKey: LibraryQueryKeyFactory.catalog.genres(authStore.user?.id),
		enabled: Boolean(authStore.user?.id && isEnabled()),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/library/genres'), { signal }).then(({ items }) => items)
	}));
}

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
					? applyEffectsIn(cache, [
							equalizerPresetsStale(userId),
							equalizerAssignmentsChanged(userId)
						])
					: undefined,
			effects: (_, { userId }) =>
				authStore.user?.id === userId ? [equalizerAssignmentsChanged(userId)] : []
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

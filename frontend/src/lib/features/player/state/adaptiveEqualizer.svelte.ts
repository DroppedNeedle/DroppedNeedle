import { onDestroy, untrack } from 'svelte';
import { createQuery } from '@tanstack/svelte-query';
import { ApiError } from '$lib/api/errors';
import { authStore } from '$lib/stores/authStore.svelte';
import type { PlayedFrom, QueueItem } from '../playback/types';
import { resolveEqualizer, resolveEqualizerKey } from '../queries/equalizer.svelte';
import { eqStore } from './eq.svelte';
import { playerStore } from './player.svelte';

const BLOCK = 12;
const SCOPE_LABELS = {
	track: 'Song',
	playlist: 'Playlist',
	album: 'Album',
	genre: 'Genre',
	default: 'Account default'
};
function retryableResolveFailure(error: unknown) {
	return (
		error instanceof ApiError &&
		(error.status >= 500 ||
			error.code === 'TRANSPORT_NETWORK' ||
			error.code === 'TRANSPORT_TIMEOUT')
	);
}

function fromPlaylist(origin: PlayedFrom | undefined) {
	return origin?.kind === 'playlist' ? origin.id : undefined;
}

function localId(item: QueueItem | undefined) {
	return item?.sourceType === 'local' ? item.trackSourceId : undefined;
}

/** Prepare a window of curves independently of playback and stream loading. */
export function useAdaptiveEqualizerPlayback() {
	const current = $derived(playerStore.nowPlaying);
	const trackId = $derived(current?.sourceType === 'local' ? current.trackSourceId : undefined);
	const playlist = $derived(fromPlaylist(current?.playedFrom));
	let appliedFor: string | undefined;
	onDestroy(() => eqStore.applyAdaptive(undefined, null));
	const query = createQuery(() => {
		const user = authStore.user?.id;
		const index = playerStore.currentIndex;
		const order = playerStore.shuffleEnabled ? playerStore.shuffleOrder : null;
		const position = order ? order.indexOf(index) : index;
		const start = Math.max(0, Math.floor(position / BLOCK) * BLOCK);
		const items = order
			? order.slice(start, start + BLOCK).map((index) => playerStore.queue[index])
			: playerStore.queue.slice(start, start + BLOCK);
		const ids: string[] = [];
		for (const item of items) {
			const id = localId(item);
			if (id && fromPlaylist(item.playedFrom) === playlist) ids.push(id);
		}
		if (trackId) ids.push(trackId);
		const tracks = ids.filter((id, index) => ids.indexOf(id) === index).sort();
		return {
			queryKey: [...resolveEqualizerKey(user), playlist, tracks],
			enabled: Boolean(user && trackId && eqStore.enabled && eqStore.adaptive),
			staleTime: 60_000,
			retry: (failures, error) => failures < 2 && retryableResolveFailure(error),
			queryFn: ({ signal }) => resolveEqualizer(tracks, playlist, signal)
		};
	});
	$effect(() => {
		const user = authStore.user?.id;
		if (!eqStore.adaptive || !eqStore.enabled || !user || !trackId) {
			appliedFor = undefined;
			untrack(() => eqStore.applyAdaptive(undefined, null));
			return;
		}
		// Keep the audible curve while the next queue block resolves, but only
		// for the same signed-in listener.
		if (appliedFor === user && query.isPending && query.isFetching) return;
		const result = query.isError
			? undefined
			: query.data?.find((match) => match.requested_track_id === trackId);
		const preset = result?.preset;
		const scope = result?.matched_target?.scope;
		const label = preset && scope ? `${preset.name} · ${SCOPE_LABELS[scope]}` : null;
		appliedFor = user;
		untrack(() => eqStore.applyAdaptive(preset?.gains_db, label));
	});
}

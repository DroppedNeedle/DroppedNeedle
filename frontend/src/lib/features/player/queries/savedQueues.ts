import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { createAppMutation, savedQueuesChanged } from '$lib/queries/effects';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { key, userScope } from '$lib/queries/keys';
import { authStore } from '$lib/stores/authStore.svelte';
import { api } from '$lib/api/client';
import { getApiUrl } from '$lib/api/api-utils';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
import type { QueueItem } from '../playback/types';
import type { StoredSession } from '../state/playerUtils';

type Schemas = components['schemas'];
type Entry = Schemas['QueueEntry'];
type Summary = Schemas['SavedQueueSummary'];

function playable(entry: Entry) {
	const track = entry.track;
	if (!track) return null;
	const cover = libraryCoverPath(track.album_id, !track.cover_available);
	const item: QueueItem = {
		trackSourceId: track.id,
		trackName: track.title,
		artistName: track.artist,
		artistId: track.artist_id ?? undefined,
		albumId: track.album_id,
		albumName: track.album,
		trackNumber: track.track_number,
		discNumber: track.disc_number,
		duration: track.duration_seconds ?? undefined,
		format: track.format,
		coverUrl: cover ? getApiUrl(cover) : null,
		sourceType: 'local'
	};
	return { index: entry.index, item };
}

const endpoint = v3('/api/v3/playback/queues');

export function getSavedQueuesQuery() {
	return createQuery(() => ({
		queryKey: key(userScope(authStore.user?.id), 'saved-queues'),
		enabled: Boolean(authStore.user?.id),
		staleTime: STALE_LIVE,
		queryFn: ({ signal }) => api.v3.GET(endpoint, { signal })
	}));
}

type QueueWrite = { revision: number; signal: AbortSignal; userId: string };

function requireQueueWriter({ signal, userId }: QueueWrite) {
	signal.throwIfAborted();
	if (authStore.user?.id !== userId) throw new DOMException('The listener changed.', 'AbortError');
}

export function createSaveQueueMutation() {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: (write: QueueWrite & { queue: Schemas['SavedQueue'] }) => {
				requireQueueWriter(write);
				return api.v3.POST(
					endpoint,
					{ expected_revision: write.revision, queue: write.queue },
					{ signal: write.signal }
				);
			},
			effects: (_, write) => [savedQueuesChanged(write.userId)]
		}),
		client
	);
}

export function createRemoveSavedQueueMutation() {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: (write: QueueWrite & { id: string }) => {
				requireQueueWriter(write);
				return api.v3.DELETE(
					v3('/api/v3/playback/queues/{queue_id}', {
						path: { queue_id: write.id },
						query: { expected_revision: write.revision }
					}),
					undefined,
					{ signal: write.signal }
				);
			},
			effects: (_, write) => [savedQueuesChanged(write.userId)]
		}),
		client
	);
}

/** Hydrate the immutable queue completely before replacing the current player. */
export async function readSavedQueue(summary: Summary, userId: string, signal: AbortSignal) {
	const read = (offset: number) =>
		api.v3.GET(
			v3('/api/v3/playback/queues/{queue_id}/entries', {
				path: { queue_id: summary.id },
				query: { expected_revision: summary.revision, offset }
			}),
			{ signal }
		);
	const first = await read(0);
	const entries = [...first.entries];
	for (let offset = first.next; offset != null;) {
		const page = await read(offset);
		entries.push(...page.entries);
		offset = page.next;
	}
	const order = entries.map(playable).filter((entry) => entry != null);
	const current = entries.findIndex((entry) => entry.index === first.cursor);
	const next = entries.slice(Math.max(0, current)).find((entry) => entry.track != null);
	const chosen = order.find((entry) => entry.index === next?.index) ?? order.at(-1);
	if (!chosen) throw new Error('None of the saved tracks are available in the library.');
	const original = [...order].sort((a, b) => a.index - b.index);
	const indexes = new Map(original.map((entry, index) => [entry.index, index] as const));
	const session: StoredSession = {
		userId,
		nowPlaying: chosen.item,
		queue: original.map((entry) => entry.item),
		currentIndex: original.indexOf(chosen),
		progress:
			chosen.index === first.cursor
				? Math.max(0, Math.min(first.position_ms / 1000, chosen.item.duration ?? Infinity))
				: 0,
		shuffleEnabled: first.shuffled,
		shuffleOrder: first.shuffled ? order.map((entry) => indexes.get(entry.index)!) : []
	};
	return {
		session,
		repeat: first.repeat === 'all' ? ('queue' as const) : first.repeat,
		missing: entries.length - original.length
	};
}

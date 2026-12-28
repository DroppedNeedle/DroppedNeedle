import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
import { shuffleArray, stampOrigin } from './playerUtils';

export interface PlayQueueResult {
	queue: QueueItem[];
	shuffleEnabled: boolean;
	shuffleOrder: number[];
	startIndex: number;
}

export function buildPlayQueueState(
	items: QueueItem[],
	startIndex: number,
	shuffle: boolean
): PlayQueueResult {
	const queue = stampOrigin(items, 'context');
	const shuffleOrder = shuffle ? shuffleArray(items.length) : [];
	const actualStart = shuffle ? shuffleOrder[0] : startIndex;
	return {
		queue,
		shuffleEnabled: shuffle,
		shuffleOrder,
		startIndex: actualStart
	};
}

export interface ToggleShuffleResult {
	shuffleEnabled: boolean;
	shuffleOrder: number[];
}

export function computeToggleShuffle(
	queueLength: number,
	currentIndex: number,
	currentlyEnabled: boolean
): ToggleShuffleResult {
	if (!currentlyEnabled) {
		const allIndices = Array.from({ length: queueLength }, (_, i) => i);
		const upcoming = allIndices.filter((i) => i !== currentIndex && i > currentIndex);
		const played = allIndices.filter((i) => i < currentIndex);

		for (let i = upcoming.length - 1; i > 0; i--) {
			const j = Math.floor(Math.random() * (i + 1));
			[upcoming[i], upcoming[j]] = [upcoming[j], upcoming[i]];
		}

		return {
			shuffleEnabled: true,
			shuffleOrder: [...played, currentIndex, ...upcoming]
		};
	}
	return { shuffleEnabled: false, shuffleOrder: [] };
}

export function changeItemSource(
	queue: QueueItem[],
	index: number,
	newSourceType: SourceType
): { newQueue: QueueItem[]; error?: string } {
	if (index < 0 || index >= queue.length) return { newQueue: queue };

	const item = queue[index];
	if (!item.availableSources?.includes(newSourceType)) return { newQueue: queue };

	const resolvedId = item.sourceIds?.[newSourceType];
	if (!resolvedId) return { newQueue: queue, error: 'Source ID unavailable for this track' };

	const newQueue = [...queue];
	// The new source's file has its own format and quality; one nobody named stays unknown.
	const sourceFormats = item.format
		? { [item.sourceType]: item.format, ...item.sourceFormats }
		: item.sourceFormats;
	const hasCurrentQuality =
		item.bitDepth != null ||
		item.bitRate != null ||
		item.sampleRate != null ||
		item.audioChannels != null;
	const sourceQuality = hasCurrentQuality
		? {
				[item.sourceType]: {
					bitDepth: item.bitDepth ?? null,
					bitRate: item.bitRate ?? null,
					sampleRate: item.sampleRate ?? null,
					audioChannels: item.audioChannels ?? null
				},
				...item.sourceQuality
			}
		: item.sourceQuality;
	const nextQuality = sourceQuality?.[newSourceType];
	newQueue[index] = {
		...item,
		sourceType: newSourceType,
		trackSourceId: resolvedId,
		format: sourceFormats?.[newSourceType],
		bitDepth: nextQuality?.bitDepth ?? undefined,
		bitRate: nextQuality?.bitRate ?? undefined,
		sampleRate: nextQuality?.sampleRate ?? undefined,
		audioChannels: nextQuality?.audioChannels ?? undefined,
		sourceFormats,
		sourceQuality
	};
	return { newQueue };
}

export function updateItemByPlaylistTrackId(
	queue: QueueItem[],
	playlistTrackId: string,
	currentIndex: number,
	newSourceType: SourceType,
	newTrackSourceId: string,
	newFormat?: string,
	plexRatingKey?: string
): QueueItem[] | null {
	const index = queue.findIndex((item) => item.playlistTrackId === playlistTrackId);
	if (index < 0 || index === currentIndex) return null;

	const newQueue = [...queue];
	const existing = newQueue[index];
	const sameTrack =
		existing.sourceType === newSourceType && existing.trackSourceId === newTrackSourceId;
	newQueue[index] = {
		...existing,
		sourceType: newSourceType,
		trackSourceId: newTrackSourceId,
		format: newFormat,
		bitDepth: sameTrack ? existing.bitDepth : undefined,
		bitRate: sameTrack ? existing.bitRate : undefined,
		sampleRate: sameTrack ? existing.sampleRate : undefined,
		audioChannels: sameTrack ? existing.audioChannels : undefined,
		sourceQuality: sameTrack ? existing.sourceQuality : undefined,
		plexRatingKey: newSourceType === 'plex' ? plexRatingKey : undefined
	};
	return newQueue;
}

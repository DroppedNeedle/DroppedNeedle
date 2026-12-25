import { SvelteSet } from 'svelte/reactivity';
import {
	createRequestAlbumMutation,
	createRequestTrackMutation
} from '$lib/features/downloads/queries/DownloadMutations.svelte';
import { createAddToLibraryMutation } from '$lib/features/library/queries/LibraryPlaces.svelte';
import type { QueueItem } from '$lib/features/player/playback/types';
import { libraryStore } from '$lib/stores/library';
import { isValidMbid } from '$lib/utils/formatting';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';

const sharedAsked = new SvelteSet<string>();
registerUserSessionReset(() => {
	sharedAsked.clear();
});

export interface KeepTarget {
	album?: string;
	recording?: string;
	addLocalAlbum?: string;
}

/**
 * Resolves the one-click keep/add action for a station or Scout queue item:
 * an album request, a recording request, or an on-server local album add.
 */
export function keepTargetFor(
	item: QueueItem | null | undefined,
	allowAddOnServer = false
): KeepTarget | null {
	if (!item) return null;
	if (allowAddOnServer && item.libraryPlace === 'on_server' && item.localAlbumId) {
		return { addLocalAlbum: item.localAlbumId };
	}
	if (item.sourceType === 'local') return null;
	if (isValidMbid(item.albumId)) return { album: item.albumId };
	const recording = item.recordingIds?.youtube;
	return recording && isValidMbid(recording) ? { recording } : null;
}

export function keepTargetId(target: KeepTarget | null): string | null {
	return target ? (target.addLocalAlbum ?? target.album ?? target.recording ?? null) : null;
}

/** Shared optimistic Keep / Add-to-library actions for the player bar and Queue tab. */
export function createKeepActions() {
	const albumRequest = createRequestAlbumMutation();
	const songRequest = createRequestTrackMutation();
	const addToLibrary = createAddToLibraryMutation();

	function isKept(target: KeepTarget | null): boolean {
		const id = keepTargetId(target);
		return Boolean(id && (sharedAsked.has(id) || libraryStore.isRequested(target?.album)));
	}

	function trigger(item: QueueItem | null, target: KeepTarget | null): void {
		const id = keepTargetId(target);
		if (!item || !target || !id || isKept(target)) return;
		// Marked at once; a refused request takes the mark back.
		sharedAsked.add(id);
		const revert = () => {
			sharedAsked.delete(id);
		};
		if (target.addLocalAlbum) {
			addToLibrary.mutateAsync([target.addLocalAlbum]).catch(revert);
		} else if (target.album) {
			albumRequest
				.mutateAsync({
					release_group_mbid: target.album,
					artist_name: item.artistName || undefined,
					album_title: item.albumName,
					artist_mbid: item.artistId,
					made_from: 'radio'
				})
				.then((answer) => {
					if (!answer.success) revert();
				})
				.catch(revert);
		} else if (target.recording) {
			songRequest
				.mutateAsync({
					recording_mbid: target.recording,
					artist_name: item.artistName,
					track_title: item.trackName,
					album_title: item.albumName || null,
					artist_mbid: item.artistId ?? null
				})
				.catch(revert);
		}
	}

	return { isKept, trigger };
}

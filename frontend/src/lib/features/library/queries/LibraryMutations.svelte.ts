import { v3 } from '$lib/api/v3/endpoint';
import { useQueryClient } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { isStaleRevision } from '$lib/api/errors';
import { authStore } from '$lib/stores/authStore.svelte';
import { libraryStore } from '$lib/stores/library';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { LibraryQueryKeyFactory } from './LibraryQueryKeyFactory';
import { albumCoverRefreshKey, bumpCoverRefresh } from '$lib/media/coverRefresh.svelte';
import type { LibraryAlbumStatus } from '$lib/features/library/queries/types';
import type { components } from '$lib/api/v3/openapi';
import {
	albumCoverRefreshed,
	albumLocalCopyChanged,
	albumRemovalsChanged,
	albumStatusChanged,
	anyWantedChanged,
	applyEffects,
	applyEffectsIn,
	catalogChanged,
	createAppMutation,
	editionPlansChanged,
	libraryCountsChanged,
	localChanged,
	scanScheduleChanged
} from '$lib/queries/effects';

type LibraryScanSchedule = components['schemas']['LibraryScanSchedule'];
export type RefreshCoverResult = components['schemas']['RefreshCoverResult'];

export interface RefreshAlbumCoverVars {
	localAlbumId?: string;
	releaseMbid?: string;
	releaseGroupMbid?: string;
	/** Extra MBIDs (such as the local album's release group) whose cached cover URLs should bust. */
	bustMbids?: ReadonlyArray<string | null | undefined>;
}

/** Short toast copy for the result of `POST /api/v3/covers/refresh`. */
export function albumCoverRefreshToast(result: RefreshCoverResult): {
	message: string;
	type: 'success' | 'info' | 'error';
} {
	switch (result.outcome) {
		case 'found':
			return {
				message:
					result.has_local_art && result.prefer_local_cover_art
						? 'Archive cover refreshed (this page still shows local cover art).'
						: 'Cover refreshed from Cover Art Archive.',
				type: 'success'
			};
		case 'missing':
			return { message: 'No cover on Cover Art Archive yet.', type: 'info' };
		case 'unavailable':
			return {
				message: 'Cover Art Archive did not answer. Try again shortly.',
				type: 'error'
			};
		case 'unlinked':
			return { message: 'This album is not linked to MusicBrainz.', type: 'info' };
	}
}

export function createRemoveLibraryAlbumMutation() {
	return createAppMutation(() => ({
		// `mbid` is the address the caller knows the album by; the rest comes
		// from the album's detail.
		mutationFn: ({
			albumId,
			expectedRevision,
			expectedListingRevision,
			stopWanted,
			forEveryone = false
		}: {
			mbid: string;
			albumId: string;
			expectedRevision: number;
			expectedListingRevision: number;
			stopWanted: boolean;
			/** An admin's word to remove what someone else has in their library. */
			forEveryone?: boolean;
		}) =>
			api.v3.DELETE(
				v3('/api/v3/library/albums/{id}', {
					path: { id: albumId },
					query: {
						expected_revision: expectedRevision,
						expected_listing_revision: expectedListingRevision,
						delete_files: true,
						stop_wanted: stopWanted,
						for_everyone: forEveryone
					}
				})
			),
		onSuccess: async (result, { mbid: requestedMbid }) => {
			const removedMbids = [requestedMbid, result.id].filter(
				(mbid, index, all) => all.indexOf(mbid) === index
			);
			for (const mbid of removedMbids) {
				libraryStore.removeMbid(mbid);
			}
			playerStore.dropTracks(result.removed_track_ids);
			try {
				await setQueryDataWithPersister<LibraryAlbumStatus>(
					LibraryQueryKeyFactory.album(authStore.user?.id, requestedMbid),
					(previous) =>
						previous
							? {
									...previous,
									in_library: false,
									track_count: 0,
									tracks: []
								}
							: previous
				);
			} catch (error) {
				console.error('Album removal cache update failed', error);
			}
		},
		effects: () => [catalogChanged(authStore.user?.id), anyWantedChanged()]
	}));
}

export function createForgetLibraryAlbumMutation() {
	return createAppMutation(() => ({
		mutationFn: ({
			albumId,
			expectedRevision,
			expectedListingRevision
		}: {
			albumId: string;
			expectedRevision: number;
			expectedListingRevision: number;
		}) =>
			api.v3.POST(v3('/api/v3/library/albums/{id}/forget', { path: { id: albumId } }), {
				expected_revision: expectedRevision,
				expected_listing_revision: expectedListingRevision
			}),
		effects: () => [catalogChanged(authStore.user?.id)]
	}));
}

// Re-invalidate the album status a few times after a rescan. The rescan endpoint
// returns 202 and refreshes the rows on a background task with no completion event,
// so a single immediate invalidation would only re-read the pre-rescan rows.
const RESCAN_REFRESH_DELAYS_MS = [2500, 6000];

export function createRescanAlbumMutation() {
	return createAppMutation(() => ({
		mutationFn: (mbid: string) =>
			api.v3.POST(v3('/api/v3/library/albums/{album_id}/rescan', { path: { album_id: mbid } })),
		onSuccess: (_data, mbid) => {
			const status = albumStatusChanged(authStore.user?.id, mbid);
			for (const delay of RESCAN_REFRESH_DELAYS_MS) {
				setTimeout(() => void applyEffects(status), delay);
			}
		},
		effects: (_data, mbid) => [albumStatusChanged(authStore.user?.id, mbid)]
	}));
}

export function createSaveLibraryScanScheduleMutation() {
	return createAppMutation(() => ({
		mutationFn: (schedule: LibraryScanSchedule) =>
			api.v3.PUT(v3('/api/v3/settings/library/schedule'), {
				scan_frequency: schedule.scan_frequency,
				daily_scan_time: schedule.daily_scan_time
			}),
		effects: () => [scanScheduleChanged()]
	}));
}

// Remove ONE library file by id: the orphan-review action and the matched
// track page's per-row action. Admin/trusted only (the route enforces it).
// Invalidates the album's coverage/status, its local copy on the album page
// AND the local-library lists, in the cache of the page that removed it.
export function createRemoveLibraryTrackMutation() {
	const client = useQueryClient();
	const changed = (albumMbid: string, albumId?: string) => {
		const userId = authStore.user?.id;
		return [
			albumStatusChanged(userId, albumMbid),
			albumLocalCopyChanged(userId, albumMbid),
			libraryCountsChanged(userId),
			albumRemovalsChanged(userId),
			localChanged(),
			...(albumId ? [editionPlansChanged(userId, albumId)] : [])
		];
	};
	return createAppMutation(
		() => ({
			// `albumId`, the library album's own id, also refreshes its edition plans.
			mutationFn: ({
				fileId,
				expectedRevision,
				forEveryone = false
			}: {
				fileId: string;
				expectedRevision: number;
				albumMbid: string;
				albumId?: string;
				/** An admin's word to remove what someone else has in their library. */
				forEveryone?: boolean;
			}) =>
				api.v3.DELETE(
					v3('/api/v3/library/tracks/{id}', {
						path: { id: fileId },
						query: { expected_revision: expectedRevision, for_everyone: forEveryone }
					})
				),
			onSuccess: (result) => playerStore.dropTracks(result.removed_track_ids),
			// A refusal for a moved revision means the page is old: read it again.
			onError: (error, { albumMbid, albumId }) => {
				if (!isStaleRevision(error)) return;
				void applyEffectsIn(client, changed(albumMbid, albumId)).catch((failure: unknown) =>
					console.error('Refreshing after a refused removal failed', failure)
				);
			},
			effects: (_data, { albumMbid, albumId }) => changed(albumMbid, albumId)
		}),
		client
	);
}

/**
 * Evict cached Cover Art Archive entries for one album and fetch fresh front
 * art at user priority (admin only). Busts cover image URLs on `found` and
 * invalidates local album/list queries so any stale `art_missing: true` clears.
 */
export function createRefreshAlbumCoverMutation() {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: (vars: RefreshAlbumCoverVars) =>
				api.v3.POST(v3('/api/v3/covers/refresh'), {
					local_album_id: vars.localAlbumId ?? null,
					release_mbid: vars.releaseMbid ?? null,
					release_group_mbid: vars.releaseGroupMbid ?? null
				}),
			onSuccess: (result, vars) => {
				if (result.outcome === 'found') {
					bumpCoverRefresh(
						[
							albumCoverRefreshKey(vars.localAlbumId),
							vars.releaseMbid,
							vars.releaseGroupMbid,
							...(vars.bustMbids ?? [])
						],
						result.cover_hash
					);
				}
			},
			effects: (result, vars) =>
				result.outcome === 'found' || result.outcome === 'missing'
					? [albumCoverRefreshed(authStore.user?.id, vars.localAlbumId)]
					: []
		}),
		client
	);
}

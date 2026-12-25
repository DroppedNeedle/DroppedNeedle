import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { errorMessage } from '$lib/api/errors';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import {
	applyEffects,
	createAppMutation,
	libraryAdminActed,
	libraryPlacesChanged,
	requestsChanged
} from '$lib/queries/effects';
import { bulkPlaceToast, placeToast, songsToast } from '../state/place';
import { LibraryQueryKeyFactory } from './LibraryQueryKeyFactory';

// A person's own library: Add and Remove act on albums and songs the server
// holds, by local id. No file moves. And the admin's picker of who has an
// album.

export type AlbumPerson = components['schemas']['AlbumPerson'];
export type AlbumSelectionFilter = components['schemas']['AlbumSelectionFilter'];

const LIBRARY_CHUNK = 100;
const SONG_CHUNK = 500;

async function addAlbums(albumIds: string[]) {
	if (albumIds.length <= LIBRARY_CHUNK) {
		return api.v3.POST(v3('/api/v3/me/library/albums'), { album_ids: albumIds });
	}
	const albums: components['schemas']['AlbumPlace'][] = [];
	for (let i = 0; i < albumIds.length; i += LIBRARY_CHUNK) {
		const res = await api.v3.POST(v3('/api/v3/me/library/albums'), {
			album_ids: albumIds.slice(i, i + LIBRARY_CHUNK)
		});
		albums.push(...res.albums);
	}
	return { albums };
}

async function addSongs(trackIds: string[]) {
	const tracks: components['schemas']['TrackPlace'][] = [];
	for (let i = 0; i < trackIds.length; i += SONG_CHUNK) {
		const res = await api.v3.POST(v3('/api/v3/me/library/tracks'), {
			track_ids: trackIds.slice(i, i + SONG_CHUNK)
		});
		tracks.push(...res.tracks);
	}
	return { tracks };
}

/** Add albums the server holds to the caller's library, or ask to when their adds wait. */
export const createAddToLibraryMutation = () =>
	createAppMutation(() => ({
		mutationFn: (albumIds: string[]) => addAlbums(albumIds),
		// A restricted person's add waits, though an album they have a part of stays theirs.
		onSuccess: (data) =>
			toastStore.show(
				placeToast(
					data.albums.map(({ place }) =>
						place === 'yours' && authStore.restricted ? 'waiting' : place
					)
				)
			),
		onError: (err) =>
			toastStore.show({ message: errorMessage(err, "Couldn't add that."), type: 'error' }),
		// What a partly held album lacks is requested.
		effects: () => [libraryPlacesChanged(authStore.user?.id), requestsChanged(authStore.user?.id)]
	}));

/** Add only these songs to the caller's library, or ask to when their adds wait. Nothing downloads. */
export const createAddSongsToLibraryMutation = () =>
	createAppMutation(() => ({
		mutationFn: (trackIds: string[]) => addSongs(trackIds),
		onSuccess: (data) => toastStore.show(songsToast(data.tracks.map((track) => track.place))),
		onError: (err) =>
			toastStore.show({ message: errorMessage(err, "Couldn't add that."), type: 'error' }),
		effects: () => [libraryPlacesChanged(authStore.user?.id)]
	}));

/** Bulk-add every matching unowned album on the server (minus optional exclusions). */
export const createAddMyLibraryFromViewMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { filter: AlbumSelectionFilter; excludeIds: string[] }) =>
			api.v3.POST(v3('/api/v3/me/library/albums/from-view'), {
				filter: vars.filter,
				exclude_ids: vars.excludeIds
			}),
		onSuccess: (data) => toastStore.show(bulkPlaceToast(data.added, data.waiting)),
		onError: (err) =>
			toastStore.show({
				message: errorMessage(err, "Couldn't add those albums."),
				type: 'error'
			}),
		effects: () => [libraryPlacesChanged(authStore.user?.id)]
	}));

/**
 * Says what a Remove did. Its Undo puts back what went, except for a
 * restricted person's Remove: adding it back would be a new ask, so they
 * confirm first and get no Undo.
 */
function showRemoved(cancel: boolean | undefined, undo: (() => Promise<unknown>) | null) {
	toastStore.show({
		message: cancel ? 'Ask cancelled.' : 'Removed from your library.',
		type: 'info',
		action:
			undo === null || (!cancel && authStore.restricted)
				? undefined
				: {
						label: 'Undo',
						run: () =>
							undo().then(
								() => applyEffects(libraryPlacesChanged(authStore.user?.id)),
								(err: unknown) =>
									toastStore.show({
										message: errorMessage(err, "Couldn't undo that."),
										type: 'error'
									})
							)
					}
	});
}

const removeFailed = (err: unknown) =>
	toastStore.show({ message: errorMessage(err, "Couldn't remove that."), type: 'error' });

/**
 * Take albums out of the caller's library, or cancel an ask still waiting
 * (`cancel`). Undo sends back what the server answered they had: adding the
 * albums again would bring songs they had left out.
 */
export const createRemoveFromLibraryMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { albumIds: string[]; cancel?: boolean }) =>
			api.v3.DELETE(v3('/api/v3/me/library/albums'), { album_ids: vars.albumIds }),
		onSuccess: ({ removed }, vars) =>
			showRemoved(
				vars.cancel,
				removed.length > 0
					? () => api.v3.POST(v3('/api/v3/me/library/restore'), { albums: removed })
					: null
			),
		onError: removeFailed,
		effects: () => [libraryPlacesChanged(authStore.user?.id)]
	}));

/** Take single songs out of the caller's library, or cancel an ask for them (`cancel`). */
export const createRemoveSongsFromLibraryMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { trackIds: string[]; cancel?: boolean }) =>
			api.v3.DELETE(v3('/api/v3/me/library/tracks'), { track_ids: vars.trackIds }),
		onSuccess: (_data, vars) => showRemoved(vars.cancel, () => addSongs(vars.trackIds)),
		onError: removeFailed,
		effects: () => [libraryPlacesChanged(authStore.user?.id)]
	}));

/** Every account and where one album stands in its library, for the admin's picker. */
export const getAlbumPeopleQuery = (getAlbumId: Getter<string>) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			enabled: Boolean(albumId) && authStore.isAdmin,
			queryKey: LibraryQueryKeyFactory.albumPeople(albumId),
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(
					v3('/api/v3/admin/users/library/albums/{album_id}', { path: { album_id: albumId } }),
					{ signal }
				)
		};
	});

/** An admin adds albums to people's libraries at once; nothing waits for approval. */
export const createAdminLibraryAddMutation = () =>
	createAppMutation(() => ({
		mutationFn: async (vars: { albumIds: string[]; userIds: string[] }) => {
			if (vars.albumIds.length <= LIBRARY_CHUNK) {
				return api.v3.POST(v3('/api/v3/admin/users/library/albums'), {
					album_ids: vars.albumIds,
					user_ids: vars.userIds
				});
			}
			const added: components['schemas']['PersonAlbumPlace'][] = [];
			for (let i = 0; i < vars.albumIds.length; i += LIBRARY_CHUNK) {
				const res = await api.v3.POST(v3('/api/v3/admin/users/library/albums'), {
					album_ids: vars.albumIds.slice(i, i + LIBRARY_CHUNK),
					user_ids: vars.userIds
				});
				added.push(...res.added);
			}
			return { added };
		},
		onSuccess: (_data, vars) =>
			toastStore.show({
				message:
					vars.userIds.length === 1
						? 'Added for 1 person.'
						: `Added for ${vars.userIds.length} people.`,
				type: 'success'
			}),
		onError: (err) =>
			toastStore.show({ message: errorMessage(err, "Couldn't add that."), type: 'error' }),
		effects: (_data, vars) => [libraryAdminActed(authStore.user?.id, vars.userIds)]
	}));

/** An admin bulk-adds every matching album from "In nobody's library" to people's libraries. */
export const createAdminLibraryAddFromViewMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { userIds: string[]; filter: AlbumSelectionFilter; excludeIds: string[] }) =>
			api.v3.POST(v3('/api/v3/admin/users/library/albums/from-view'), {
				user_ids: vars.userIds,
				filter: vars.filter,
				exclude_ids: vars.excludeIds
			}),
		onSuccess: (data, vars) =>
			toastStore.show(
				data.albums === 0
					? { message: 'No matching albums to add.', type: 'info' }
					: {
							message:
								vars.userIds.length === 1
									? `Added ${data.albums.toLocaleString()} ${data.albums === 1 ? 'album' : 'albums'} for 1 person.`
									: `Added ${data.albums.toLocaleString()} ${data.albums === 1 ? 'album' : 'albums'} for ${vars.userIds.length} people.`,
							type: 'success'
						}
			),
		onError: (err) =>
			toastStore.show({
				message: errorMessage(err, "Couldn't add those albums."),
				type: 'error'
			}),
		effects: (_data, vars) => [libraryAdminActed(authStore.user?.id, vars.userIds)]
	}));

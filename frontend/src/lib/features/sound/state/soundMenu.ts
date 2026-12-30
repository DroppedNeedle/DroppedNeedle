import { goto } from '$app/navigation';
import {
	AudioWaveform,
	Disc3,
	ListEnd,
	ListMusic,
	ListPlus,
	Map as MapIcon,
	Route
} from 'lucide-svelte';
import { readIntegrationStatus } from '$lib/features/home/queries/home.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { openGlobalPlaylistModal } from '$lib/features/playlists/state/playlistModal.svelte';
import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
import { withBasePath } from '$lib/utils/basePath';
import { localAlbumHref } from '$lib/utils/entityRoutes';
import { soundTrackToQueueItem, type SoundPlayableTrack } from '../queries/soundQueries.svelte';

export interface SoundSeedTrack {
	id: string;
	title: string;
	artist_name: string;
	/** Owning local library album id, when known (empty when only an MBID or cover URL is available). */
	album_id: string;
	/** MusicBrainz release-group MBID fallback when no local album_id is carried. */
	release_group_mbid?: string | null;
	/** Resolved cover URL fallback when no local album_id is carried. */
	cover_url?: string | null;
	album_title?: string | null;
	art_missing?: boolean;
	duration_seconds?: number | null;
}

/**
 * Sound Hub context-menu actions for any playable local library track.
 * Passes optional track metadata in SvelteKit navigation state for instant
 * frame-1 hydration on Sound Alchemy and Sonic Journeys, plus a one-shot
 * Sound Map jump when the owning local album id is present.
 * Shown only while sound analysis is enabled on the server.
 */
export function soundTrackMenuItems(
	localTrackId: string | null | undefined,
	soundEnabled: boolean = readIntegrationStatus()?.sound_analysis === true,
	seedTrack?: Omit<SoundSeedTrack, 'id'>
): MenuItem[] {
	if (!soundEnabled || !localTrackId) return [];
	const encoded = encodeURIComponent(localTrackId);
	const state: App.PageState = seedTrack
		? { soundSeedTrack: { id: localTrackId, ...seedTrack } }
		: {};
	const items: MenuItem[] = [
		{
			label: 'Sounds like this',
			icon: AudioWaveform,
			onclick: () => void goto(withBasePath(`/sound?tab=bench&seed=${encoded}`), { state })
		},
		{
			label: 'Sonic journey from here',
			icon: Route,
			onclick: () => void goto(withBasePath(`/sound?tab=journey&from=${encoded}`), { state })
		}
	];
	const albumId = seedTrack?.album_id?.trim() ?? '';
	if (albumId) {
		items.push({
			label: 'See on Sound Map',
			icon: MapIcon,
			iconClass: 'text-secondary',
			onclick: () =>
				void goto(
					withBasePath(`/sound?tab=map&album=${encodeURIComponent(albumId)}&track=${encoded}`),
					{ state }
				)
		});
	}
	return items;
}

/**
 * Full standard track context menu shared by Sound Hub lists
 * (Journeys, Tags, Clock, Map Inspector, and Sound Alchemy).
 */
export function soundHubTrackContextItems(
	track: SoundPlayableTrack & { playable?: boolean },
	options: { hideMapJump?: boolean } = {}
): MenuItem[] {
	const items: MenuItem[] = [];
	if (track.playable !== false) {
		const queueItem = soundTrackToQueueItem(track);
		items.push(
			{
				label: 'Play next',
				icon: ListMusic,
				onclick: () => playerStore.playMultipleNext([queueItem])
			},
			{
				label: 'Add to queue',
				icon: ListEnd,
				onclick: () => playerStore.addMultipleToQueue([queueItem])
			},
			{
				label: 'Add to playlist',
				icon: ListPlus,
				onclick: () => openGlobalPlaylistModal([queueItem])
			}
		);
	}
	if (track.album_id) {
		items.push({
			label: 'Go to album',
			icon: Disc3,
			onclick: () => void goto(localAlbumHref(track.album_id))
		});
	}
	const soundItems = soundTrackMenuItems(track.track_id, true, {
		title: track.title,
		artist_name: track.artist_name,
		album_id: options.hideMapJump ? '' : track.album_id,
		album_title: track.album_title,
		art_missing: track.art_missing,
		duration_seconds: track.duration_seconds
	});
	if (soundItems.length > 0) {
		items.push(...soundItems);
	}
	return items;
}

import { goto } from '$app/navigation';
import { AudioWaveform, Map as MapIcon, Route } from 'lucide-svelte';
import { readIntegrationStatus } from '$lib/features/home/queries/home.svelte';
import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
import { withBasePath } from '$lib/utils/basePath';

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
 * frame-1 hydration on By Ear Bench and Sonic Journeys, plus a one-shot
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

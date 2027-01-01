/**
 * The row context menu for PlaylistTrackList: queue and sound actions, local
 * marks, missing-song requests, owner album matching, Harmony, and remove.
 */
import {
	Disc3,
	Download,
	ExternalLink,
	Heart,
	Music,
	Plus,
	RotateCcw,
	Trash2,
	Undo2
} from 'lucide-svelte';
import type { PlaylistTrack } from '$lib/api/playlists';
import type { QueueItem } from '$lib/features/player/playback/types';
import { queueMenuItems } from '$lib/features/player/state/queueMenu';
import { soundTrackMenuItems } from '$lib/features/sound/state/soundMenu';
import { addWord } from '$lib/features/library/state/place';
import type { PlaylistRequestStateV3 } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
import { outsideLink } from '$lib/ui/outsideLink';
import { isValidMbid } from '$lib/utils/formatting';

type EntryState = PlaylistRequestStateV3['entries'][number];

interface TrackMenuContext {
	track: PlaylistTrack;
	entry: EntryState | undefined;
	isOwner: boolean;
	readonly: boolean;
	soundAnalysis: boolean;
	isFavorite: (localTrackId: string) => boolean;
	toggleFavorite: (localTrackId: string, favorited: boolean) => void;
	addAlbum: (albumId: string) => void;
	addSong: (songId: string) => void;
	requestAlbum: (track: PlaylistTrack) => void;
	requestSong: (track: PlaylistTrack) => void;
	openAlbumMatch: (track: PlaylistTrack) => void;
	clearAlbumMatch: (track: PlaylistTrack) => void;
	keepSpotifyAlbum: (track: PlaylistTrack) => void;
	removeTrack: (track: PlaylistTrack) => void;
	rowItems: (track: PlaylistTrack) => QueueItem[];
}

/**
 * Harmony opened on a song's Spotify album, where a person can add the
 * album, or its ISRCs, to MusicBrainz: the song finds its album once
 * MusicBrainz has it.
 */
function harmonyLink(albumId: string | null | undefined): string | undefined {
	if (!albumId) return undefined;
	const album = `https://open.spotify.com/album/${encodeURIComponent(albumId)}`;
	return outsideLink(`https://harmony.pulsewidth.org.uk/release?url=${encodeURIComponent(album)}`);
}

export function trackMenuItems(context: TrackMenuContext): MenuItem[] {
	const { track, entry, isOwner, readonly } = context;
	const items =
		track.place === 'waiting'
			? []
			: [
					...queueMenuItems(() => context.rowItems(track), {
						library: !!track.library_file_id
					}),
					...soundTrackMenuItems(track.library_file_id, context.soundAnalysis, {
						title: track.track_name,
						artist_name: track.artist_name,
						album_id: track.local_album_id ?? '',
						release_group_mbid:
							!track.local_album_id && !track.cover_url && isValidMbid(track.album_id)
								? track.album_id
								: null,
						cover_url: track.local_album_id ? null : (track.cover_url ?? null),
						album_title: track.album_name || null,
						art_missing: !track.cover_url,
						duration_seconds: track.duration ?? null
					})
				];
	const localTrackId = track.library_file_id;
	if (localTrackId && track.place !== 'waiting') {
		const fav = context.isFavorite(localTrackId);
		items.push({
			label: fav ? 'Remove from favourites' : 'Add to favourites',
			icon: Heart,
			onclick: () => context.toggleFavorite(localTrackId, !fav)
		});
	}
	const albumId = track.local_album_id;
	const songId = track.library_file_id;
	if (track.place === 'on_server' && songId) {
		items.push({
			label: addWord() === 'Ask' ? 'Ask to add song' : 'Add song',
			icon: Plus,
			onclick: () => context.addSong(songId)
		});
	}
	if (track.place === 'on_server' && albumId) {
		items.push({
			label: addWord() === 'Ask' ? 'Ask to add album' : 'Add album',
			icon: Plus,
			onclick: () => context.addAlbum(albumId)
		});
	}
	const state = entry?.state;
	if (state === 'requestable') {
		items.push({
			label: 'Request album',
			icon: Download,
			onclick: () => context.requestAlbum(track)
		});
	}
	if (state === 'requestable' || state === 'album_in_library') {
		items.push({
			label: 'Request just this song',
			icon: Music,
			onclick: () => context.requestSong(track)
		});
	}
	if (isOwner && entry) {
		if (state === 'no_album_yet') {
			items.push({
				label: 'Match album...',
				icon: Disc3,
				onclick: () => context.openAlbumMatch(track)
			});
		} else if (state !== 'finding_album') {
			items.push({
				label: 'Change matched album...',
				icon: Disc3,
				onclick: () => context.openAlbumMatch(track)
			});
		}
		if (entry.manual_match) {
			items.push({
				label: 'Clear manual match',
				icon: RotateCcw,
				onclick: () => context.clearAlbumMatch(track)
			});
		}
	}
	const harmony = state === 'no_album_yet' ? harmonyLink(entry?.spotify_album_id) : undefined;
	if (harmony) {
		items.push({
			label: 'Add to MusicBrainz',
			icon: ExternalLink,
			onclick: () => window.open(harmony, '_blank', 'noopener,noreferrer')
		});
	}
	if (isOwner && entry?.listed_on) {
		items.push({
			label: "Use Spotify's album",
			icon: Undo2,
			onclick: () => context.keepSpotifyAlbum(track)
		});
	}
	// Non-owners (public read-only view) cannot mutate the playlist.
	if (!readonly) {
		items.push({
			label: 'Remove',
			icon: Trash2,
			onclick: () => context.removeTrack(track)
		});
	}
	return items;
}

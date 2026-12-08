import type { components } from '$lib/api/v3/openapi';

export type RemoteSource = components['schemas']['SourceName'];
export type RemoteAccountMode = components['schemas']['AccountMode'];
export type RemoteAlbumPage = components['schemas']['RemotesAlbumPage'];
export type RemoteAlbum = components['schemas']['RemotesAlbumView'];
export type RemoteArtist = components['schemas']['RemotesArtistView'];
export type RemoteTrack = components['schemas']['RemotesTrackView'];
export type RemoteMatch = components['schemas']['MatchView'];
export type RemoteFolders = components['schemas']['FolderResolutionView'];
export type RemoteFolderSave = components['schemas']['FolderSave'];
export type RemoteFavorites = components['schemas']['FavoritesView'];
export type RemotePlaylist = components['schemas']['RemotesPlaylistSummary'];

export type BrowseHeroCard = {
	label: string;
	value: number | null;
	href: string;
	subtitle?: string;
	icon: 'disc' | 'users' | 'music';
};

export type RemoteArtistIndexEntry = components['schemas']['ArtistIndexEntry'];

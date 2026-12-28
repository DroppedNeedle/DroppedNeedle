import type { LibraryV3AlbumsParams } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import type { AlbumView } from '$lib/features/library/queries/types';
import { albumIntegrityChip, formatDrBadge } from './audioHealthBadges';

export const ALBUM_SORTS = {
	recent: 'Recently added',
	added_asc: 'Oldest added',
	release_date: 'Release date (newest)',
	release_date_asc: 'Release date (oldest)',
	title: 'Title A-Z',
	title_desc: 'Title Z-A',
	artist: 'Artist A-Z',
	artist_desc: 'Artist Z-A',
	server_plays: 'Most played on server',
	server_plays_asc: 'Least played on server'
} as const;

export type AlbumSort = keyof typeof ALBUM_SORTS | 'hearted';

export const ALBUM_COLUMN_LABELS = {
	artist: 'Artist',
	year: 'Release year',
	format: 'Format',
	dr: 'DR',
	health: 'Audio health',
	tracks: 'Tracks',
	added: 'Date added',
	serverPlays: 'Server plays'
} as const;

export type AlbumColumn = keyof typeof ALBUM_COLUMN_LABELS;

export const ALBUM_DEFAULT_COLUMNS: AlbumColumn[] = ['artist', 'year', 'format', 'tracks', 'added'];

export const ALBUM_COLUMN_SORTS: Partial<Record<AlbumColumn, readonly [AlbumSort, AlbumSort]>> = {
	artist: ['artist', 'artist_desc'],
	year: ['release_date_asc', 'release_date'],
	added: ['added_asc', 'recent'],
	serverPlays: ['server_plays_asc', 'server_plays']
};

export const ALBUM_MONO_COLUMNS = new Set<AlbumColumn>([
	'year',
	'dr',
	'tracks',
	'added',
	'serverPlays'
]);

export const ALBUM_SORT_MAP: Record<AlbumSort, Pick<LibraryV3AlbumsParams, 'sort' | 'order'>> = {
	recent: { sort: 'date_added', order: 'desc' },
	added_asc: { sort: 'date_added', order: 'asc' },
	release_date: { sort: 'year', order: 'desc' },
	release_date_asc: { sort: 'year', order: 'asc' },
	title: { sort: 'name', order: 'asc' },
	title_desc: { sort: 'name', order: 'desc' },
	artist: { sort: 'artist', order: 'asc' },
	artist_desc: { sort: 'artist', order: 'desc' },
	server_plays: { sort: 'server_plays', order: 'desc' },
	server_plays_asc: { sort: 'server_plays', order: 'asc' },
	hearted: {}
};

// Narrow rows omit unknown values rather than cluttering the sub-line.
export function compactAlbumColumnShown(
	column: AlbumColumn,
	album: AlbumView,
	serverPlays: number | undefined
): boolean {
	switch (column) {
		case 'artist':
			return Boolean(album.artist_name);
		case 'year':
			return album.year != null;
		case 'format':
			return Boolean(album.format);
		case 'dr':
			return formatDrBadge(album.dr_score) !== null;
		case 'health':
			return albumIntegrityChip(album.integrity_status) !== null;
		case 'tracks':
			return true;
		case 'added':
			return album.date_added != null;
		case 'serverPlays':
			return serverPlays !== undefined;
	}
}

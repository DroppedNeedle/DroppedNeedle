// What a Studio card can read, in the words its sentence uses. Each kind of
// source is one built-in read with the parameters its chips set; the
// answer comes back as items every block draws the same way, figures and
// meters. Nothing here asks the network: `data.svelte.ts` reads through
// the cards' shared reads.
import type { components } from '$lib/api/v3/openapi';
import {
	albumHref,
	albumHrefOrNull,
	artistHref,
	artistHrefOrNull,
	libraryAlbumHref,
	localAlbumHref,
	localArtistHref
} from '$lib/utils/entityRoutes';
import { withBasePath } from '$lib/utils/basePath';
import type { CardSettingValue, VisualSource } from '../queries/cards.svelte';
import type { CanonicalReadId } from '../runtime/manifest';
import type { DnEntityRef, DnPlayerState } from '../runtime/protocol';

type S = components['schemas'];

export type SourceKind =
	| 'albums'
	| 'tracks'
	| 'artists'
	| 'artist_albums'
	| 'artist_gap'
	| 'stats'
	| 'recent'
	| 'top_albums'
	| 'discover_pick'
	| 'requests'
	| 'concerts'
	| 'now_playing'
	| 'smart_playlist';

export const KIND_READ: Record<SourceKind, CanonicalReadId> = {
	albums: 'library.albums',
	tracks: 'library.tracks',
	artists: 'library.artists',
	artist_albums: 'library.artist_albums',
	artist_gap: 'library.artist_gap',
	stats: 'library.stats',
	recent: 'listening.recent',
	top_albums: 'listening.top_albums',
	discover_pick: 'discover.pick',
	requests: 'requests.mine',
	concerts: 'following.concerts',
	now_playing: 'player.now',
	smart_playlist: 'smart_playlists.tracks'
};

const READ_KIND = new Map(
	(Object.entries(KIND_READ) as [SourceKind, CanonicalReadId][]).map(([kind, read]) => [read, kind])
);

/** The kind a source's read is, or null for a read the Studio does not draw. */
export function kindOf(read: string): SourceKind | null {
	return READ_KIND.get(read as CanonicalReadId) ?? null;
}

/** The first chip of a sentence: what the source shows, in the order the menu lists them. */
export const KIND_LABELS: Record<SourceKind, string> = {
	albums: 'albums from my library',
	tracks: 'songs from my library',
	artists: 'artists from my library',
	artist_albums: "one artist's albums",
	artist_gap: 'albums missing from one artist',
	stats: "my library's numbers",
	recent: 'what I played lately',
	top_albums: 'my top albums this month',
	discover_pick: 'my next Discover pick',
	requests: 'my requests',
	concerts: 'gigs from artists I follow',
	now_playing: "what's playing",
	smart_playlist: 'songs from a smart playlist'
};

export const KINDS = Object.keys(KIND_LABELS) as SourceKind[];

/** Kinds that answer a list, whose sentence starts with a count. */
const COUNTED: ReadonlySet<SourceKind> = new Set([
	'albums',
	'tracks',
	'artists',
	'artist_albums',
	'artist_gap',
	'recent',
	'top_albums',
	'requests',
	'concerts',
	'smart_playlist'
]);

export const isCounted = (kind: SourceKind) => COUNTED.has(kind);

/** The parameters a new source of a kind starts with. */
export function startingParams(kind: SourceKind): Record<string, CardSettingValue> {
	switch (kind) {
		case 'albums':
			return { limit: 1, sort: 'random', changes: 'day' };
		case 'tracks':
			return { limit: 5, sort: 'random', changes: 'day' };
		case 'artists':
			return { limit: 5, sort: 'album_count', order: 'desc' };
		case 'stats':
		case 'discover_pick':
		case 'now_playing':
			return {};
		default:
			return { limit: 5 };
	}
}

// ---- chips ----

export type ChipId =
	| 'count'
	| 'genre'
	| 'decade'
	| 'format'
	| 'rated'
	| 'only'
	| 'order'
	| 'changes'
	| 'artist'
	| 'smart';

/** The chips after the first, in sentence order. */
export function chipsOf(kind: SourceKind, params: Record<string, CardSettingValue>): ChipId[] {
	const shuffled = params.sort === 'random';
	switch (kind) {
		case 'albums':
			return [
				'genre',
				'decade',
				'format',
				'rated',
				'only',
				'order',
				...(shuffled ? (['changes'] as const) : [])
			];
		case 'tracks':
			return ['genre', 'format', 'only', 'order', ...(shuffled ? (['changes'] as const) : [])];
		case 'artists':
			return ['only', 'order'];
		case 'artist_albums':
		case 'artist_gap':
			return ['artist'];
		case 'smart_playlist':
			return ['smart'];
		default:
			return [];
	}
}

/** The word before a chip: "genre [Jazz]". */
export const CHIP_LEADS: Record<ChipId, string> = {
	count: 'Show',
	genre: 'genre',
	decade: 'decade',
	format: 'format',
	rated: 'rated',
	only: 'from',
	order: 'order',
	changes: 'changes',
	artist: 'artist',
	smart: 'list'
};

export interface ChipOption {
	value: string;
	label: string;
}

export const COUNT_CHOICES = [1, 3, 4, 5, 8, 12] as const;

export const ORDER_CHOICES: Partial<Record<SourceKind, readonly ChipOption[]>> = {
	albums: [
		{ value: 'random', label: 'shuffled' },
		{ value: 'rediscover', label: 'least played lately' },
		{ value: 'date_added', label: 'newest added' },
		{ value: 'year', label: 'newest release' },
		{ value: 'name', label: 'A to Z' }
	],
	tracks: [
		{ value: 'random', label: 'shuffled' },
		{ value: 'date_added', label: 'newest added' },
		{ value: 'title', label: 'A to Z' }
	],
	artists: [
		{ value: 'album_count', label: 'most albums' },
		{ value: 'my_plays', label: 'most played' },
		{ value: 'date_added', label: 'newest added' },
		{ value: 'name', label: 'A to Z' }
	]
};

/** Sorts that read newest or most first. */
const DESCENDING = new Set(['date_added', 'year', 'album_count', 'my_plays']);

export const CHANGES_CHOICES: readonly ChipOption[] = [
	{ value: 'day', label: 'each day' },
	{ value: 'week', label: 'each week' },
	{ value: 'visit', label: 'each visit' }
];

export const RATED_CHOICES: readonly ChipOption[] = [
	{ value: '', label: 'any rating' },
	{ value: '5', label: '5 stars' },
	{ value: '4', label: '4 stars or more' },
	{ value: '3', label: '3 stars or more' }
];

export const ONLY_CHOICES: readonly ChipOption[] = [
	{ value: '', label: 'everything' },
	{ value: 'favorites', label: 'my favourites' }
];

const text = (value: CardSettingValue | undefined) => (typeof value === 'string' ? value : '');
const num = (value: CardSettingValue | undefined) => (typeof value === 'number' ? value : null);

/** What a chip shows now, in the sentence. */
export function chipLabel(chip: ChipId, source: VisualSource): string {
	const params = source.params ?? {};
	const kind = kindOf(source.read);
	switch (chip) {
		case 'count':
			return String(num(params.limit) ?? 1);
		case 'genre':
			return text(params.genre) || 'any';
		case 'decade': {
			const decade = num(params.decade);
			return decade ? `${decade}s` : 'any';
		}
		case 'format':
			if (params.lossless === true) return 'lossless';
			return text(params.format).toUpperCase() || 'any';
		case 'rated':
			return (
				RATED_CHOICES.find((each) => each.value === String(num(params.rating) ?? ''))?.label ??
				'any rating'
			);
		case 'only':
			return params.favorites === true ? 'my favourites' : 'everything';
		case 'order':
			return (
				(kind ? ORDER_CHOICES[kind] : undefined)?.find((each) => each.value === text(params.sort))
					?.label ?? 'A to Z'
			);
		case 'changes':
			return (
				CHANGES_CHOICES.find((each) => each.value === text(params.changes))?.label ?? 'each visit'
			);
		case 'artist':
		case 'smart':
			return source.label?.trim() || (chip === 'artist' ? 'pick an artist' : 'pick a list');
	}
}

/** Sets one chip's value on a source's parameters, keeping the rest. */
export function setChip(source: VisualSource, chip: ChipId, value: string): void {
	const params = { ...(source.params ?? {}) };
	const kind = kindOf(source.read);
	switch (chip) {
		case 'count':
			params.limit = Math.min(Math.max(Number(value) || 1, 1), 12);
			break;
		case 'genre':
			if (value) params.genre = value;
			else delete params.genre;
			break;
		case 'decade':
			if (value) params.decade = Number(value);
			else delete params.decade;
			break;
		case 'format':
			delete params.lossless;
			delete params.format;
			if (value === 'lossless') params.lossless = true;
			else if (value) params.format = value;
			break;
		case 'rated':
			if (value) {
				params.rating = Number(value);
				params.rating_mode = 'at_least';
			} else {
				delete params.rating;
				delete params.rating_mode;
			}
			break;
		case 'only':
			if (value === 'favorites') params.favorites = true;
			else delete params.favorites;
			break;
		case 'order':
			params.sort = value;
			if (DESCENDING.has(value)) params.order = 'desc';
			else delete params.order;
			if (value === 'my_plays') params.include_play_stats = true;
			else delete params.include_play_stats;
			if (value === 'random') params.changes = text(params.changes) || 'day';
			else delete params.changes;
			if (kind === 'albums' && value !== 'random') delete params.seed;
			break;
		case 'changes':
			params.changes = value;
			break;
		case 'artist':
		case 'smart':
			break;
	}
	source.params = params;
}

// ---- in words ----

const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`;

const KIND_NOUNS: Partial<Record<SourceKind, [string, string]>> = {
	albums: ['album', 'albums'],
	tracks: ['song', 'songs'],
	artists: ['artist', 'artists'],
	artist_albums: ['album', 'albums'],
	artist_gap: ['missing album', 'missing albums'],
	recent: ['thing played lately', 'things played lately'],
	top_albums: ['top album', 'top albums'],
	requests: ['request', 'requests'],
	concerts: ['gig', 'gigs'],
	smart_playlist: ['song', 'songs']
};

/** The source in one line: "1 album from my library · Jazz · 5 stars · changes each day". */
export function sourceSummary(source: VisualSource): string {
	const kind = kindOf(source.read);
	if (!kind) return source.label?.trim() || source.read;
	const params = source.params ?? {};
	const parts: string[] = [];
	const noun = KIND_NOUNS[kind];
	const limit = num(params.limit) ?? 1;
	switch (kind) {
		case 'albums':
		case 'tracks':
		case 'artists':
			parts.push(`${plural(limit, noun?.[0] ?? '', noun?.[1] ?? '')} from my library`);
			break;
		case 'artist_albums':
			parts.push(`${plural(limit, 'album', 'albums')} by ${chipLabel('artist', source)}`);
			break;
		case 'artist_gap':
			parts.push(`albums missing from ${chipLabel('artist', source)}`);
			break;
		case 'smart_playlist':
			parts.push(`${plural(limit, 'song', 'songs')} from ${chipLabel('smart', source)}`);
			break;
		default:
			parts.push(KIND_LABELS[kind]);
	}
	for (const chip of chipsOf(kind, params)) {
		if (chip === 'artist' || chip === 'smart') continue;
		const label = chipLabel(chip, source);
		if (label === 'any' || label === 'any rating' || label === 'everything') continue;
		parts.push(chip === 'changes' ? `changes ${label}` : label);
	}
	return parts.join(' · ');
}

/** What the card says when its source answers nothing: "No 5-star jazz yet". */
export function emptyLine(source: VisualSource): string {
	const kind = kindOf(source.read);
	const params = source.params ?? {};
	const genre = text(params.genre).toLowerCase();
	switch (kind) {
		case 'albums':
		case 'tracks':
		case 'artists': {
			const rating = num(params.rating);
			const decade = num(params.decade);
			const words = [
				params.favorites === true ? 'favourite' : '',
				rating ? `${rating}-star` : '',
				decade ? `${decade}s` : '',
				params.lossless === true ? 'lossless' : text(params.format).toUpperCase(),
				genre
			].filter(Boolean);
			const noun = kind === 'albums' ? (genre ? '' : 'albums') : (KIND_NOUNS[kind]?.[1] ?? '');
			return `No ${[...words, noun].filter(Boolean).join(' ')} yet`;
		}
		case 'artist_albums':
			return source.label ? `No albums by ${source.label}` : 'Pick an artist';
		case 'artist_gap':
			return source.label ? `Nothing missing from ${source.label}` : 'Pick an artist';
		case 'stats':
			return 'The library is empty';
		case 'recent':
			return 'Nothing played yet';
		case 'top_albums':
			return 'Nothing played this month';
		case 'discover_pick':
			return 'No pick waiting';
		case 'requests':
			return 'No requests';
		case 'concerts':
			return 'No gigs coming up';
		case 'now_playing':
			return 'Nothing playing';
		case 'smart_playlist':
			return source.label ? `${source.label} is empty` : 'Pick a list';
		default:
			return 'Nothing to show';
	}
}

// ---- fields ----

export interface FieldSpec {
	id: string;
	label: string;
}

const F = (id: string, label: string): FieldSpec => ({ id, label });
const ALBUM_FIELDS = [
	F('title', 'Album title'),
	F('artist', 'Artist name'),
	F('year', 'Year'),
	F('format', 'Format'),
	F('tracks', 'Tracks'),
	F('added', 'Date added')
];
const SONG_FIELDS = [
	F('title', 'Song title'),
	F('artist', 'Artist name'),
	F('album', 'Album title'),
	F('year', 'Year'),
	F('format', 'Format'),
	F('genre', 'Genre')
];

/** What "Shows" offers for a source's items. */
export const KIND_FIELDS: Record<SourceKind, readonly FieldSpec[]> = {
	albums: ALBUM_FIELDS,
	artist_albums: ALBUM_FIELDS,
	tracks: SONG_FIELDS,
	smart_playlist: SONG_FIELDS,
	artists: [F('title', 'Artist name'), F('albums', 'Albums'), F('tracks', 'Songs')],
	artist_gap: [F('title', 'Album title'), F('artist', 'Artist name'), F('year', 'Year')],
	recent: [F('title', 'Title'), F('artist', 'Artist name'), F('year', 'Year')],
	top_albums: [F('title', 'Album title'), F('artist', 'Artist name'), F('plays', 'Plays')],
	discover_pick: [
		F('title', 'Album title'),
		F('artist', 'Artist name'),
		F('year', 'Year'),
		F('reason', 'Why this')
	],
	requests: [F('title', 'Album title'), F('artist', 'Artist name'), F('status', 'Status')],
	concerts: [
		F('artist', 'Artist name'),
		F('event', 'Event'),
		F('venue', 'Venue'),
		F('city', 'City'),
		F('date', 'Date')
	],
	now_playing: [F('title', 'Song title'), F('artist', 'Artist name'), F('album', 'Album title')],
	stats: []
};

export interface FigureSpec {
	id: string;
	label: string;
}

/** What a Figure can count from a source. */
export function figuresOf(kind: SourceKind | null): readonly FigureSpec[] {
	if (kind === 'stats') {
		return [
			F('albums', 'Albums'),
			F('artists', 'Artists'),
			F('tracks', 'Songs'),
			F('plays', 'My plays'),
			F('favourites', 'Favourite albums'),
			F('lossless', 'Lossless share')
		];
	}
	if (kind && COUNTED.has(kind)) return [F('count', 'How many')];
	return [];
}

/** What a Meter can draw from a source. */
export function metersOf(kind: SourceKind | null): readonly FigureSpec[] {
	if (kind === 'stats')
		return [F('lossless', 'Lossless share'), F('favourites', 'Favourite share')];
	if (kind === 'artist_albums') return [F('gap', 'Albums held, with the gap')];
	return [];
}

// ---- answers ----

export interface ItemArt {
	kind: 'album' | 'artist';
	albumId?: string;
	mbid?: string;
	available?: boolean;
	artMissing: boolean;
	/**
	 * A cover address the server already chose (one of its own image routes),
	 * drawn as it is. Only the library's own album and song views say whether
	 * an album has art of its own, so only they name `albumId`.
	 */
	customUrl?: string | null;
	localId?: string | null;
}

export interface GigFacts {
	day: string;
	month: string;
	weekday: string;
	place: string;
}

/** One thing a source answered, as every block draws it. */
export interface VisualItem {
	key: string;
	kind: 'album' | 'artist' | 'track' | 'release' | 'request' | 'concert';
	title: string;
	/** Display text for each field "Shows" can pick, where the item has it. */
	fields: Record<string, string>;
	year: number | null;
	format: string | null;
	genre: string | null;
	lossless: boolean;
	inLibrary: boolean;
	art: ItemArt | null;
	href: string | null;
	play: DnEntityRef | null;
	gig?: GigFacts;
}

export interface Figure {
	value: string;
	unit: string;
}

export type Meter =
	| { kind: 'bar'; share: number; sentence: string }
	| {
			kind: 'gap';
			held: { key: string; year: number | null; item: VisualItem }[];
			year: number | null;
			sentence: string;
	  };

export interface SourceAnswer {
	items: VisualItem[];
	total: number | null;
	figures: Record<string, Figure>;
	meters: Record<string, Meter>;
	/** Where the player is, for a now-playing source. */
	player?: { index: number; length: number; playing: boolean };
}

const LOSSLESS = new Set(['flac', 'alac', 'wav', 'aiff', 'aif', 'ape', 'wv', 'dsf', 'dff']);
export const isLossless = (format: string | null | undefined) =>
	Boolean(format && LOSSLESS.has(format.toLowerCase()));

function fields(
	entries: Record<string, string | number | null | undefined>
): Record<string, string> {
	const out: Record<string, string> = {};
	for (const [key, value] of Object.entries(entries)) {
		if (value !== null && value !== undefined && value !== '') out[key] = String(value);
	}
	return out;
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

function addedLine(seconds: number | null | undefined): string | null {
	if (!seconds) return null;
	const date = new Date(seconds * 1000);
	return `Added ${date.getDate()} ${MONTHS[date.getMonth()]} ${date.getFullYear()}`;
}

function fromAlbum(album: S['AlbumView']): VisualItem {
	return {
		key: album.id,
		kind: 'album',
		title: album.title,
		fields: fields({
			title: album.title,
			artist: album.artist_name,
			year: album.year,
			format: album.format?.toUpperCase(),
			tracks: plural(album.track_count, 'track', 'tracks'),
			added: addedLine(album.date_added)
		}),
		year: album.year ?? null,
		format: album.format ?? null,
		genre: null,
		lossless: isLossless(album.format),
		inLibrary: true,
		art: {
			kind: 'album',
			albumId: album.id,
			mbid: album.release_group_mbid ?? '',
			available: album.cover_available,
			artMissing: album.art_missing
		},
		href: libraryAlbumHref(album),
		play: {
			kind: 'album',
			id: album.id,
			art_missing: album.art_missing,
			release_group_mbid: album.release_group_mbid ?? null
		}
	};
}

function fromTrack(track: S['TrackView']): VisualItem {
	return {
		key: track.id,
		kind: 'track',
		title: track.title,
		fields: fields({
			title: track.title,
			artist: track.artist_name,
			album: track.album_title,
			year: track.year,
			format: track.format?.toUpperCase(),
			genre: track.genre
		}),
		year: track.year ?? null,
		format: track.format ?? null,
		genre: track.genre ?? null,
		lossless: isLossless(track.format),
		inLibrary: true,
		art: {
			kind: 'album',
			albumId: track.album_id,
			mbid: track.release_group_mbid ?? '',
			available: track.cover_available,
			artMissing: track.art_missing
		},
		href: localAlbumHref(track.album_id),
		play: { kind: 'track', id: track.id, album_id: track.album_id }
	};
}

function fromArtist(artist: S['ArtistView']): VisualItem {
	return {
		key: artist.id,
		kind: 'artist',
		title: artist.name,
		fields: fields({
			title: artist.name,
			albums: plural(artist.album_count, 'album', 'albums'),
			tracks: plural(artist.track_count, 'song', 'songs')
		}),
		year: null,
		format: null,
		genre: null,
		lossless: false,
		inLibrary: true,
		art: {
			kind: 'artist',
			mbid: artist.artist_mbid ?? '',
			localId: artist.id,
			artMissing: artist.art_missing
		},
		href: artistHrefOrNull(artist.artist_mbid) ?? localArtistHref(artist.id),
		play: null
	};
}

function fromGap(album: S['ArtistGapAlbum']): VisualItem {
	return {
		key: album.release_group_mbid,
		kind: 'release',
		title: album.title,
		fields: fields({ title: album.title, artist: album.artist_name, year: album.year }),
		year: album.year ?? null,
		format: null,
		genre: null,
		lossless: false,
		inLibrary: false,
		art: {
			kind: 'album',
			mbid: album.release_group_mbid,
			customUrl: album.cover_url ?? null,
			artMissing: album.art_missing
		},
		href: albumHref(album.release_group_mbid),
		play: null
	};
}

function fromRef(album: S['AlbumRef'], extra: Record<string, string | null> = {}): VisualItem {
	const local = album.local_id ?? null;
	return {
		key: local ?? album.musicbrainz_id ?? album.title,
		kind: 'album',
		title: album.title,
		fields: fields({
			title: album.title,
			artist: album.artist_name,
			year: album.year,
			plays: album.listen_count ? plural(album.listen_count, 'play', 'plays') : null,
			...extra
		}),
		year: album.year ?? null,
		format: null,
		genre: null,
		lossless: false,
		inLibrary: album.in_library,
		art: {
			kind: 'album',
			mbid: album.musicbrainz_id ?? '',
			customUrl: album.cover_url ?? null,
			artMissing: false
		},
		href: local ? localAlbumHref(local) : albumHrefOrNull(album.musicbrainz_id),
		play: local ? { kind: 'album', id: local } : null
	};
}

function fromSection(item: S['SectionItem']): VisualItem | null {
	switch (item.kind) {
		case 'album':
			return fromRef(item);
		case 'artist':
			return {
				key: item.local_id ?? item.musicbrainz_id ?? item.name,
				kind: 'artist',
				title: item.name,
				fields: fields({ title: item.name, artist: item.name }),
				year: null,
				format: null,
				genre: null,
				lossless: false,
				inLibrary: item.in_library,
				art: {
					kind: 'artist',
					mbid: item.musicbrainz_id ?? '',
					localId: item.local_id ?? null,
					artMissing: false
				},
				href: artistHrefOrNull(item.musicbrainz_id) ?? artistHrefOrNull(item.local_id),
				play: null
			};
		case 'track':
			return {
				key: `${item.local_album_id ?? ''}:${item.title}:${item.listened_at ?? ''}`,
				kind: 'track',
				title: item.title,
				fields: fields({ title: item.title, artist: item.artist_name, album: item.album_name }),
				year: null,
				format: null,
				genre: null,
				lossless: false,
				inLibrary: Boolean(item.local_album_id),
				art: {
					kind: 'album',
					customUrl: item.cover_url ?? null,
					artMissing: false
				},
				href: albumHrefOrNull(item.local_album_id),
				play: null
			};
		default:
			return null;
	}
}

const STATUS_WORDS: Record<S['RequestStatus'], string> = {
	pending: 'Waiting',
	queued: 'Queued',
	downloading: 'Downloading',
	awaiting_approval: 'Waiting for approval',
	cancelling: 'Cancelling',
	cancelled: 'Cancelled',
	failed: 'Failed',
	imported: 'In the library',
	incomplete: 'Incomplete',
	rejected: 'Turned down'
};

function fromRequest(request: S['RequestItem']): VisualItem {
	return {
		key: `${request.musicbrainz_id}:${request.requested_at}`,
		kind: 'request',
		title: request.track_title ?? request.album_title,
		fields: fields({
			title: request.track_title ?? request.album_title,
			artist: request.artist_name,
			status: STATUS_WORDS[request.status]
		}),
		year: request.year ?? null,
		format: null,
		genre: null,
		lossless: false,
		inLibrary: request.in_library === true,
		art: {
			kind: 'album',
			mbid: request.musicbrainz_id,
			customUrl: request.cover_url ?? null,
			artMissing: false
		},
		href: withBasePath('/requests'),
		play: null
	};
}

function fromConcert(concert: S['Concert']): VisualItem {
	const [year, month, day] = concert.local_date.split('-').map(Number);
	const date = new Date(year ?? 1970, (month ?? 1) - 1, day ?? 1);
	const place = concert.city ?? concert.matched_city;
	const gig: GigFacts = {
		day: String(date.getDate()),
		month: (MONTHS[date.getMonth()] ?? '').toUpperCase(),
		weekday: (DAYS[date.getDay()] ?? '').toUpperCase(),
		place
	};
	return {
		key: `${concert.source}:${concert.source_event_id}`,
		kind: 'concert',
		title: concert.artist_name,
		fields: fields({
			title: concert.artist_name,
			artist: concert.artist_name,
			event: concert.event_name,
			venue: concert.venue_name,
			city: place,
			date: `${DAYS[date.getDay()]} ${date.getDate()} ${MONTHS[date.getMonth()]}`
		}),
		year: null,
		format: null,
		genre: null,
		lossless: false,
		inLibrary: false,
		art: { kind: 'artist', mbid: concert.artist_mbid, artMissing: false },
		href: artistHref(concert.artist_mbid),
		play: null,
		gig
	};
}

function fromPlayer(now: DnPlayerState): VisualItem | null {
	const track = now.track;
	if (!track) return null;
	return {
		key: track.id || track.title,
		kind: 'track',
		title: track.title,
		fields: fields({ title: track.title, artist: track.artist, album: track.album }),
		year: null,
		format: track.format ?? null,
		genre: null,
		lossless: isLossless(track.format),
		inLibrary: Boolean(track.album_id),
		art: track.album_id ? { kind: 'album', albumId: track.album_id, artMissing: false } : null,
		href: albumHrefOrNull(track.album_id),
		play: null
	};
}

function share(part: number, whole: number) {
	return whole > 0 ? Math.min(Math.max(part / whole, 0), 1) : 0;
}

const percent = (value: number) => `${Math.round(value * 100)}%`;

function statsAnswer(stats: S['StatsView']): SourceAnswer {
	const lossless = share(stats.lossless_tracks, stats.total_tracks);
	const favourites = share(stats.favorite_albums, stats.total_albums);
	const count = (value: number) => value.toLocaleString();
	return {
		items: [],
		total: null,
		figures: {
			albums: { value: count(stats.total_albums), unit: 'Albums' },
			artists: { value: count(stats.total_artists), unit: 'Artists' },
			tracks: { value: count(stats.total_tracks), unit: 'Songs' },
			plays: { value: count(stats.your_plays), unit: 'Plays' },
			favourites: { value: count(stats.favorite_albums), unit: 'Favourites' },
			lossless: { value: percent(lossless), unit: 'Lossless' }
		},
		meters: {
			lossless: {
				kind: 'bar',
				share: lossless,
				sentence: `${percent(lossless)} of songs lossless`
			},
			favourites: {
				kind: 'bar',
				share: favourites,
				sentence: `${percent(favourites)} of albums are favourites`
			}
		}
	};
}

function listAnswer(kind: SourceKind, items: VisualItem[], total: number | null): SourceAnswer {
	const noun = KIND_NOUNS[kind] ?? ['item', 'items'];
	const count = total ?? items.length;
	return {
		items,
		total,
		figures: { count: { value: count.toLocaleString(), unit: count === 1 ? noun[0] : noun[1] } },
		meters: {}
	};
}

const isObject = (value: unknown): value is Record<string, unknown> =>
	typeof value === 'object' && value !== null;

/**
 * A read's answer as items, figures and meters. A shape the read does not
 * answer with reads as nothing, never as an error the card cannot show.
 */
export function toAnswer(kind: SourceKind, data: unknown): SourceAnswer {
	const empty: SourceAnswer = { items: [], total: 0, figures: {}, meters: {} };
	if (!isObject(data) && kind !== 'discover_pick') return listAnswer(kind, [], 0);
	switch (kind) {
		case 'albums':
		case 'artist_albums': {
			const page = data as unknown as S['AlbumPage'];
			return listAnswer(kind, (page.items ?? []).map(fromAlbum), page.total ?? null);
		}
		case 'tracks':
		case 'smart_playlist': {
			const page = data as unknown as { items?: S['TrackView'][]; total?: number | null };
			return listAnswer(kind, (page.items ?? []).map(fromTrack), page.total ?? null);
		}
		case 'artists': {
			const page = data as unknown as S['ArtistPage'];
			return listAnswer(kind, (page.items ?? []).map(fromArtist), page.total ?? null);
		}
		case 'artist_gap': {
			const gap = data as unknown as S['ArtistGapResponse'];
			const missing = (gap.missing ?? []).map(fromGap);
			return listAnswer(kind, missing, missing.length);
		}
		case 'stats':
			return statsAnswer(data as unknown as S['StatsView']);
		case 'recent':
		case 'top_albums': {
			const shelf = data as unknown as { items?: S['SectionItem'][] };
			const items = (shelf.items ?? [])
				.map(fromSection)
				.filter((item): item is VisualItem => item !== null);
			return listAnswer(kind, items, null);
		}
		case 'discover_pick': {
			const preview = (isObject(data) ? data : null) as S['DiscoverPreview'] | null;
			const next = preview?.next;
			return listAnswer(kind, next ? [fromRef(next.album, { reason: next.reason })] : [], null);
		}
		case 'requests': {
			const active = data as unknown as S['ActiveRequestsResponse'];
			return listAnswer(kind, (active.items ?? []).map(fromRequest), active.count ?? null);
		}
		case 'concerts': {
			const concerts = data as unknown as S['ConcertsResponse'];
			return listAnswer(kind, (concerts.items ?? []).map(fromConcert), concerts.total ?? null);
		}
		case 'now_playing': {
			const now = data as unknown as DnPlayerState;
			const item = fromPlayer(now);
			return {
				...listAnswer(kind, item ? [item] : [], null),
				player: {
					index: (now.queue_index ?? 0) + 1,
					length: now.queue_length ?? 0,
					playing: now.playing
				}
			};
		}
		default:
			return empty;
	}
}

/** The meter that pairs an artist's albums with the gap source for the same artist. */
export function gapMeter(albums: SourceAnswer, gap: SourceAnswer | null): Meter {
	const held = albums.items.map((item) => ({ key: item.key, year: item.year, item }));
	const missing = gap?.items.length ?? 0;
	const year = gap?.items.find((item) => item.year !== null)?.year ?? null;
	const total = held.length + missing;
	return {
		kind: 'gap',
		held,
		year,
		sentence: gap
			? `${held.length} of ${total} on your shelves`
			: `${plural(held.length, 'album', 'albums')} on your shelves`
	};
}

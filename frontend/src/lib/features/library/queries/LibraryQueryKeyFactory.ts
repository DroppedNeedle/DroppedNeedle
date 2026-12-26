import type { components } from '$lib/api/v3/openapi';
import { ADMIN, key, userScope } from '$lib/queries/keys';

export type LibraryV3UserId = string | null | undefined;

type Schemas = components['schemas'];

// A long list's params, without its cursor: a list's pages share one key.
export interface LibraryV3AlbumsParams {
	/** Which albums the list draws from: the caller's library (default), the server, or (admins) nobody's. */
	view?: Schemas['LibraryViewKind'];
	includeServerPlays?: boolean;
	missingTracks?: boolean;
	limit: number;
	sort?: Schemas['AlbumListSort'];
	order?: Schemas['ListOrder'];
	q?: string;
	artistId?: string;
	decade?: number;
	format?: string;
	/** Primary formats to keep, or with `formatMode: 'without'` to hide. */
	formats?: string[];
	formatMode?: Schemas['FormatMode'];
	/** Only albums with at least this many tracks in the library. */
	minTracks?: number;
	/** Read `minTracks` the other way: only albums with fewer. */
	tracksBelow?: boolean;
	/** Only albums the caller rated: this many stars, see `ratingMode`. */
	rating?: number;
	/** `at_least` (default) this many stars or more; `at_most` or fewer. */
	ratingMode?: Schemas['RatingMode'];
	/** Only the caller's favourites; without a sort, the newest first. */
	favorites?: boolean;
	/** JSON-encoded compound rule group (`AlbumRuleGroup`). */
	ruleGroup?: string;
	/** The shuffle `sort: 'random'` reads by position; read only by the block reads. */
	seed?: number;
}

export interface LibraryV3ArtistsParams {
	/** Which albums the list draws from: the caller's library (default), the server, or (admins) nobody's. */
	view?: Schemas['LibraryViewKind'];
	limit: number;
	sort?: Schemas['ArtistListSort'];
	order?: Schemas['ListOrder'];
	q?: string;
	scope?: Schemas['ArtistListScope'];
	/** Only artists with at least this many tracks in the library. */
	minTracks?: number;
	/** Read `minTracks` the other way: only artists with fewer. */
	tracksBelow?: boolean;
	/** Only artists the caller rated: this many stars, see `ratingMode`. */
	rating?: number;
	/** `at_least` (default) this many stars or more; `at_most` or fewer. */
	ratingMode?: Schemas['RatingMode'];
	/** Only the caller's favourites; without a sort, the newest first. */
	favorites?: boolean;
	/** JSON-encoded compound rule group (`ArtistRuleGroup`). */
	ruleGroup?: string;
	/** The caller's play figures for each artist on a page; the letters route reads none. */
	includePlayStats?: boolean;
	includeServerPlays?: boolean;
}

export interface LibraryV3TracksParams {
	/** Which albums the list draws from: the caller's library (default), the server, or (admins) nobody's. */
	view?: Schemas['LibraryViewKind'];
	limit: number;
	sort?: Schemas['TrackListSort'];
	order?: Schemas['ListOrder'];
	q?: string;
	albumId?: string;
	artistId?: string;
	genre?: string;
	/** Track formats to keep, or with `formatMode: 'without'` to hide. */
	formats?: string[];
	formatMode?: Schemas['FormatMode'];
	/** Only tracks the caller rated: this many stars, see `ratingMode`. */
	rating?: number;
	/** `at_least` (default) this many stars or more; `at_most` or fewer. */
	ratingMode?: Schemas['RatingMode'];
	/** Only the caller's favourites; without a sort, the newest first. */
	favorites?: boolean;
	/** JSON-encoded compound rule group (`TrackRuleGroup`). */
	ruleGroup?: string;
	/** The shuffle `sort: 'random'` reads by position; read only by the block reads. */
	seed?: number;
	/** The caller's play figures for each track on a page; the letters route reads none. */
	includePlayStats?: boolean;
	includeServerPlays?: boolean;
}

/** A long list's params for its letter index: the filters and order, no page size. */
export type LibraryV3LettersParams<P> = Omit<P, 'limit' | 'seed'>;

/** A stored review state, `resolved` (approved or dismissed) or `all`. */
export type LibraryReviewState =
	'pending' | 'approved' | 'rejected' | 'dismissed' | 'excluded' | 'resolved' | 'all';

export type LibraryReviewSort = components['schemas']['ReviewSort'];

export interface LibraryReviewParams {
	limit: number;
	state?: LibraryReviewState;
	search?: string;
	reasonCode?: string;
	rootId?: string;
	policy?: 'automatic' | 'local_metadata' | 'excluded';
	jobState?: 'queued' | 'running' | 'deferred' | 'succeeded' | 'failed' | 'attention';
	hideActiveJobs?: boolean;
	/** Filed on or after / before these times (Unix milliseconds). */
	createdFrom?: number;
	createdTo?: number;
	withCandidates?: boolean;
	sort?: LibraryReviewSort;
}

export interface LibraryV3PageParams {
	limit?: number;
	offset?: number;
}

/** A page of a list read by cursor: the size, and the `next` it follows. */
export interface LibraryV3CursorParams {
	limit?: number;
	after?: string | null;
}

const operations = () => key(ADMIN, 'library', 'operations');
const reviews = () => key(ADMIN, 'library', 'reviews');
const policy = () => key(ADMIN, 'library', 'policy');

export const LibraryQueryKeyFactory = {
	feature: 'library',
	// Catalog keys. Album and artist views carry per-caller favorite flags, so
	// every catalog key is the caller's.
	catalog: {
		root: (userId: LibraryV3UserId) => key(userScope(userId), 'library', 'catalog'),
		albums: (userId: LibraryV3UserId, params: LibraryV3AlbumsParams) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'albums', params] as const,
		// The rows of a long list from one position, for a list drawn by position.
		albumBlock: (userId: LibraryV3UserId, params: LibraryV3AlbumsParams, offset: number) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-block', params, offset] as const,
		artistBlock: (userId: LibraryV3UserId, params: LibraryV3ArtistsParams, offset: number) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'artist-block', params, offset] as const,
		trackBlock: (userId: LibraryV3UserId, params: LibraryV3TracksParams, offset: number) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'track-block', params, offset] as const,
		// A long list's letter index for its filters and order.
		albumLetters: (
			userId: LibraryV3UserId,
			params: LibraryV3LettersParams<LibraryV3AlbumsParams>
		) => [...LibraryQueryKeyFactory.catalog.root(userId), 'album-letters', params] as const,
		artistLetters: (
			userId: LibraryV3UserId,
			params: LibraryV3LettersParams<LibraryV3ArtistsParams>
		) => [...LibraryQueryKeyFactory.catalog.root(userId), 'artist-letters', params] as const,
		trackLetters: (
			userId: LibraryV3UserId,
			params: LibraryV3LettersParams<LibraryV3TracksParams>
		) => [...LibraryQueryKeyFactory.catalog.root(userId), 'track-letters', params] as const,
		albumFormats: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-formats'] as const,
		tracks: (userId: LibraryV3UserId, params: LibraryV3TracksParams) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'tracks', params] as const,
		albumCount: (userId: LibraryV3UserId, params: LibraryV3AlbumsParams) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-count', params] as const,
		artistCount: (userId: LibraryV3UserId, params: LibraryV3ArtistsParams) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'artist-count', params] as const,
		trackCount: (userId: LibraryV3UserId, params: LibraryV3TracksParams) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'track-count', params] as const,
		artistSearch: (
			userId: LibraryV3UserId,
			q: string,
			scope: Schemas['ArtistListScope'],
			limit: number
		) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'artist-search', scope, limit, q] as const,
		artistThumbs: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'artist-thumbs'] as const,
		albumDetail: (userId: LibraryV3UserId, albumId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-detail', albumId] as const,
		albumCopies: (userId: LibraryV3UserId, albumId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-copies', albumId] as const,
		coverCandidatesPrefix: (userId: LibraryV3UserId, albumId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'cover-candidates', albumId] as const,
		coverCandidates: (userId: LibraryV3UserId, albumId: string, includeArchive: boolean) =>
			[
				...LibraryQueryKeyFactory.catalog.coverCandidatesPrefix(userId, albumId),
				includeArchive
			] as const,
		albumTracks: (userId: LibraryV3UserId, albumId: string, params: LibraryV3PageParams) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-tracks', albumId, params] as const,
		trackDetail: (userId: LibraryV3UserId, trackId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'track-detail', trackId] as const,
		// The playable copies of a track's verified recording.
		trackCopies: (userId: LibraryV3UserId, trackId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'track-copies', trackId] as const,
		artistDetail: (userId: LibraryV3UserId, artistId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'artist-detail', artistId] as const,
		artistAlbums: (userId: LibraryV3UserId, artistId: string, params: LibraryV3CursorParams) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'artist-albums', artistId, params] as const,
		artistAppearances: (userId: LibraryV3UserId, artistId: string, params: LibraryV3CursorParams) =>
			[
				...LibraryQueryKeyFactory.catalog.root(userId),
				'artist-appearances',
				artistId,
				params
			] as const,
		recentlyAddedPrefix: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'recently-added'] as const,
		recentlyAdded: (userId: LibraryV3UserId, limit: number) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'recently-added', limit] as const,
		resolvedTracks: (userId: LibraryV3UserId, items: readonly unknown[]) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'resolved-tracks', items] as const,
		search: (userId: LibraryV3UserId, q: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'search', q] as const,
		albumSearch: (userId: LibraryV3UserId, q: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-search', q] as const,
		stats: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'stats'] as const,
		// The library's genres, most tracks first.
		genres: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'genres'] as const,
		// An artist's albums the library lacks, from what is already kept.
		artistGap: (userId: LibraryV3UserId, artistId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'artist-gap', artistId] as const,
		// One of Home's library shelves: its list and the query it reads it with.
		homeShelf: (userId: LibraryV3UserId, entity: string, query: Record<string, unknown>) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'home-shelf', entity, query] as const,
		edition: (userId: LibraryV3UserId, albumId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'edition', albumId] as const,
		editionPlanPrefix: (userId: LibraryV3UserId, albumId: string) =>
			[...LibraryQueryKeyFactory.catalog.edition(userId, albumId), 'plan'] as const,
		// A null release is the album's own edition, the plan the album page shows.
		editionPlan: (userId: LibraryV3UserId, albumId: string, release: string | null) =>
			[...LibraryQueryKeyFactory.catalog.editionPlanPrefix(userId, albumId), release] as const,
		// One tag write of the edition's tags, or its undo, by job. Outside the
		// edition prefix: a finished write refreshes that prefix, which must
		// not cancel the read that saw it finish.
		editionTagWrite: (userId: LibraryV3UserId, albumId: string, jobId: string) =>
			[
				...LibraryQueryKeyFactory.catalog.root(userId),
				'edition-tag-write',
				albumId,
				jobId
			] as const,
		albumTracksPrefix: (userId: LibraryV3UserId, albumId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-tracks', albumId] as const,
		albumCopiesPrefix: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-copies'] as const,
		albumHistory: (userId: LibraryV3UserId, albumId: string) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-history', albumId] as const,
		albumRemovalsPrefix: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'album-removals'] as const,
		albumRemovals: (userId: LibraryV3UserId, albumId: string) =>
			[...LibraryQueryKeyFactory.catalog.albumRemovalsPrefix(userId), albumId] as const,
		recycleBinPrefix: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'recycle-bin'] as const,
		recycleBinPages: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.recycleBinPrefix(userId), 'pages'] as const,
		recycleBinSummary: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.recycleBinPrefix(userId), 'summary'] as const,
		recycleBinStatus: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.recycleBinPrefix(userId), 'status'] as const,
		duplicates: (userId: LibraryV3UserId, kind: 'albums' | 'recordings' = 'albums') =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'duplicates', kind] as const,
		unconfirmedPrefix: (userId: LibraryV3UserId) =>
			[...LibraryQueryKeyFactory.catalog.root(userId), 'unconfirmed'] as const,
		unconfirmed: (userId: LibraryV3UserId, state: string) =>
			[...LibraryQueryKeyFactory.catalog.unconfirmedPrefix(userId), state] as const
	},
	activity: (userId: LibraryV3UserId) => key(userScope(userId), 'library', 'activity'),
	// Where one album stands in every account's library, for the admin's
	// "Add to someone's library" picker.
	albumPeoplePrefix: () => key(ADMIN, 'library', 'album-people'),
	albumPeople: (albumId: string) =>
		[...LibraryQueryKeyFactory.albumPeoplePrefix(), albumId] as const,
	membership: (userId: LibraryV3UserId, albumIds: string[]) =>
		key(userScope(userId), 'library', 'membership', [...albumIds].sort()),
	currentRuns: () => [...operations(), 'current-runs'] as const,
	runHistory: (cursor: string | undefined) =>
		[...operations(), 'run-history', cursor ?? 'first'] as const,
	run: (runId: string) => [...operations(), 'run', runId] as const,
	runFailures: (runId: string) => [...operations(), 'run-failures', runId] as const,
	reviewsPrefix: reviews,
	reviews: (params: object) => [...reviews(), params] as const,
	review: (reviewId: string) => [...reviews(), 'detail', reviewId] as const,
	reviewJobs: () => [...reviews(), 'jobs'] as const,
	policyPrefix: policy,
	targetSettings: () => [...policy(), 'settings'] as const,
	policyTree: () => [...policy(), 'tree'] as const,
	restorableRoots: () => [...policy(), 'restorable-roots'] as const,
	removedRoots: () => [...policy(), 'removed-roots'] as const,
	repairsPrefix: () => [...operations(), 'repairs'] as const,
	repairs: (cursor: string | undefined) =>
		[...LibraryQueryKeyFactory.repairsPrefix(), 'history', cursor ?? 'first'] as const,
	repairEstimate: (rootIds: string[]) =>
		[...LibraryQueryKeyFactory.repairsPrefix(), 'estimate', [...rootIds].sort()] as const,
	repair: (jobId: string) => [...LibraryQueryKeyFactory.repairsPrefix(), 'detail', jobId] as const,
	repairFindings: (jobId: string, findingCategory: string, cursor: string | undefined) =>
		[
			...LibraryQueryKeyFactory.repairsPrefix(),
			'findings',
			jobId,
			findingCategory,
			cursor ?? 'first'
		] as const,
	// One release group's library status, with the caller's flags.
	albumPrefix: (userId: LibraryV3UserId) => key(userScope(userId), 'library', 'album'),
	album: (userId: LibraryV3UserId, mbid: string) =>
		[...LibraryQueryKeyFactory.albumPrefix(userId), mbid] as const,
	reidentificationReleases: (
		userId: LibraryV3UserId,
		albumId: string,
		title: string,
		artist: string
	) => key(userScope(userId), 'library', 'reidentification-releases', albumId, title, artist),
	scanSchedule: () => key(ADMIN, 'library', 'scan-schedule'),
	retagPairs: () => key(ADMIN, 'library', 'retag-pairs'),
	albumRetagPairs: (albumId: string) =>
		[...LibraryQueryKeyFactory.retagPairs(), 'album', albumId] as const
};

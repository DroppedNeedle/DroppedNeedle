// Catalog, local library, edition, places, favorites, ratings, playback,
// recycle bin, repairs, reviews, contributions, and artist/album facts.
import { key, userScope } from '$lib/queries/keys';
import { LabelQueryKeyFactory } from '$lib/features/labels/queries/LabelQueryKeyFactory';
import { AlbumQueryKeyFactory } from '$lib/features/album/queries/AlbumQueryKeyFactory';
import { ArtistQueryKeyFactory } from '$lib/features/artist/queries/ArtistQueryKeyFactory';
import { AuthQueryKeyFactory } from '$lib/features/auth/queries/AuthQueryKeyFactory';
import { DiscoverQueryKeyFactory } from '$lib/features/discover/queries/DiscoverQueryKeyFactory';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import { FollowQueryKeyFactory } from '$lib/features/following/queries/FollowQueryKeyFactory';
import { LibraryManagementQueryKeyFactory } from '$lib/features/library-management/queries/LibraryManagementQueryKeyFactory';
import { LibraryContributionQueryKeyFactory } from '$lib/features/library/queries/LibraryContributionQueryKeyFactory';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { LOCAL_KEYS } from '$lib/features/library/queries/LocalV3Keys';
import { PlaylistQueryKeyFactory } from '$lib/features/playlists/queries/PlaylistQueryKeyFactory';
import { RequestQueryKeyFactory } from '$lib/features/requests/queries/RequestQueryKeyFactory';
import { SearchQueryKeyFactory } from '$lib/features/search/queries/SearchQueryKeyFactory';
import {
	AlbumMatchKeyFactory,
	ArtistLinkQueryKeyFactory,
	DropImportQueryKeyFactory,
	GenreQueryKeyFactory,
	HomeQueryKeyFactory,
	LyricsQueryKeyFactory,
	ProfileQueryKeyFactory,
	RatingQueryKeyFactory,
	SoundQueryKeyFactory
} from '$lib/queries/featureKeys';
import {
	cardReads,
	everyCardReads,
	LIBRARY_CARD_READS,
	LIBRARY_COUNT_CARD_READS,
	LIBRARY_LIST_CARD_READS,
	LIBRARY_MANAGEMENT,
	type Sweep,
	type UserId
} from './shared';

// Every read saying where albums stand in one person's library, and only theirs.
const placesOf = (userId: UserId): Sweep[] => [
	...[
		LibraryQueryKeyFactory.feature,
		LOCAL_KEYS.feature,
		AlbumQueryKeyFactory.feature,
		ArtistQueryKeyFactory.feature,
		DiscoverQueryKeyFactory.feature,
		HomeQueryKeyFactory.feature,
		PlaylistQueryKeyFactory.feature,
		SoundQueryKeyFactory.feature
	].map((feature): Sweep => ({ key: key(userScope(userId), feature) })),
	{ key: SearchQueryKeyFactory.v3.root(userId) },
	{ key: LabelQueryKeyFactory.releaseRoot(userId) },
	...cardReads(userId, LIBRARY_CARD_READS)
];

/** Files went into the library: its pages, the local lists and Home. */
const libraryChanged = (): Sweep[] => [
	{ everyScope: [LabelQueryKeyFactory.feature, 'releases'] },
	{ everyScope: [LibraryQueryKeyFactory.feature] },
	{ everyScope: [LOCAL_KEYS.feature] },
	{ everyScope: [GenreQueryKeyFactory.feature] },
	{ everyScope: [HomeQueryKeyFactory.feature] },
	{ everyScope: [PlaylistQueryKeyFactory.feature, 'smart-list'] },
	{ everyScope: [PlaylistQueryKeyFactory.feature, 'smart-detail'] },
	{ everyScope: [PlaylistQueryKeyFactory.feature, 'smart-matches'] },
	{ everyScope: [SoundQueryKeyFactory.feature] },
	...everyCardReads([...LIBRARY_CARD_READS, 'smart_playlists.tracks'])
];

/** An admin decided asks or added albums: the picker, asks, nobody's albums, maybe their own. */
const libraryAdminActed = (userId: UserId, accountIds: readonly string[] = []): Sweep[] => [
	{ key: LibraryQueryKeyFactory.albumPeoplePrefix() },
	{ key: RequestQueryKeyFactory.approvalBatches(userId) },
	{ key: FollowQueryKeyFactory.pendingApprovalCount(userId), exact: true },
	{ key: LibraryQueryKeyFactory.catalog.root(userId) },
	...(userId && accountIds.includes(userId) ? placesOf(userId) : [])
];

/** The caller's ratings, smart-playlist counts/covers, and library lists a rating filter narrows. */
const ratingsChanged = (userId: UserId): Sweep[] => [
	{ key: RatingQueryKeyFactory.user(userId) },
	{ key: PlaylistQueryKeyFactory.smartList(userId) },
	{ key: PlaylistQueryKeyFactory.smartDetails(userId) },
	{ key: PlaylistQueryKeyFactory.smartMatches(userId) },
	{ key: LibraryQueryKeyFactory.catalog.root(userId), mark: true },
	{ key: LibraryQueryKeyFactory.catalog.root(userId), ratingLists: true },
	...cardReads(userId, [...LIBRARY_LIST_CARD_READS, 'smart_playlists.tracks'])
];

export const LIBRARY_EFFECTS = {
	/** Catalog rows moved: a scan, an import, a retag, a merge or a removal. */
	catalogChanged: (userId: UserId): Sweep[] => [
		...libraryChanged(),
		{ everyScope: [LIBRARY_MANAGEMENT] },
		{ everyScope: [DownloadQueryKeyFactory.feature] },
		{ everyScope: [DropImportQueryKeyFactory.feature] },
		{ key: SearchQueryKeyFactory.v3.root(userId) },
		{ key: AlbumQueryKeyFactory.unlinkedCopiesPrefix(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId), mark: true },
		...everyCardReads(['admin.downloads'])
	],
	/** Scans, identification or operations moved without touching the catalog. */
	libraryActivityChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryQueryKeyFactory.activity(userId) }
	],
	/** The admin's view of library runs, reviews and managed changes. */
	libraryOperationsChanged: (): Sweep[] => [
		{ everyScope: [LibraryQueryKeyFactory.feature, 'operations'] },
		{ key: LibraryQueryKeyFactory.reviewsPrefix() },
		{ everyScope: [LIBRARY_MANAGEMENT] }
	],
	/** The local library lists. */
	localChanged: (): Sweep[] => [{ everyScope: [LOCAL_KEYS.feature] }],
	/** The admin's artist duplicate groups. */
	artistDuplicatesChanged: (): Sweep[] => [{ everyScope: ['library', 'artist-reconciliation'] }],
	/**
	 * One artist's MusicBrainz link: the link, the library artist under its id
	 * and each MusicBrainz id it had or has, those artist pages, and the
	 * admin's duplicate groups.
	 */
	artistLinkChanged: (userId: UserId, artistId: string, ...mbids: string[]): Sweep[] => [
		{ key: ArtistLinkQueryKeyFactory.link(userId, artistId) },
		{ key: LibraryQueryKeyFactory.catalog.artistDetail(userId, artistId) },
		...mbids.flatMap((mbid): Sweep[] => [
			{ key: LibraryQueryKeyFactory.catalog.artistDetail(userId, mbid) },
			{ key: ArtistQueryKeyFactory.basic(userId, mbid) }
		]),
		{ everyScope: ['library', 'artist-reconciliation'] }
	],
	/** An album read from MusicBrainz again: its tracks, its about card, its copies and its library status. */
	albumReread: (userId: UserId, albumId: string): Sweep[] => [
		{ key: AlbumQueryKeyFactory.tracks(userId, albumId) },
		{ key: AlbumQueryKeyFactory.about(albumId) },
		{ key: AlbumMatchKeyFactory.album(userId, albumId) },
		{ key: LibraryQueryKeyFactory.album(userId, albumId) }
	],
	/** An album's header. */
	albumHeaderChanged: (userId: UserId, albumId: string): Sweep[] => [
		{ key: AlbumQueryKeyFactory.basic(userId, albumId) }
	],
	/**
	 * An album's cover was refreshed from Cover Art Archive: reload its local
	 * detail and copy strip immediately and mark library lists stale so any
	 * cached `art_missing: true` flag clears.
	 */
	albumCoverRefreshed: (userId: UserId, localAlbumId?: string): Sweep[] => [
		...(localAlbumId
			? [
					{ key: LibraryQueryKeyFactory.catalog.albumDetail(userId, localAlbumId) },
					{ key: LibraryQueryKeyFactory.catalog.coverCandidatesPrefix(userId, localAlbumId) }
				]
			: []),
		{ key: LibraryQueryKeyFactory.catalog.albumCopiesPrefix(userId) },
		{ key: LibraryQueryKeyFactory.catalog.root(userId), mark: true },
		{ key: key(userScope(userId), HomeQueryKeyFactory.feature), mark: true },
		{ everyScope: [LOCAL_KEYS.feature] },
		{ key: PlaylistQueryKeyFactory.smartList(userId) },
		{ key: PlaylistQueryKeyFactory.smartDetails(userId) },
		{ key: PlaylistQueryKeyFactory.smartMatches(userId) },
		...cardReads(userId, ['smart_playlists.tracks'])
	],
	/** The library's counts and recently added albums. */
	libraryCountsChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.stats(userId) },
		{ key: LibraryQueryKeyFactory.catalog.recentlyAddedPrefix(userId) },
		...cardReads(userId, LIBRARY_COUNT_CARD_READS)
	],
	/** One album's library status. */
	albumStatusChanged: (userId: UserId, albumId: string): Sweep[] => [
		{ key: LibraryQueryKeyFactory.album(userId, albumId) }
	],
	libraryChanged,
	/** The caller's library changed: by their own act, or an admin's on it. */
	libraryPlacesChanged: (userId: UserId): Sweep[] => placesOf(userId),
	libraryAdminActed,
	/** One account's library setting: as an admin's act on it, with the account list and profile. */
	libraryModeChanged: (userId: UserId, accountId: string): Sweep[] => [
		{ key: AuthQueryKeyFactory.adminUsers(userId) },
		{ key: ProfileQueryKeyFactory.profile(accountId) },
		...libraryAdminActed(userId, [accountId])
	],
	/** The caller's library contributions. */
	contributionsChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryContributionQueryKeyFactory.root(userId) }
	],
	/** One library contribution. */
	contributionChanged: (userId: UserId, contributionId: string): Sweep[] => [
		{ key: LibraryContributionQueryKeyFactory.detail(userId, contributionId) }
	],
	/** The library scan schedule. */
	scanScheduleChanged: (): Sweep[] => [{ key: LibraryQueryKeyFactory.scanSchedule() }],
	/** One album's local copy, as the album page shows it. */
	albumLocalCopyChanged: (userId: UserId, albumId: string): Sweep[] => [
		{ key: AlbumMatchKeyFactory.local(userId, albumId) }
	],
	/** Albums waiting to be removed. */
	albumRemovalsChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.albumRemovalsPrefix(userId) }
	],
	/** Library activity, in the caller's views and the admin's. */
	anyLibraryActivityChanged: (): Sweep[] => [
		{ everyScope: [LibraryQueryKeyFactory.feature, 'activity'] }
	],
	/** Identity repair runs. */
	repairsChanged: (): Sweep[] => [{ key: LibraryQueryKeyFactory.repairsPrefix() }],
	/** The library's review lists. */
	reviewsChanged: (): Sweep[] => [{ key: LibraryQueryKeyFactory.reviewsPrefix() }],
	/** The library folders' policies. */
	libraryPoliciesChanged: (): Sweep[] => [{ key: LibraryQueryKeyFactory.policyPrefix() }],
	/** Album pairs a scan would not join by itself. */
	retagPairsChanged: (): Sweep[] => [{ key: LibraryQueryKeyFactory.retagPairs() }],
	/** The caller's search results. */
	searchResultsChanged: (userId: UserId): Sweep[] => [
		{ key: SearchQueryKeyFactory.v3.root(userId) }
	],
	/** The recycle bin's contents, summary and status. */
	recycleBinChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.recycleBinPrefix(userId) }
	],
	/** Whether the recycle bin is being emptied. */
	recycleBinStatusChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.recycleBinStatus(userId) }
	],
	/** Which folder is the recycle bin: the settings' warning and the bin's page. */
	recycleBinFolderChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryManagementQueryKeyFactory.settings(userId) },
		{ key: LibraryQueryKeyFactory.catalog.recycleBinPrefix(userId) }
	],
	/** Whether each library folder can take managed file moves. */
	libraryPlacementChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryManagementQueryKeyFactory.placement(userId) }
	],
	/** Audio health findings and backfill counts (after re-measure or scan). */
	audioHealthChanged: (): Sweep[] => [
		{ key: LibraryManagementQueryKeyFactory.audioHealthPrefix() }
	],
	ratingsChanged,
	/** The caller's rating sharing switch, and every rating it can rewrite. */
	ratingSharingChanged: (userId: UserId): Sweep[] => [
		{ key: RatingQueryKeyFactory.sharing(userId) },
		...ratingsChanged(userId)
	],
	/**
	 * A play was recorded in personal listening history: actively refetch mounted
	 * track lists filtered by `play_count` or `last_played`, and mark smart
	 * playlists and non-history views stale without refetch storms.
	 */
	playbackRecorded: (userId: UserId): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.root(userId), mark: true },
		{ key: LibraryQueryKeyFactory.catalog.root(userId), historyLists: true },
		{ key: PlaylistQueryKeyFactory.smartList(userId), mark: true },
		{ key: PlaylistQueryKeyFactory.smartDetails(userId), mark: true },
		{ key: PlaylistQueryKeyFactory.smartMatches(userId), mark: true },
		{ key: SoundQueryKeyFactory.clockPrefix(userId), mark: true },
		...cardReads(userId, ['library.tracks', 'smart_playlists.tracks'], { mark: true })
	],
	/** Which copies the caller's media servers hold of each album. */
	albumMatchesChanged: (userId: UserId): Sweep[] => [{ key: AlbumMatchKeyFactory.user(userId) }],
	/** The library, in every scope. */
	anyLibraryChanged: (): Sweep[] => [
		{ everyScope: [LibraryQueryKeyFactory.feature] },
		...everyCardReads(LIBRARY_CARD_READS)
	],
	/** Artist pages, in every scope, dropping saved pages so new release-type rules apply at once. */
	anyArtistChanged: (): Sweep[] => [
		{ everyScope: [ArtistQueryKeyFactory.feature], dropSaved: true }
	],
	/** Lyrics, in every scope. */
	lyricsChanged: (): Sweep[] => [{ everyScope: [LyricsQueryKeyFactory.feature] }],
	/** One album's YouTube video. */
	albumVideoChanged: (albumId: string): Sweep[] => [
		{ key: AlbumQueryKeyFactory.youtubeLink(albumId) }
	],
	/**
	 * One library album's edition: its status and plans, its detail, tracks
	 * and copies, the library status the album pages read, the Check albums
	 * lists and the counts they show, the reviews a choice settles, and the
	 * unlinked copies the album pages point at.
	 */
	editionChanged: (userId: UserId, localId: string): Sweep[] => [
		{ key: AlbumQueryKeyFactory.unlinkedCopiesPrefix(userId) },
		{ key: LibraryQueryKeyFactory.catalog.edition(userId, localId) },
		{ key: LibraryQueryKeyFactory.catalog.albumDetail(userId, localId) },
		{ key: LibraryQueryKeyFactory.catalog.albumTracksPrefix(userId, localId) },
		{ key: LibraryQueryKeyFactory.catalog.albumCopiesPrefix(userId) },
		{ key: LibraryQueryKeyFactory.albumPrefix(userId) },
		{ key: LibraryQueryKeyFactory.catalog.unconfirmedPrefix(userId) },
		{ key: LibraryQueryKeyFactory.catalog.stats(userId) },
		{ key: LibraryQueryKeyFactory.reviewsPrefix() },
		{ everyScope: [LIBRARY_MANAGEMENT] }
	],
	/** One release group's album page: header, tracklist, editions and where to buy it. */
	albumGroupChanged: (userId: UserId, group: string): Sweep[] => [
		{ key: AlbumQueryKeyFactory.basic(userId, group) },
		{ key: AlbumQueryKeyFactory.tracks(userId, group) },
		{ key: AlbumQueryKeyFactory.editions(userId, group) },
		{ key: AlbumQueryKeyFactory.purchaseOptions(group) }
	],
	/** What taking each edition would do to one album's files. */
	editionPlansChanged: (userId: UserId, localId: string): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.editionPlanPrefix(userId, localId) }
	],
	/** One library album's history. */
	albumHistoryChanged: (userId: UserId, localId: string): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.albumHistory(userId, localId) }
	],
	/**
	 * The caller's favourites. Their flags ride on the library's views, which
	 * a heart patches in place, so general catalog views are only marked stale
	 * while stats and any mounted favourites lists refetch immediately.
	 */
	favoritesChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.root(userId), mark: true },
		{ key: LibraryQueryKeyFactory.albumPrefix(userId), mark: true },
		{ key: LibraryQueryKeyFactory.catalog.stats(userId), exact: true },
		{ key: LibraryQueryKeyFactory.catalog.root(userId), favoritesLists: true },
		{ key: PlaylistQueryKeyFactory.smartList(userId) },
		{ key: PlaylistQueryKeyFactory.smartDetails(userId) },
		{ key: PlaylistQueryKeyFactory.smartMatches(userId) },
		...cardReads(userId, [...LIBRARY_LIST_CARD_READS, 'smart_playlists.tracks'])
	],
	/** Which copies the caller's media servers hold of one album. */
	albumCopiesChanged: (userId: UserId, albumId: string): Sweep[] => [
		{ key: AlbumMatchKeyFactory.album(userId, albumId) }
	],
	/** The same, marked stale only: read again on the next visit. */
	albumCopiesStale: (userId: UserId, albumId: string): Sweep[] => [
		{ key: AlbumMatchKeyFactory.album(userId, albumId), mark: true }
	],
	/** One artist's header. */
	artistChanged: (userId: UserId, artistId: string): Sweep[] => [
		{ key: ArtistQueryKeyFactory.basic(userId, artistId) }
	]
};

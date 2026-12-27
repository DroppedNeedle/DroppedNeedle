/**
 * Centralized TanStack Query invalidation registry.
 *
 * Every `createAppMutation` declares named effects from here (`() => []` when
 * nothing cached changes); no other module invalidates queries directly.
 * Import key factories from `$lib/queries/featureKeys` (or dedicated key
 * factories) rather than feature hook modules to keep dependency boundaries
 * clean. Prefer narrow scoped keys over `.all()` / `everyScope` sweeps, and
 * preserve 7-day IndexedDB stale-while-revalidate by default (set `dropSaved:
 * true` on a `Sweep` only when a stale paint would be actively wrong, which
 * passes `removePersisted: true` to `invalidateQueriesWithPersister`).
 */
import {
	type Accessor,
	type CreateMutationOptions,
	createMutation,
	type DefaultError,
	type Query,
	type QueryClient,
	type QueryKey
} from '@tanstack/svelte-query';

import { invalidateQueriesWithPersister } from '$lib/queries/QueryClient';
import { everyScope, key, userScope } from '$lib/queries/keys';
import { LISTENING_EFFECTS } from '$lib/queries/listeningEffects';
import { toastStore } from '$lib/stores/toast';
import { ArtistQueryKeyFactory } from '$lib/features/artist/queries/ArtistQueryKeyFactory';
import {
	AlbumMatchKeyFactory,
	AppearanceQueryKeyFactory,
	ArtistLinkQueryKeyFactory,
	CardQueryKeyFactory,
	ConnectAppsQueryKeyFactory,
	DropImportQueryKeyFactory,
	GenreQueryKeyFactory,
	HomeQueryKeyFactory,
	JamQueryKeyFactory,
	LayoutQueryKeyFactory,
	LidarrImportQueryKeyFactory,
	LyricsQueryKeyFactory,
	NotificationQueryKeyFactory,
	PlaylistSyncApprovalsQueryKeyFactory,
	ProblemsQueryKeyFactory,
	ProfileQueryKeyFactory,
	RatingQueryKeyFactory,
	SectionPrefsQueryKeyFactory,
	SessionsQueryKeyFactory,
	SoundQueryKeyFactory,
	SourcePlaylistQueryKeyFactory,
	SpotifyQueryKeyFactory,
	SystemQueryKeyFactory,
	WantedQueryKeyFactory
} from '$lib/queries/featureKeys';
import { DiscoverQueryKeyFactory } from '$lib/features/discover/queries/DiscoverQueryKeyFactory';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import { FollowQueryKeyFactory } from '$lib/features/following/queries/FollowQueryKeyFactory';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { LOCAL_KEYS } from '$lib/features/library/queries/LocalV3Keys';
import { RequestQueryKeyFactory } from '$lib/features/requests/queries/RequestQueryKeyFactory';
import { SearchQueryKeyFactory } from '$lib/features/search/queries/SearchQueryKeyFactory';
import { AlbumQueryKeyFactory } from '$lib/features/album/queries/AlbumQueryKeyFactory';
import { AuthQueryKeyFactory } from '$lib/features/auth/queries/AuthQueryKeyFactory';
import { LibraryContributionQueryKeyFactory } from '$lib/features/library/queries/LibraryContributionQueryKeyFactory';
import { LibraryManagementQueryKeyFactory } from '$lib/features/library-management/queries/LibraryManagementQueryKeyFactory';
import { PluginQueryKeyFactory } from '$lib/features/settings/queries/plugins/PluginQueryKeyFactory';
import { RemoteQueryKeyFactory } from '$lib/features/remote-library/queries/RemoteQueryKeyFactory';
import { SettingsQueryKeyFactory } from '$lib/features/settings/queries/SettingsQueryKeyFactory';
import { PlaylistQueryKeyFactory } from '$lib/features/playlists/queries/PlaylistQueryKeyFactory';
import type { RemoteSource } from '$lib/features/remote-library/queries/types';

type UserId = string | null | undefined;
type SourcePlaylistSource = Parameters<typeof SourcePlaylistQueryKeyFactory.source>[1];

/**
 * One cached area a change refreshes: every query under `key` (only `key`
 * itself when `exact`), or under `[feature, ...parts]` in every scope.
 * `dropSaved` also removes the saved copies, for a change where painting the
 * old answer first would be wrong; `mark` only marks the queries stale, for a
 * page that refetches them itself; `favoritesLists` narrows a catalog sweep to
 * active `favorites: true` or favorite-rule list/letter/count queries;
 * `ratingLists` narrows a catalog sweep to active rating-filtered or
 * rating-rule list/letter/count queries; `historyLists` narrows a catalog
 * sweep to active track list/letter/count queries whose `ruleGroup` references
 * `play_count` or `last_played`.
 */
export type Sweep = { readonly dropSaved?: true } & (
	| {
			readonly key: QueryKey;
			readonly exact?: true;
			readonly mark?: true;
			readonly favoritesLists?: true;
			readonly ratingLists?: true;
			readonly historyLists?: true;
	  }
	| { readonly everyScope: readonly [feature: string, ...parts: string[]]; readonly mark?: true }
);

/** A named fact about what changed, and the cached areas it refreshes. */
export interface Effect {
	readonly name: keyof typeof EFFECTS;
	readonly sweeps: readonly Sweep[];
}

const LIBRARY_MANAGEMENT = 'library-management';

// Card reads whose query key stays under `cards.read.<id>` because their
// params or response shape differ from any canonical feature query. Reads that
// reuse a canonical feature key refresh automatically with that feature.
const LIBRARY_LIST_CARD_READS = ['library.albums', 'library.artists', 'library.tracks'] as const;
const LIBRARY_COUNT_CARD_READS = [
	...LIBRARY_LIST_CARD_READS,
	'library.genres',
	'library.decades',
	'library.formats'
] as const;
const LIBRARY_CARD_READS = [...LIBRARY_COUNT_CARD_READS, 'library.artist_gap'] as const;

const cardReads = (
	userId: UserId,
	reads: readonly string[],
	opts?: { readonly mark?: true }
): Sweep[] => reads.map((feed) => ({ key: CardQueryKeyFactory.read(userId, feed), ...opts }));

const everyCardReads = (reads: readonly string[]): Sweep[] =>
	reads.map((feed) => ({ everyScope: [CardQueryKeyFactory.feature, 'read', feed] }));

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
	...cardReads(userId, LIBRARY_CARD_READS)
];

/**
 * What can change, and what each change refreshes. Mutations and server
 * events name a fact here instead of listing keys themselves.
 */
export const EFFECTS = {
	...LISTENING_EFFECTS,
	/** Catalog rows moved: a scan, an import, a retag, a merge or a removal. */
	catalogChanged: (userId: UserId): Sweep[] => [
		...EFFECTS.libraryChanged(),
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
	/** The download queue moved: a task, its status, its source or a held file. */
	downloadsChanged: (userId: UserId): Sweep[] => [
		{ key: DownloadQueryKeyFactory.tasksPrefix(userId) },
		...cardReads(userId, ['admin.downloads'])
	],
	/**
	 * The caller's requests, and their week, past weeks, the albums they kept
	 * from them, new releases and Home's teaser, whose rows read them as their
	 * state.
	 */
	requestsChanged: (userId: UserId): Sweep[] => [
		{ key: RequestQueryKeyFactory.all(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId) },
		{ key: DiscoverQueryKeyFactory.v3.pastWeeks(userId) },
		{ key: DiscoverQueryKeyFactory.v3.found(userId) },
		{ key: DiscoverQueryKeyFactory.v3.newReleases(userId) },
		{ key: HomeQueryKeyFactory.home(userId) },
		...cardReads(userId, ['following.releases'])
	],
	/**
	 * An intermediate download tick moved request status: actively refresh
	 * request lists and mark slow Discover, Home and card views stale without
	 * triggering active refetches on every tick.
	 */
	downloadRequestsChanged: (userId: UserId): Sweep[] => [
		{ key: RequestQueryKeyFactory.all(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId), mark: true },
		{ key: DiscoverQueryKeyFactory.v3.pastWeeks(userId), mark: true },
		{ key: DiscoverQueryKeyFactory.v3.found(userId), mark: true },
		{ key: DiscoverQueryKeyFactory.v3.newReleases(userId), mark: true },
		{ key: HomeQueryKeyFactory.home(userId), mark: true },
		...cardReads(userId, ['following.releases', 'admin.downloads'], { mark: true })
	],
	/** One manual album search moved. */
	searchJobChanged: (userId: UserId, jobId: string): Sweep[] => [
		{ key: DownloadQueryKeyFactory.searchJob(userId, jobId) }
	],
	/** The caller's manual album searches, whichever moved. */
	searchJobsChanged: (userId: UserId): Sweep[] => [
		{ key: key(userScope(userId), DownloadQueryKeyFactory.feature, 'search') }
	],
	/** The caller's drop imports, and the held files they leave. */
	dropImportsChanged: (userId: UserId): Sweep[] => [
		{ everyScope: [DropImportQueryKeyFactory.feature] },
		{ key: DownloadQueryKeyFactory.heldPrefix(userId) }
	],
	/** The caller's playlists, the weekly mix included. */
	playlistsChanged: (userId: UserId): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.root(userId) },
		...cardReads(userId, ['playlists.list'])
	],
	/** The caller's Jam and invites, read whole: for a page that may have missed a message. */
	jamChanged: (userId: UserId): Sweep[] => [{ key: JamQueryKeyFactory.mine(userId) }],
	/** New releases from followed artists. */
	newReleasesChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.newReleasesUnseen(userId) },
		...cardReads(userId, ['following.releases'])
	],
	/** Concerts for followed artists. */
	concertsChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.concertsUnseen(userId) },
		{ key: FollowQueryKeyFactory.concerts(userId) }
	],
	/** The caller's wanted albums. */
	wantedChanged: (userId: UserId): Sweep[] => [{ key: WantedQueryKeyFactory.list(userId) }],
	/**
	 * The caller told Discover something about an album or an artist, or took
	 * it back: every list that leaves out what they hid, and their week and
	 * past weeks, whose picks read it as their state.
	 */
	recommendationsChanged: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.feedback(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId) },
		{ key: DiscoverQueryKeyFactory.v3.pastWeeks(userId) },
		{ key: DiscoverQueryKeyFactory.v3.home(userId) },
		{ key: DiscoverQueryKeyFactory.v3.newReleases(userId) },
		{ key: DiscoverQueryKeyFactory.v3.radios(userId) },
		{ key: DiscoverQueryKeyFactory.v3.radioPlans(userId) },
		{ key: DiscoverQueryKeyFactory.v3.allPlaylistSuggestions(userId) },
		{ key: HomeQueryKeyFactory.home(userId) },
		{ key: key(userScope(userId), AlbumQueryKeyFactory.feature, 'similar') },
		{ key: key(userScope(userId), ArtistQueryKeyFactory.feature) },
		{ key: SoundQueryKeyFactory.clockPrefix(userId) }
	],
	/**
	 * The caller tuned what Discover offers them, or took it back: their
	 * tunings, their taste page that shows them, and everything read from
	 * their pool, which is built again.
	 */
	tuningsChanged: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.tunings(userId) },
		{ key: DiscoverQueryKeyFactory.v3.taste(userId) },
		{ key: DiscoverQueryKeyFactory.v3.allPickEvidence(userId) }
	],
	/**
	 * The caller put an album on their Later pile or took one off: the pile,
	 * the Discover page that deals picks around it, and their week, past weeks
	 * and Home's teaser, whose picks read Later as their state.
	 */
	laterChanged: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.later(userId) },
		{ key: DiscoverQueryKeyFactory.v3.home(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId) },
		{ key: DiscoverQueryKeyFactory.v3.pastWeeks(userId) },
		{ key: HomeQueryKeyFactory.home(userId) }
	],
	/**
	 * The caller named an artist they love or took one off: the list, their
	 * taste page, which is built again, and their week and Discover page,
	 * which grow from it.
	 */
	statedArtistsChanged: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.statedArtists(userId) },
		{ key: DiscoverQueryKeyFactory.v3.taste(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId) },
		{ key: DiscoverQueryKeyFactory.v3.home(userId) }
	],
	/** The caller heard a pick's sample: their week, which marks it heard. */
	pickHeard: (userId: UserId): Sweep[] => [{ key: DiscoverQueryKeyFactory.v3.week(userId) }],
	/**
	 * The caller chose their set day or depth: the choices, and the week that
	 * shows them, dig further (under the week's prefix) taking the new floors.
	 */
	discoverPrefsChanged: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.prefs(userId) },
		{ key: DiscoverQueryKeyFactory.v3.week(userId) }
	],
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
	/** The admin's list of accounts. */
	usersChanged: (userId: UserId): Sweep[] => [{ key: AuthQueryKeyFactory.adminUsers(userId) }],
	/** Sign-in providers and password policy (`GET /api/v3/auth/providers`). */
	authProvidersChanged: (): Sweep[] => [{ key: AuthQueryKeyFactory.providers() }],
	/** Accounts a media server offers for import. */
	userImportCandidatesChanged: (userId: UserId, provider: string): Sweep[] => [
		{ key: AuthQueryKeyFactory.importCandidates(userId, provider) }
	],
	/** One account's quota. */
	userQuotaChanged: (accountId: string): Sweep[] => [
		{ key: AuthQueryKeyFactory.userQuota(accountId) }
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
			? [{ key: LibraryQueryKeyFactory.catalog.albumDetail(userId, localAlbumId) }]
			: []),
		{ key: LibraryQueryKeyFactory.catalog.albumCopiesPrefix(userId) },
		{ key: LibraryQueryKeyFactory.catalog.root(userId), mark: true },
		{ everyScope: [LOCAL_KEYS.feature] },
		{ key: PlaylistQueryKeyFactory.smartList(userId) },
		{ key: PlaylistQueryKeyFactory.smartDetails(userId) },
		{ key: PlaylistQueryKeyFactory.smartMatches(userId) },
		...cardReads(userId, ['smart_playlists.tracks'])
	],
	/** The caller's app passwords. */
	appPasswordsChanged: (userId: string): Sweep[] => [
		{ key: ConnectAppsQueryKeyFactory.appPasswords(userId) }
	],
	/** The caller's share links. */
	sharesChanged: (userId: string): Sweep[] => [{ key: ConnectAppsQueryKeyFactory.shares(userId) }],
	/** Every account's app passwords, as the admin sees them. */
	appPasswordRosterChanged: (): Sweep[] => [
		{ key: ConnectAppsQueryKeyFactory.adminAppPasswords() }
	],
	/** The connect-apps settings, whether the web player's tracks are converted, and who may share. */
	connectAppsSettingsChanged: (): Sweep[] => [
		{ key: ConnectAppsQueryKeyFactory.settings() },
		{ key: ConnectAppsQueryKeyFactory.conversion() },
		{ everyScope: [ConnectAppsQueryKeyFactory.feature, 'shares'] }
	],
	/** The apps that may sign in through the browser. */
	appConnectSettingsChanged: (): Sweep[] => [{ key: ConnectAppsQueryKeyFactory.appConnect() }],
	/**
	 * The caller's Discover candidate pool or weekly set finished building:
	 * refresh their week (and dig-further under it), taste groups, and pick evidence.
	 */
	discoverPoolReady: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.week(userId) },
		{ key: DiscoverQueryKeyFactory.v3.taste(userId) },
		{ key: DiscoverQueryKeyFactory.v3.allPickEvidence(userId) }
	],
	/**
	 * The caller's kept CSS saves (their own appearance row is updated in place
	 * by `keepAnswer`, so `mine` is not refetched here).
	 */
	myAppearanceChanged: (userId: UserId): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.cssSaves(userId) }
	],
	/** The caller's named CSS themes and the admin moderation list. */
	cssThemesChanged: (userId: UserId): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.cssThemes(userId) },
		{ key: AppearanceQueryKeyFactory.adminCssThemes() }
	],
	/** The admin moderation list, reviews, and the caller's own and shared theme lists. */
	adminCssThemesChanged: (userId: UserId): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.adminCssThemes() },
		{ key: AppearanceQueryKeyFactory.sharedCssThemes(userId) },
		{ key: AppearanceQueryKeyFactory.cssThemes(userId) }
	],
	/** The site CSS or its switch, which every person's appearance carries. */
	siteAppearanceChanged: (): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.site() },
		{ everyScope: [AppearanceQueryKeyFactory.feature, 'mine'] }
	],
	/** One account's custom CSS, as the admin sees it. */
	userCustomCssChanged: (accountId: string): Sweep[] => [
		{ key: AppearanceQueryKeyFactory.userCustomCss(accountId) }
	],
	/** The caller's own Connect Apps choices. */
	myConnectAppsChanged: (userId: string): Sweep[] => [
		{ key: ConnectAppsQueryKeyFactory.mine(userId) }
	],
	/** The caller's playlists on one media server. */
	sourcePlaylistsChanged: (userId: UserId, source: SourcePlaylistSource): Sweep[] => [
		{ key: SourcePlaylistQueryKeyFactory.source(userId, source) }
	],
	/** The caller's Spotify playlists. */
	spotifyPlaylistsChanged: (userId: UserId): Sweep[] => [
		{ key: SpotifyQueryKeyFactory.playlists(userId) }
	],
	/** One playlist's Spotify sync, its inline list warning, and what its missing songs wait for. */
	playlistSyncChanged: (userId: UserId, playlistId: string): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.sync(userId, playlistId) },
		{ key: PlaylistQueryKeyFactory.requestState(userId, playlistId) },
		{ key: PlaylistQueryKeyFactory.list(userId) }
	],
	/** The synced playlists asking an admin to approve their requests. */
	playlistSyncApprovalsChanged: (): Sweep[] => [
		{ key: PlaylistSyncApprovalsQueryKeyFactory.list() }
	],
	/** The caller's Discover page. */
	discoverHomeChanged: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.home(userId) }
	],
	/** The caller's discovery batches. */
	discoveryBatchesChanged: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.batches(userId) }
	],
	/** One discovery batch. */
	discoveryBatchChanged: (userId: UserId, batchId: string): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.batch(userId, batchId) }
	],
	/** The library's counts and recently added albums. */
	libraryCountsChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryQueryKeyFactory.catalog.stats(userId) },
		{ key: LibraryQueryKeyFactory.catalog.recentlyAddedPrefix(userId) },
		...cardReads(userId, LIBRARY_COUNT_CARD_READS)
	],
	/** Whether each download source is ready, and Home's setup prompts that read it. */
	downloadReadinessChanged: (): Sweep[] => [
		{ key: DownloadQueryKeyFactory.clientStatus() },
		{ key: DownloadQueryKeyFactory.sabnzbdStatus() },
		{ key: DownloadQueryKeyFactory.nzbgetStatus() },
		{ key: DownloadQueryKeyFactory.deemixStatus() },
		{ everyScope: [HomeQueryKeyFactory.feature] },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The Soulseek connection settings. */
	slskdSettingsChanged: (): Sweep[] => [
		{ key: DownloadQueryKeyFactory.clientConfig() },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The Usenet settings: SABnzbd, NZBGet, Prowlarr, the indexers and the search backend. */
	usenetSettingsChanged: (): Sweep[] => [
		{ key: DownloadQueryKeyFactory.sabnzbd() },
		{ key: DownloadQueryKeyFactory.nzbget() },
		{ key: DownloadQueryKeyFactory.prowlarr() },
		{ key: DownloadQueryKeyFactory.indexers() },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The Deemix connection settings. */
	deemixSettingsChanged: (): Sweep[] => [
		{ key: DownloadQueryKeyFactory.deemix() },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The order download sources are tried in. */
	sourcePriorityChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.sourcePriority() }],
	/** The download policy. */
	downloadPolicyChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.policy() }],
	/** The wanted watcher's settings. */
	wantedSettingsChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.wantedSettings() }],
	/** The import folder setting, and so what its status says. */
	importFolderChanged: (userId: UserId): Sweep[] => [
		{ key: SettingsQueryKeyFactory.importFolderStatus(userId) },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** Sound analysis's switch or pause: status, integration flags, sections, Discover and Sound. */
	soundAnalysisChanged: (userId: UserId): Sweep[] => [
		{ key: SettingsQueryKeyFactory.soundAnalysisStatus(userId) },
		{ key: HomeQueryKeyFactory.integrationStatus(userId) },
		{ key: SectionPrefsQueryKeyFactory.prefs(userId) },
		{ key: DiscoverQueryKeyFactory.v3.root(userId) },
		{ key: SoundQueryKeyFactory.root(userId) }
	],
	/** Any download, in the caller's views and the admin's. */
	anyDownloadChanged: (): Sweep[] => [
		{ everyScope: [DownloadQueryKeyFactory.feature] },
		...everyCardReads(['admin.downloads'])
	],
	/** Any request, in the caller's views and the admin's. */
	anyRequestChanged: (): Sweep[] => [{ everyScope: [RequestQueryKeyFactory.feature] }],
	/** One album's library status. */
	albumStatusChanged: (userId: UserId, albumId: string): Sweep[] => [
		{ key: LibraryQueryKeyFactory.album(userId, albumId) }
	],
	/** Files went into the library: its pages, the local lists and Home. */
	libraryChanged: (): Sweep[] => [
		{ everyScope: [LibraryQueryKeyFactory.feature] },
		{ everyScope: [LOCAL_KEYS.feature] },
		{ everyScope: [GenreQueryKeyFactory.feature] },
		{ everyScope: [HomeQueryKeyFactory.feature] },
		{ everyScope: [PlaylistQueryKeyFactory.feature, 'smart-list'] },
		{ everyScope: [PlaylistQueryKeyFactory.feature, 'smart-detail'] },
		{ everyScope: [PlaylistQueryKeyFactory.feature, 'smart-matches'] },
		{ everyScope: [SoundQueryKeyFactory.feature] },
		...everyCardReads([...LIBRARY_CARD_READS, 'smart_playlists.tracks'])
	],
	/** The caller's library changed: by their own act, or an admin's on it. */
	libraryPlacesChanged: (userId: UserId): Sweep[] => placesOf(userId),
	/** An admin decided asks or added albums: the picker, asks, nobody's albums, maybe their own. */
	libraryAdminActed: (userId: UserId, accountIds: readonly string[] = []): Sweep[] => [
		{ key: LibraryQueryKeyFactory.albumPeoplePrefix() },
		{ key: RequestQueryKeyFactory.approvalBatches(userId) },
		{ key: FollowQueryKeyFactory.pendingApprovalCount(userId), exact: true },
		{ key: LibraryQueryKeyFactory.catalog.root(userId) },
		...(userId && accountIds.includes(userId) ? placesOf(userId) : [])
	],
	/** One account's library setting: as an admin's act on it, with the account list and profile. */
	libraryModeChanged: (userId: UserId, accountId: string): Sweep[] => [
		{ key: AuthQueryKeyFactory.adminUsers(userId) },
		{ key: ProfileQueryKeyFactory.profile(accountId) },
		...EFFECTS.libraryAdminActed(userId, [accountId])
	],
	/** The download quarantine. */
	quarantineChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.quarantine() }],
	/** Albums below the quality cutoff. */
	upgradesChanged: (): Sweep[] => [{ key: DownloadQueryKeyFactory.cutoffUnmet() }],
	/** Auto-download approvals waiting for an admin, their batches and their count. */
	autoDownloadApprovalsChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.adminApprovals(userId) }
	],
	/** The count of approvals waiting for an admin. */
	pendingApprovalsChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.pendingApprovalCount(userId), exact: true }
	],
	/** Request approval rows and grouped approval cards (including library adds). */
	requestApprovalsChanged: (userId: UserId): Sweep[] => [
		{ key: RequestQueryKeyFactory.approvals(userId) },
		{ key: RequestQueryKeyFactory.approvalBatches(userId) }
	],
	/** The artists the caller follows. */
	followedArtistsChanged: (userId: UserId): Sweep[] => [
		{ key: FollowQueryKeyFactory.artists(userId) }
	],
	/** The caller's library contributions. */
	contributionsChanged: (userId: UserId): Sweep[] => [
		{ key: LibraryContributionQueryKeyFactory.root(userId) }
	],
	/** One library contribution. */
	contributionChanged: (userId: UserId, contributionId: string): Sweep[] => [
		{ key: LibraryContributionQueryKeyFactory.detail(userId, contributionId) }
	],
	/** Wanted albums, in every scope. */
	anyWantedChanged: (): Sweep[] => [{ everyScope: [WantedQueryKeyFactory.feature] }],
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
	/** The Lidarr connection. */
	lidarrSettingsChanged: (): Sweep[] => [{ key: LidarrImportQueryKeyFactory.config() }],
	/** Artists Lidarr offers for import. */
	lidarrCandidatesChanged: (userId: UserId): Sweep[] => [
		{ key: LidarrImportQueryKeyFactory.candidates(userId) }
	],
	/** Follows, new releases and approvals, in every scope. */
	anyFollowChanged: (): Sweep[] => [
		{ everyScope: ['following'] },
		{ everyScope: ['follow'] },
		...everyCardReads(['following.releases'])
	],
	/** Home, in every scope. */
	homeChanged: (): Sweep[] => [{ everyScope: [HomeQueryKeyFactory.feature] }],
	/**
	 * A page's board moved: the caller's own or the house layout was saved or
	 * reset. The caller's board, the house layout and, for Home, the page,
	 * whose server build skips the widgets the board leaves off.
	 */
	layoutChanged: (userId: UserId, page: string): Sweep[] => [
		{ key: LayoutQueryKeyFactory.me(userId, page) },
		{ key: LayoutQueryKeyFactory.shared(page) },
		...(page === 'home' ? [{ key: HomeQueryKeyFactory.home(userId) }] : [])
	],
	/**
	 * The admins' personalization mode or code cards policy changed: which board
	 * everyone sees, who may arrange it, and which code cards run, so every
	 * board, Home, and custom card query refreshes with it.
	 */
	personalizationChanged: (): Sweep[] => [
		{ key: LayoutQueryKeyFactory.personalization() },
		{ everyScope: [LayoutQueryKeyFactory.feature] },
		{ everyScope: [HomeQueryKeyFactory.feature, 'page'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'list'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'plugin-routes'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'feeds'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'feed-data'] },
		{ key: CardQueryKeyFactory.settings() },
		{ key: CardQueryKeyFactory.usage() }
	],
	/** The caller's custom card library changed (created, updated, deleted, duplicated or imported). */
	cardsChanged: (userId: UserId): Sweep[] => [
		{ key: CardQueryKeyFactory.lists(userId) },
		{ key: CardQueryKeyFactory.usage() },
		{ key: LayoutQueryKeyFactory.me(userId, 'home') }
	],
	/** A shared house custom card changed: refresh every card list, admin usage, and board layouts. */
	houseCardsChanged: (): Sweep[] => [
		{ everyScope: [CardQueryKeyFactory.feature, 'list'] },
		{ key: CardQueryKeyFactory.usage() },
		{ everyScope: [LayoutQueryKeyFactory.feature] }
	],
	/** One card's caller-private KV state changed. */
	cardStateChanged: (userId: UserId, cardId: string): Sweep[] => [
		{ key: CardQueryKeyFactory.state(userId, cardId) }
	],
	/** Admin-configured named card feeds changed (created, updated, or deleted). */
	cardFeedsChanged: (): Sweep[] => [
		{ key: CardQueryKeyFactory.adminFeeds() },
		{ everyScope: [CardQueryKeyFactory.feature, 'feeds'] },
		{ everyScope: [CardQueryKeyFactory.feature, 'feed-data'] }
	],
	/** The caller's playlist list. */
	playlistListChanged: (userId: UserId): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.list(userId) },
		...cardReads(userId, ['playlists.list'])
	],
	/** The caller's playlist folders and where they filed their playlists. */
	playlistFoldersChanged: (userId: UserId): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.folders(userId) }
	],
	/** The caller's lists on rotation: the switch, what waits, and the lists. */
	playlistRotationChanged: (userId: UserId): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.rotation(userId) },
		{ key: PlaylistQueryKeyFactory.list(userId) }
	],
	/** One of the caller's smart playlists: its rule and its songs. */
	smartPlaylistChanged: (userId: UserId, id: string): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.smartList(userId) },
		{ key: PlaylistQueryKeyFactory.smartDetail(userId, id) },
		{ key: PlaylistQueryKeyFactory.smartTracks(userId, id) },
		...cardReads(userId, ['smart_playlists.tracks'])
	],
	/** A smart playlist was deleted: the list refreshes, and its own page closes. */
	smartPlaylistRemoved: (userId: UserId): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.smartList(userId) },
		...cardReads(userId, ['smart_playlists.tracks'])
	],
	/** One playlist, and whom it is shared with. */
	playlistChanged: (userId: UserId, playlistId: string): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.detail(userId, playlistId) },
		{ key: PlaylistQueryKeyFactory.members(userId, playlistId) }
	],
	/** Installed plugins, in every scope, and their card-callable routes. */
	pluginsChanged: (): Sweep[] => [
		{ everyScope: [PluginQueryKeyFactory.feature] },
		{ everyScope: [CardQueryKeyFactory.feature, 'plugin-routes'] }
	],
	/** Files one plugin added. */
	pluginFilesChanged: (name: string): Sweep[] => [{ key: PluginQueryKeyFactory.files(name) }],
	/** One account's profile. */
	profileChanged: (userId: string): Sweep[] => [{ key: ProfileQueryKeyFactory.profile(userId) }],
	/** Instance-wide notification settings saved: refresh Settings and every caller's Profile notifications row. */
	notificationSettingsSaved: (): Sweep[] => [
		{ everyScope: [NotificationQueryKeyFactory.feature, 'settings'] },
		{ everyScope: [NotificationQueryKeyFactory.feature, 'mine'] },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** Admin notification targets created, edited or removed. */
	adminNotificationsChanged: (): Sweep[] => [{ key: NotificationQueryKeyFactory.adminTargets() }],
	/** One person's own notification targets or event switches changed. */
	myNotificationsChanged: (userId: UserId): Sweep[] => [
		{ key: NotificationQueryKeyFactory.mine(userId) }
	],
	/** The caller's ratings, smart-playlist counts/covers, and library lists a rating filter narrows. */
	ratingsChanged: (userId: UserId): Sweep[] => [
		{ key: RatingQueryKeyFactory.user(userId) },
		{ key: PlaylistQueryKeyFactory.smartList(userId) },
		{ key: PlaylistQueryKeyFactory.smartDetails(userId) },
		{ key: PlaylistQueryKeyFactory.smartMatches(userId) },
		{ key: LibraryQueryKeyFactory.catalog.root(userId), mark: true },
		{ key: LibraryQueryKeyFactory.catalog.root(userId), ratingLists: true },
		...cardReads(userId, [...LIBRARY_LIST_CARD_READS, 'smart_playlists.tracks'])
	],
	/** The caller's rating sharing switch, and every rating it can rewrite. */
	ratingSharingChanged: (userId: UserId): Sweep[] => [
		{ key: RatingQueryKeyFactory.sharing(userId) },
		...EFFECTS.ratingsChanged(userId)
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
	/** Everything shown for one of the caller's media servers. */
	remoteSourceChanged: (userId: UserId, source: RemoteSource): Sweep[] => [
		{ key: RemoteQueryKeyFactory.source(userId, source) }
	],
	/** The library, in every scope. */
	anyLibraryChanged: (): Sweep[] => [
		{ everyScope: [LibraryQueryKeyFactory.feature] },
		...everyCardReads(LIBRARY_CARD_READS)
	],
	/** The caller's signed-in sessions. */
	sessionsChanged: (userId: UserId): Sweep[] => [{ key: SessionsQueryKeyFactory.list(userId) }],
	/** Admin API keys were created or revoked. */
	apiKeysChanged: (): Sweep[] => [{ key: SettingsQueryKeyFactory.apiKeys() }],
	/** The database backups and their checks. */
	backupsChanged: (): Sweep[] => [
		{ key: SystemQueryKeyFactory.backups() },
		{ key: ProblemsQueryKeyFactory.list() }
	],
	/** The metadata cache's sizes. */
	cacheStatsChanged: (userId: UserId): Sweep[] => [
		{ key: SettingsQueryKeyFactory.cacheStats(userId) }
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
	/** Discover, in every scope. */
	anyDiscoverChanged: (): Sweep[] => [{ everyScope: [DiscoverQueryKeyFactory.feature] }],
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
	/** The caller's task list itself, not the lists nested under it. */
	downloadTaskListChanged: (userId: UserId): Sweep[] => [
		{ key: DownloadQueryKeyFactory.tasks(userId), exact: true }
	],
	/** The caller's download activity summary. */
	downloadActivityChanged: (userId: UserId): Sweep[] => [
		{ key: DownloadQueryKeyFactory.activity(userId), exact: true }
	],
	/** The caller's held files. */
	heldFilesChanged: (userId: UserId): Sweep[] => [
		{ key: DownloadQueryKeyFactory.heldPrefix(userId) }
	],
	/** Which services are set up, as the setup dots read it. */
	integrationStatusChanged: (userId: UserId): Sweep[] => [
		{ key: HomeQueryKeyFactory.integrationStatus(userId) }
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
	],
	/** What playlists' missing songs wait for, in every scope. */
	playlistRequestStatesChanged: (): Sweep[] => [
		{ everyScope: [PlaylistQueryKeyFactory.feature, 'request-state'] }
	],
	/** One playlist's kept source answer, dropped with its saved copy. */
	playlistSourcesDropped: (userId: UserId, playlistId: string): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.sources(userId, playlistId), exact: true, dropSaved: true }
	],
	/** One radio station on Discover. */
	discoverRadioChanged: (userId: UserId, seedType: string, seedId: string): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.radio(userId, seedType, seedId, {}) }
	]
};

type Facts = typeof EFFECTS;

function fact<N extends keyof Facts>(name: N) {
	return (...args: Parameters<Facts[N]>): Effect => ({
		name,
		sweeps: (EFFECTS[name] as (...a: Parameters<Facts[N]>) => Sweep[])(...args)
	});
}

export const catalogChanged = fact('catalogChanged');
export const libraryActivityChanged = fact('libraryActivityChanged');
export const libraryOperationsChanged = fact('libraryOperationsChanged');
export const localChanged = fact('localChanged');
export const downloadsChanged = fact('downloadsChanged');
export const requestsChanged = fact('requestsChanged');
export const downloadRequestsChanged = fact('downloadRequestsChanged');
export const searchJobChanged = fact('searchJobChanged');
export const searchJobsChanged = fact('searchJobsChanged');
export const dropImportsChanged = fact('dropImportsChanged');
export const playlistsChanged = fact('playlistsChanged');
export const jamChanged = fact('jamChanged');
export const newReleasesChanged = fact('newReleasesChanged');
export const concertsChanged = fact('concertsChanged');
export const wantedChanged = fact('wantedChanged');
export const recommendationsChanged = fact('recommendationsChanged');
export const tuningsChanged = fact('tuningsChanged');
export const laterChanged = fact('laterChanged');
export const statedArtistsChanged = fact('statedArtistsChanged');
export const pickHeard = fact('pickHeard');
export const discoverPrefsChanged = fact('discoverPrefsChanged');
export const discoverPoolReady = fact('discoverPoolReady');
export const artistDuplicatesChanged = fact('artistDuplicatesChanged');
export const usersChanged = fact('usersChanged');
export const authProvidersChanged = fact('authProvidersChanged');
export const userImportCandidatesChanged = fact('userImportCandidatesChanged');
export const userQuotaChanged = fact('userQuotaChanged');
export const albumReread = fact('albumReread');
export const albumHeaderChanged = fact('albumHeaderChanged');
export const albumCoverRefreshed = fact('albumCoverRefreshed');
export const appPasswordsChanged = fact('appPasswordsChanged');
export const sharesChanged = fact('sharesChanged');
export const appPasswordRosterChanged = fact('appPasswordRosterChanged');
export const connectAppsSettingsChanged = fact('connectAppsSettingsChanged');
export const appConnectSettingsChanged = fact('appConnectSettingsChanged');
export const myConnectAppsChanged = fact('myConnectAppsChanged');
export const myAppearanceChanged = fact('myAppearanceChanged');
export const cssThemesChanged = fact('cssThemesChanged');
export const adminCssThemesChanged = fact('adminCssThemesChanged');
export const siteAppearanceChanged = fact('siteAppearanceChanged');
export const userCustomCssChanged = fact('userCustomCssChanged');
export const connectionsChanged = fact('connectionsChanged');
export const myScrobbleServersChanged = fact('myScrobbleServersChanged');
export const scrobbleServersChanged = fact('scrobbleServersChanged');
export const sourcePlaylistsChanged = fact('sourcePlaylistsChanged');
export const spotifyPlaylistsChanged = fact('spotifyPlaylistsChanged');
export const playlistSyncChanged = fact('playlistSyncChanged');
export const playlistSyncApprovalsChanged = fact('playlistSyncApprovalsChanged');
export const discoverHomeChanged = fact('discoverHomeChanged');
export const discoverHistoryForgotten = fact('discoverHistoryForgotten');
export const listeningHistoryChanged = fact('listeningHistoryChanged');
export const recommendationSourcesChanged = fact('recommendationSourcesChanged');
export const discoveryBatchesChanged = fact('discoveryBatchesChanged');
export const discoveryBatchChanged = fact('discoveryBatchChanged');
export const libraryCountsChanged = fact('libraryCountsChanged');
export const downloadReadinessChanged = fact('downloadReadinessChanged');
export const slskdSettingsChanged = fact('slskdSettingsChanged');
export const usenetSettingsChanged = fact('usenetSettingsChanged');
export const deemixSettingsChanged = fact('deemixSettingsChanged');
export const sourcePriorityChanged = fact('sourcePriorityChanged');
export const downloadPolicyChanged = fact('downloadPolicyChanged');
export const wantedSettingsChanged = fact('wantedSettingsChanged');
export const importFolderChanged = fact('importFolderChanged');
export const soundAnalysisChanged = fact('soundAnalysisChanged');
export const soundClockChanged = fact('soundClockChanged');
export const anyDownloadChanged = fact('anyDownloadChanged');
export const anyRequestChanged = fact('anyRequestChanged');
export const albumStatusChanged = fact('albumStatusChanged');
export const libraryChanged = fact('libraryChanged');
export const libraryPlacesChanged = fact('libraryPlacesChanged');
export const libraryAdminActed = fact('libraryAdminActed');
export const libraryModeChanged = fact('libraryModeChanged');
export const quarantineChanged = fact('quarantineChanged');
export const upgradesChanged = fact('upgradesChanged');
export const autoDownloadApprovalsChanged = fact('autoDownloadApprovalsChanged');
export const pendingApprovalsChanged = fact('pendingApprovalsChanged');
export const requestApprovalsChanged = fact('requestApprovalsChanged');
export const followedArtistsChanged = fact('followedArtistsChanged');
export const contributionsChanged = fact('contributionsChanged');
export const contributionChanged = fact('contributionChanged');
export const anyWantedChanged = fact('anyWantedChanged');
export const scanScheduleChanged = fact('scanScheduleChanged');
export const albumLocalCopyChanged = fact('albumLocalCopyChanged');
export const albumRemovalsChanged = fact('albumRemovalsChanged');
export const libraryPoliciesChanged = fact('libraryPoliciesChanged');
export const anyLibraryActivityChanged = fact('anyLibraryActivityChanged');
export const repairsChanged = fact('repairsChanged');
export const reviewsChanged = fact('reviewsChanged');
export const retagPairsChanged = fact('retagPairsChanged');
export const searchResultsChanged = fact('searchResultsChanged');
export const recycleBinChanged = fact('recycleBinChanged');
export const recycleBinStatusChanged = fact('recycleBinStatusChanged');
export const recycleBinFolderChanged = fact('recycleBinFolderChanged');
export const libraryPlacementChanged = fact('libraryPlacementChanged');
export const lidarrSettingsChanged = fact('lidarrSettingsChanged');
export const lidarrCandidatesChanged = fact('lidarrCandidatesChanged');
export const anyFollowChanged = fact('anyFollowChanged');
export const homeChanged = fact('homeChanged');
export const layoutChanged = fact('layoutChanged');
export const personalizationChanged = fact('personalizationChanged');
export const cardsChanged = fact('cardsChanged');
export const houseCardsChanged = fact('houseCardsChanged');
export const cardStateChanged = fact('cardStateChanged');
export const cardFeedsChanged = fact('cardFeedsChanged');
export const playlistListChanged = fact('playlistListChanged');
export const playlistFoldersChanged = fact('playlistFoldersChanged');
export const playlistRotationChanged = fact('playlistRotationChanged');
export const smartPlaylistChanged = fact('smartPlaylistChanged');
export const smartPlaylistRemoved = fact('smartPlaylistRemoved');
export const playlistChanged = fact('playlistChanged');
export const playlistRequestStatesChanged = fact('playlistRequestStatesChanged');
export const pluginsChanged = fact('pluginsChanged');
export const pluginFilesChanged = fact('pluginFilesChanged');
export const profileChanged = fact('profileChanged');
export const notificationSettingsSaved = fact('notificationSettingsSaved');
export const adminNotificationsChanged = fact('adminNotificationsChanged');
export const myNotificationsChanged = fact('myNotificationsChanged');
export const ratingsChanged = fact('ratingsChanged');
export const ratingSharingChanged = fact('ratingSharingChanged');
export const playbackRecorded = fact('playbackRecorded');
export const albumMatchesChanged = fact('albumMatchesChanged');
export const remoteSourceChanged = fact('remoteSourceChanged');
export const anyLibraryChanged = fact('anyLibraryChanged');
export const personalMixApprovalsChanged = fact('personalMixApprovalsChanged');
export const sessionsChanged = fact('sessionsChanged');
export const apiKeysChanged = fact('apiKeysChanged');
export const backupsChanged = fact('backupsChanged');
export const cacheStatsChanged = fact('cacheStatsChanged');
export const anyArtistChanged = fact('anyArtistChanged');
export const lyricsChanged = fact('lyricsChanged');
export const albumVideoChanged = fact('albumVideoChanged');
export const anyDiscoverChanged = fact('anyDiscoverChanged');
export const editionChanged = fact('editionChanged');
export const albumGroupChanged = fact('albumGroupChanged');
export const editionPlansChanged = fact('editionPlansChanged');
export const albumHistoryChanged = fact('albumHistoryChanged');
export const favoritesChanged = fact('favoritesChanged');
export const downloadTaskListChanged = fact('downloadTaskListChanged');
export const downloadActivityChanged = fact('downloadActivityChanged');
export const heldFilesChanged = fact('heldFilesChanged');
export const integrationStatusChanged = fact('integrationStatusChanged');
export const albumCopiesChanged = fact('albumCopiesChanged');
export const albumCopiesStale = fact('albumCopiesStale');
export const artistChanged = fact('artistChanged');
export const artistLinkChanged = fact('artistLinkChanged');
export const playlistSourcesDropped = fact('playlistSourcesDropped');
export const discoverRadioChanged = fact('discoverRadioChanged');
export const yearReviewListensChanged = fact('yearReviewListensChanged');

const LIBRARY_LIST_SEGMENTS = new Set([
	'albums',
	'album-count',
	'artist-count',
	'tracks',
	'track-count',
	'album-block',
	'artist-block',
	'track-block',
	'album-letters',
	'artist-letters',
	'track-letters'
]);

const TRACK_LIST_SEGMENTS = new Set(['tracks', 'track-count', 'track-block', 'track-letters']);

type RuleMetaField = 'favorite' | 'rating' | 'play_count' | 'last_played';

const MAX_RULE_GROUP_DEPTH = 16;

function groupHasField(node: unknown, fields: readonly RuleMetaField[], depth: number): boolean {
	if (depth > MAX_RULE_GROUP_DEPTH || typeof node !== 'object' || node === null) return false;
	const { rules, groups } = node as { rules?: unknown; groups?: unknown };
	if (
		Array.isArray(rules) &&
		rules.some(
			(rule) =>
				typeof rule === 'object' &&
				rule !== null &&
				fields.includes((rule as { field?: unknown }).field as RuleMetaField)
		)
	) {
		return true;
	}
	if (Array.isArray(groups)) {
		return groups.some((child) => groupHasField(child, fields, depth + 1));
	}
	return false;
}

function ruleGroupHasField(raw: unknown, ...fields: RuleMetaField[]): boolean {
	if (typeof raw !== 'string' || !raw) return false;
	try {
		return groupHasField(JSON.parse(raw), fields, 0);
	} catch {
		return false;
	}
}

function isFavoritesListQuery(query: { queryKey: QueryKey }): boolean {
	const segment = query.queryKey[3];
	const params = query.queryKey[4];
	if (
		typeof segment !== 'string' ||
		!LIBRARY_LIST_SEGMENTS.has(segment) ||
		typeof params !== 'object' ||
		params === null
	) {
		return false;
	}
	const typed = params as { favorites?: unknown; ruleGroup?: unknown };
	return typed.favorites === true || ruleGroupHasField(typed.ruleGroup, 'favorite');
}

function isRatingListQuery(query: { queryKey: QueryKey }): boolean {
	const segment = query.queryKey[3];
	const params = query.queryKey[4];
	if (
		typeof segment !== 'string' ||
		!LIBRARY_LIST_SEGMENTS.has(segment) ||
		typeof params !== 'object' ||
		params === null
	) {
		return false;
	}
	const typed = params as { rating?: unknown; ruleGroup?: unknown };
	return (
		(typeof typed.rating === 'number' && typed.rating > 0) ||
		ruleGroupHasField(typed.ruleGroup, 'rating')
	);
}

function isHistoryListQuery(query: { queryKey: QueryKey }): boolean {
	const segment = query.queryKey[3];
	const params = query.queryKey[4];
	if (
		typeof segment !== 'string' ||
		!TRACK_LIST_SEGMENTS.has(segment) ||
		typeof params !== 'object' ||
		params === null
	) {
		return false;
	}
	const typed = params as { ruleGroup?: unknown };
	return ruleGroupHasField(typed.ruleGroup, 'play_count', 'last_played');
}

export interface ApplyEffectsOptions {
	/** Skip invalidating queries already updated at or after this epoch ms timestamp. */
	updatedBefore?: number;
}

function filterFor(sweep: Sweep, updatedBefore?: number) {
	const base =
		'everyScope' in sweep
			? {
					...everyScope(...sweep.everyScope),
					...(sweep.mark ? { refetchType: 'none' as const } : {})
				}
			: {
					queryKey: sweep.key,
					...(sweep.exact ? { exact: true } : {}),
					...(sweep.mark ? { refetchType: 'none' as const } : {}),
					...(sweep.favoritesLists ? { predicate: isFavoritesListQuery } : {}),
					...(sweep.ratingLists ? { predicate: isRatingListQuery } : {}),
					...(sweep.historyLists ? { predicate: isHistoryListQuery } : {})
				};
	if (updatedBefore === undefined) return base;
	const prevPredicate = 'predicate' in base ? base.predicate : undefined;
	return {
		...base,
		predicate: (query: Query) => {
			if (prevPredicate && !prevPredicate(query)) return false;
			const updatedAt = query.state?.dataUpdatedAt;
			return typeof updatedAt !== 'number' || updatedAt < updatedBefore;
		}
	};
}

function sweepIdentity(sweep: Sweep): string {
	if ('everyScope' in sweep) {
		return JSON.stringify({ everyScope: sweep.everyScope });
	}
	return JSON.stringify({
		key: sweep.key,
		...(sweep.exact ? { exact: true } : {}),
		...(sweep.favoritesLists ? { favoritesLists: true } : {}),
		...(sweep.ratingLists ? { ratingLists: true } : {}),
		...(sweep.historyLists ? { historyLists: true } : {})
	});
}

function mergeSweeps(prev: Sweep, next: Sweep): Sweep {
	const dropSaved = prev.dropSaved === true || next.dropSaved === true;
	const mark = prev.mark === true && next.mark === true;
	if ('everyScope' in next) {
		return {
			everyScope: next.everyScope,
			...(mark ? { mark: true } : {}),
			...(dropSaved ? { dropSaved: true } : {})
		};
	}
	return {
		key: next.key,
		...(next.exact ? { exact: true } : {}),
		...(next.favoritesLists ? { favoritesLists: true } : {}),
		...(next.ratingLists ? { ratingLists: true } : {}),
		...(next.historyLists ? { historyLists: true } : {}),
		...(mark ? { mark: true } : {}),
		...(dropSaved ? { dropSaved: true } : {})
	};
}

/**
 * Refreshes every area the given facts sweep, each area once, in `client`
 * when one is given (a page's own client from context), else the app's.
 * Collapses a `mark: true` sweep into an active sweep for the same target.
 */
export async function applyEffectsIn(
	client: QueryClient | undefined,
	effects: readonly Effect[],
	options?: ApplyEffectsOptions
): Promise<void> {
	const sweeps = new Map<string, Sweep>();
	for (const { sweeps: list } of effects) {
		for (const sweep of list) {
			const id = sweepIdentity(sweep);
			const prev = sweeps.get(id);
			sweeps.set(id, prev ? mergeSweeps(prev, sweep) : sweep);
		}
	}
	await Promise.all(
		[...sweeps.values()].map((sweep) => {
			const dropSaved = sweep.dropSaved === true;
			const filter = filterFor(sweep, options?.updatedBefore);
			if (!client && !dropSaved) return invalidateQueriesWithPersister(filter);
			return invalidateQueriesWithPersister(filter, undefined, {
				...(client ? { client } : {}),
				...(dropSaved ? { removePersisted: true } : {}),
				...(dropSaved && 'everyScope' in sweep
					? { persistedPredicate: everyScope(...sweep.everyScope).predicate }
					: {})
			});
		})
	);
}

/** Refreshes every area the given facts sweep, each area once. */
export function applyEffects(...effects: Effect[]): Promise<void> {
	return applyEffectsIn(undefined, effects);
}

/** A mutation's options, plus what a success changes. */
export type AppMutationOptions<TData, TError, TVariables, TOnMutateResult> = CreateMutationOptions<
	TData,
	TError,
	TVariables,
	TOnMutateResult
> & {
	/**
	 * The facts a success makes true, applied after `onSuccess`. A mutation
	 * that changes nothing cached says so with an empty list.
	 */
	effects: (data: TData, variables: TVariables, onMutateResult: TOnMutateResult) => Effect[];
	/**
	 * Default error toast fallback passed to `toastStore.fromError` when the
	 * mutation fails and no custom `onError` handler is provided.
	 */
	errorFallback?: string | ((variables: TVariables) => string);
};

/** Resolves `AppMutationOptions` into `CreateMutationOptions` with effects and `errorFallback`. */
export function buildAppMutationOptions<TData, TError, TVariables, TOnMutateResult>(
	options: AppMutationOptions<TData, TError, TVariables, TOnMutateResult>,
	client?: QueryClient
): CreateMutationOptions<TData, TError, TVariables, TOnMutateResult> {
	const { effects, errorFallback, onSuccess, onError, ...rest } = options;
	return {
		...rest,
		onSuccess: async (data, variables, onMutateResult, context) => {
			await onSuccess?.(data, variables, onMutateResult, context);
			// A refresh that fails leaves the change itself done.
			await applyEffectsIn(client, effects(data, variables, onMutateResult)).catch(
				(error: unknown) => console.error('Refreshing after a change failed', error)
			);
		},
		...(onError
			? { onError }
			: errorFallback
				? {
						onError: (error: TError, variables: TVariables) => {
							const fallback =
								typeof errorFallback === 'function' ? errorFallback(variables) : errorFallback;
							toastStore.fromError(error, fallback);
						}
					}
				: {})
	};
}

/**
 * A mutation that declares what it changes. On success it runs `onSuccess`,
 * then refreshes what `effects` names, in `client` when one is given.
 */
export function createAppMutation<
	TData = unknown,
	TError = DefaultError,
	TVariables = void,
	TOnMutateResult = unknown
>(
	options: Accessor<AppMutationOptions<TData, TError, TVariables, TOnMutateResult>>,
	client?: QueryClient
) {
	return createMutation<TData, TError, TVariables, TOnMutateResult>(
		() => buildAppMutationOptions(options(), client),
		client ? () => client : undefined
	);
}

import { get } from 'svelte/store';
import { describe, expect, it, vi } from 'vitest';

vi.mock('$lib/queries/QueryClient', () => ({ invalidateQueriesWithPersister: vi.fn() }));

import { ApiError, SessionExpiredError } from '$lib/api/errors';
import { toastStore } from '$lib/stores/toast';
import {
	applyEffectsIn,
	buildAppMutationOptions,
	catalogChanged,
	EFFECTS,
	favoritesChanged,
	myAppearanceChanged,
	playbackRecorded,
	ratingsChanged,
	type Effect,
	type Sweep
} from './effects';
import { AppearanceQueryKeyFactory } from '$lib/queries/featureKeys';
import { DiscoverQueryKeyFactory } from '$lib/features/discover/queries/DiscoverQueryKeyFactory';
import { invalidateQueriesWithPersister } from '$lib/queries/QueryClient';

const every = (feature: string, ...parts: string[]): Sweep => ({
	everyScope: [feature, ...parts]
});
const key = (...parts: string[]): Sweep => ({ key: parts });
const U = 'user:u';
// card-only reads scoped by read id (canonical feature reads refresh with their feature)
const cardRead = (...feeds: string[]): Sweep[] => feeds.map((f) => key(U, 'cards', 'read', f));
const everyCardRead = (...feeds: string[]): Sweep[] => feeds.map((f) => every('cards', 'read', f));
const LIBRARY_LIST_CARD_READS = ['library.albums', 'library.artists', 'library.tracks'];
const LIBRARY_COUNT_CARD_READS = [
	...LIBRARY_LIST_CARD_READS,
	'library.genres',
	'library.decades',
	'library.formats'
];
const LIBRARY_CARD_READS = [...LIBRARY_COUNT_CARD_READS, 'library.artist_gap'];

// Everything that says where an album stands in the caller's library.
const PLACES: Sweep[] = [
	...['library', 'local', 'albums', 'artist', 'discover', 'home', 'playlists', 'sound'].map(
		(feature) => key(U, feature)
	),
	key(U, 'search'),
	key(U, 'labels', 'releases'),
	...cardRead(...LIBRARY_CARD_READS)
];

// What an admin's library act refreshes for the admin.
const ADMIN_LIBRARY: Sweep[] = [
	key('admin', 'library', 'album-people'),
	key(U, 'requests', 'approval-batches'),
	{ key: [U, 'following', 'admin-approvals', 'count'], exact: true },
	key(U, 'library', 'catalog')
];

// What each fact refreshes. A change here changes what the app reloads after
// a mutation or a server event.
const EXPECTED: Record<keyof typeof EFFECTS, Sweep[]> = {
	catalogChanged: [
		every('labels', 'releases'),
		every('library'),
		every('local'),
		every('genre'),
		every('home'),
		every('playlists', 'smart-list'),
		every('playlists', 'smart-detail'),
		every('playlists', 'smart-matches'),
		every('sound'),
		...everyCardRead(...LIBRARY_CARD_READS, 'smart_playlists.tracks'),
		every('library-management'),
		every('downloads'),
		every('drop-import'),
		key(U, 'search'),
		key(U, 'albums', 'unlinked-copies'),
		{ key: [U, 'discover', 'week'], mark: true },
		...everyCardRead('admin.downloads')
	],
	libraryActivityChanged: [key(U, 'library', 'activity')],
	audioHealthChanged: [key('admin', 'library-management', 'audio-health')],
	libraryOperationsChanged: [
		every('library', 'operations'),
		key('admin', 'library', 'reviews'),
		every('library-management')
	],
	localChanged: [every('local')],
	downloadsChanged: [
		key(U, 'downloads', 'tasks'),
		...cardRead('admin.downloads'),
		key('admin', 'library-management', 'audio-health-replacements')
	],
	requestsChanged: [
		key(U, 'requests'),
		key(U, 'discover', 'week'),
		key(U, 'discover', 'weeks'),
		key(U, 'discover', 'found'),
		key(U, 'discover', 'new-releases'),
		key(U, 'home', 'page'),
		...cardRead('following.releases')
	],
	downloadRequestsChanged: [
		key(U, 'requests'),
		{ key: [U, 'discover', 'week'], mark: true },
		{ key: [U, 'discover', 'weeks'], mark: true },
		{ key: [U, 'discover', 'found'], mark: true },
		{ key: [U, 'discover', 'new-releases'], mark: true },
		{ key: [U, 'home', 'page'], mark: true },
		{ key: [U, 'cards', 'read', 'following.releases'], mark: true },
		{ key: [U, 'cards', 'read', 'admin.downloads'], mark: true }
	],
	searchJobChanged: [key(U, 'downloads', 'search', 'job')],
	searchJobsChanged: [key(U, 'downloads', 'search')],
	dropImportsChanged: [every('drop-import'), { key: [U, 'downloads', 'tasks', 'anon', 0, 'held'] }],
	playlistsChanged: [key(U, 'playlists'), ...cardRead('playlists.list')],
	jamChanged: [key(U, 'jam', 'mine')],
	newReleasesChanged: [
		key(U, 'following', 'new-releases-unseen'),
		...cardRead('following.releases')
	],
	concertsChanged: [key(U, 'following', 'concerts-unseen'), key(U, 'following', 'concerts')],
	wantedChanged: [key(U, 'wanted', 'list')],
	recommendationsChanged: [
		key(U, 'discover', 'feedback'),
		key(U, 'discover', 'week'),
		key(U, 'discover', 'weeks'),
		key(U, 'discover', 'home'),
		key(U, 'discover', 'new-releases'),
		key(U, 'discover', 'radio'),
		key(U, 'discover', 'radio-plan'),
		key(U, 'discover', 'playlist-suggestions'),
		key(U, 'home', 'page'),
		key(U, 'albums', 'similar'),
		key(U, 'artist'),
		key(U, 'sound', 'clock')
	],
	tuningsChanged: [
		key(U, 'discover', 'tunings'),
		key(U, 'discover', 'taste'),
		key(U, 'discover', 'pick-evidence')
	],
	laterChanged: [
		key(U, 'discover', 'later'),
		key(U, 'discover', 'home'),
		key(U, 'discover', 'week'),
		key(U, 'discover', 'weeks'),
		key(U, 'home', 'page')
	],
	statedArtistsChanged: [
		key(U, 'discover', 'stated-artists'),
		key(U, 'discover', 'taste'),
		key(U, 'discover', 'week'),
		key(U, 'discover', 'home')
	],
	pickHeard: [key(U, 'discover', 'week')],
	discoverPrefsChanged: [key(U, 'discover', 'prefs'), key(U, 'discover', 'week')],
	discoverPoolReady: [
		key(U, 'discover', 'week'),
		key(U, 'discover', 'taste'),
		key(U, 'discover', 'pick-evidence')
	],
	artistDuplicatesChanged: [every('library', 'artist-reconciliation')],
	usersChanged: [key(U, 'auth', 'admin-users')],
	authProvidersChanged: [key('shared', 'auth', 'providers')],
	userImportCandidatesChanged: [key(U, 'auth', 'import', 'job')],
	userQuotaChanged: [key('admin', 'auth', 'user-quota', 'u')],
	albumReread: [
		key(U, 'albums', 'tracks', 'job'),
		key('shared', 'albums', 'about', 'job'),
		key(U, 'album-match', 'job'),
		key(U, 'library', 'album', 'job')
	],
	albumHeaderChanged: [key(U, 'albums', 'basic', 'job')],
	albumCoverRefreshed: [
		key(U, 'library', 'catalog', 'album-detail', 'job'),
		key(U, 'library', 'catalog', 'cover-candidates', 'job'),
		key(U, 'library', 'catalog', 'album-copies'),
		{ key: [U, 'library', 'catalog'], mark: true },
		{ key: [U, 'home'], mark: true },
		every('local'),
		key(U, 'playlists', 'smart-list'),
		key(U, 'playlists', 'smart-detail'),
		key(U, 'playlists', 'smart-matches'),
		...cardRead('smart_playlists.tracks')
	],
	appPasswordsChanged: [key(U, 'connect-apps', 'app-passwords')],
	sharesChanged: [key(U, 'connect-apps', 'shares')],
	appPasswordRosterChanged: [key('admin', 'connect-apps', 'app-passwords')],
	connectAppsSettingsChanged: [
		key('shared', 'connect-apps', 'settings'),
		key('shared', 'connect-apps', 'conversion'),
		every('connect-apps', 'shares')
	],
	appConnectSettingsChanged: [key('admin', 'connect-apps', 'app-connect')],
	myConnectAppsChanged: [key(U, 'connect-apps', 'mine')],
	myAppearanceChanged: [key(U, 'appearance', 'css-saves')],
	cssThemesChanged: [key(U, 'appearance', 'css-themes'), key('admin', 'appearance', 'css-themes')],
	adminCssThemesChanged: [
		key('admin', 'appearance', 'css-themes'),
		key(U, 'appearance', 'shared-css-themes'),
		key(U, 'appearance', 'css-themes')
	],
	siteAppearanceChanged: [key('admin', 'appearance', 'site'), every('appearance', 'mine')],
	userCustomCssChanged: [key('admin', 'appearance', 'user-custom-css', 'u')],
	myScrobbleServersChanged: [
		key(U, 'me', 'scrobble-servers'),
		key(U, 'me', 'scrobble-preferences')
	],
	scrobbleServersChanged: [
		key('admin', 'admin', 'scrobble-servers'),
		every('me', 'scrobble-servers'),
		every('me', 'scrobble-preferences')
	],
	connectionsChanged: [
		key(U, 'me', 'connections'),
		key(U, 'me', 'sonos'),
		key(U, 'spotify', 'link'),
		key(U, 'listenbrainz', 'playlists'),
		key(U, 'me', 'scrobble-status'),
		key(U, 'layouts', 'home')
	],
	sonosSettingsChanged: [key(U, 'me', 'sonos')],
	sourcePlaylistsChanged: [key(U, 'source-playlists', 'job')],
	spotifyPlaylistsChanged: [key(U, 'spotify', 'playlists')],
	playlistSyncChanged: [
		key(U, 'playlists', 'sync', 'job'),
		key(U, 'playlists', 'request-state', 'job'),
		key(U, 'playlists', 'list')
	],
	playlistSyncApprovalsChanged: [key('admin', 'requests', 'playlist-sync-approvals')],
	discoverHomeChanged: [key(U, 'discover', 'home')],
	discoverHistoryForgotten: [
		{ key: [U, 'discover'], dropSaved: true },
		{ key: [U, 'home', 'page'], dropSaved: true },
		key(U, 'me', 'listening-history'),
		key(U, 'year'),
		{ key: [U, 'sound', 'clock'], dropSaved: true }
	],
	listeningHistoryChanged: [key(U, 'me', 'listening-history'), key(U, 'year')],
	yearReviewListensChanged: [key(U, 'year'), key(U, 'me', 'scrobble-preferences')],
	soundClockChanged: [key(U, 'sound', 'clock')],
	recommendationSourcesChanged: [
		key(U, 'albums', 'similar'),
		key(U, 'artist'),
		key(U, 'section-prefs'),
		every('layouts')
	],
	discoveryBatchesChanged: [key(U, 'discover', 'batches')],
	discoveryBatchChanged: [key(U, 'discover', 'batch', 'job')],
	libraryCountsChanged: [
		key(U, 'library', 'catalog', 'stats'),
		key(U, 'library', 'catalog', 'recently-added'),
		...cardRead(...LIBRARY_COUNT_CARD_READS)
	],
	downloadReadinessChanged: [
		key('shared', 'downloads', 'client-status'),
		key('admin', 'downloads', 'sabnzbd-status'),
		key('admin', 'downloads', 'nzbget-status'),
		key('admin', 'downloads', 'deemix-status'),
		every('home'),
		key('admin', 'health', 'problems'),
		key('admin', 'library-management', 'audio-health-replacements')
	],
	slskdSettingsChanged: [
		key('admin', 'downloads', 'client-config'),
		key('admin', 'health', 'problems')
	],
	usenetSettingsChanged: [
		key('admin', 'downloads', 'sabnzbd'),
		key('admin', 'downloads', 'nzbget'),
		key('admin', 'downloads', 'prowlarr'),
		key('admin', 'downloads', 'indexers'),
		key('admin', 'health', 'problems')
	],
	deemixSettingsChanged: [key('admin', 'downloads', 'deemix'), key('admin', 'health', 'problems')],
	sourcePriorityChanged: [key('admin', 'downloads', 'source-priority')],
	downloadPolicyChanged: [key('admin', 'downloads', 'policy')],
	wantedSettingsChanged: [key('admin', 'downloads', 'wanted-settings')],
	importFolderChanged: [
		key(U, 'settings', 'import-folder-status'),
		key('admin', 'health', 'problems')
	],
	soundAnalysisChanged: [
		key(U, 'settings', 'sound-analysis-status'),
		key(U, 'home', 'integration-status'),
		key(U, 'section-prefs'),
		key(U, 'discover'),
		key(U, 'sound')
	],
	anyDownloadChanged: [every('downloads'), ...everyCardRead('admin.downloads')],
	anyRequestChanged: [every('requests')],
	albumStatusChanged: [key(U, 'library', 'album', 'job')],
	libraryChanged: [
		every('labels', 'releases'),
		every('library'),
		every('local'),
		every('genre'),
		every('home'),
		every('playlists', 'smart-list'),
		every('playlists', 'smart-detail'),
		every('playlists', 'smart-matches'),
		every('sound'),
		...everyCardRead(...LIBRARY_CARD_READS, 'smart_playlists.tracks')
	],
	libraryPlacesChanged: PLACES,
	libraryAdminActed: ADMIN_LIBRARY,
	libraryModeChanged: [key(U, 'auth', 'admin-users'), key('user:job', 'profile'), ...ADMIN_LIBRARY],
	quarantineChanged: [key('admin', 'downloads', 'quarantine')],
	upgradesChanged: [key('admin', 'downloads', 'cutoff-unmet')],
	autoDownloadApprovalsChanged: [key(U, 'following', 'admin-approvals')],
	pendingApprovalsChanged: [{ key: [U, 'following', 'admin-approvals', 'count'], exact: true }],
	requestApprovalsChanged: [
		key(U, 'requests', 'approvals'),
		key(U, 'requests', 'approval-batches')
	],
	followedArtistsChanged: [key(U, 'following', 'artists')],
	contributionsChanged: [key(U, 'library-contributions')],
	contributionChanged: [key(U, 'library-contributions', 'detail', 'job')],
	anyWantedChanged: [every('wanted')],
	scanScheduleChanged: [key('admin', 'library', 'scan-schedule')],
	albumLocalCopyChanged: [key(U, 'album-match', 'job', 'local')],
	albumRemovalsChanged: [key(U, 'library', 'catalog', 'album-removals')],
	anyLibraryActivityChanged: [every('library', 'activity')],
	repairsChanged: [key('admin', 'library', 'operations', 'repairs')],
	reviewsChanged: [key('admin', 'library', 'reviews')],
	libraryPoliciesChanged: [key('admin', 'library', 'policy')],
	retagPairsChanged: [key('admin', 'library', 'retag-pairs')],
	searchResultsChanged: [key(U, 'search')],
	recycleBinChanged: [key(U, 'library', 'catalog', 'recycle-bin')],
	recycleBinStatusChanged: [key(U, 'library', 'catalog', 'recycle-bin', 'status')],
	recycleBinFolderChanged: [
		key(U, 'library-management', 'settings'),
		key(U, 'library', 'catalog', 'recycle-bin')
	],
	libraryPlacementChanged: [key(U, 'library-management', 'placement')],
	lidarrSettingsChanged: [key('admin', 'lidarr-import', 'config')],
	lidarrCandidatesChanged: [key(U, 'lidarr-import', 'candidates')],
	anyFollowChanged: [every('following'), every('follow'), ...everyCardRead('following.releases')],
	homeChanged: [every('home')],
	layoutChanged: [key(U, 'layouts', 'job'), key('admin', 'layouts', 'house', 'job')],
	personalizationChanged: [
		key('admin', 'layouts', 'personalization'),
		every('layouts'),
		every('home', 'page'),
		every('cards', 'list'),
		every('cards', 'plugin-routes'),
		every('cards', 'feeds'),
		every('cards', 'feed-data'),
		key('admin', 'cards', 'settings'),
		key('admin', 'cards', 'usage')
	],
	cardsChanged: [
		key(U, 'cards', 'list'),
		key('admin', 'cards', 'usage'),
		key(U, 'layouts', 'home')
	],
	houseCardsChanged: [every('cards', 'list'), key('admin', 'cards', 'usage'), every('layouts')],
	cardStateChanged: [key(U, 'cards', 'state', 'job')],
	cardFeedsChanged: [
		key('admin', 'cards', 'admin-feeds'),
		every('cards', 'feeds'),
		every('cards', 'feed-data')
	],
	playlistListChanged: [key(U, 'playlists', 'list'), ...cardRead('playlists.list')],
	playlistFoldersChanged: [key(U, 'playlists', 'folders')],
	playlistRotationChanged: [key(U, 'playlists', 'rotation'), key(U, 'playlists', 'list')],
	smartPlaylistChanged: [
		key(U, 'playlists', 'smart-list'),
		key(U, 'playlists', 'smart-detail', 'job'),
		key(U, 'playlists', 'smart-matches', 'job'),
		...cardRead('smart_playlists.tracks')
	],
	smartPlaylistRemoved: [key(U, 'playlists', 'smart-list'), ...cardRead('smart_playlists.tracks')],
	playlistChanged: [key(U, 'playlists', 'detail', 'job'), key(U, 'playlists', 'members', 'job')],
	playlistDetailsChanged: [key(U, 'playlists', 'detail')],
	pluginsChanged: [every('plugins'), every('cards', 'plugin-routes')],
	pluginFilesChanged: [key('admin', 'plugins', 'files', 'u')],
	profileChanged: [key(U, 'profile')],
	notificationSettingsSaved: [
		every('notifications', 'settings'),
		every('notifications', 'mine'),
		key('admin', 'health', 'problems')
	],
	adminNotificationsChanged: [key('admin', 'notifications', 'admin-targets')],
	myNotificationsChanged: [key(U, 'notifications', 'mine')],
	ratingsChanged: [
		key(U, 'ratings'),
		key(U, 'playlists', 'smart-list'),
		key(U, 'playlists', 'smart-detail'),
		key(U, 'playlists', 'smart-matches'),
		{ key: [U, 'library', 'catalog'], mark: true },
		{ key: [U, 'library', 'catalog'], ratingLists: true },
		...cardRead(...LIBRARY_LIST_CARD_READS, 'smart_playlists.tracks')
	],
	ratingSharingChanged: [
		key(U, 'rating-sharing'),
		key(U, 'ratings'),
		key(U, 'playlists', 'smart-list'),
		key(U, 'playlists', 'smart-detail'),
		key(U, 'playlists', 'smart-matches'),
		{ key: [U, 'library', 'catalog'], mark: true },
		{ key: [U, 'library', 'catalog'], ratingLists: true },
		...cardRead(...LIBRARY_LIST_CARD_READS, 'smart_playlists.tracks')
	],
	playbackRecorded: [
		{ key: [U, 'library', 'catalog'], mark: true },
		{ key: [U, 'library', 'catalog'], historyLists: true },
		{ key: [U, 'playlists', 'smart-list'], mark: true },
		{ key: [U, 'playlists', 'smart-detail'], mark: true },
		{ key: [U, 'playlists', 'smart-matches'], mark: true },
		{ key: [U, 'sound', 'clock'], mark: true },
		{ key: [U, 'cards', 'read', 'library.tracks'], mark: true },
		{ key: [U, 'cards', 'read', 'smart_playlists.tracks'], mark: true }
	],
	albumMatchesChanged: [key(U, 'album-match')],
	remoteSourceChanged: [key(U, 'remotes', 'job')],
	anyLibraryChanged: [every('library'), ...everyCardRead(...LIBRARY_CARD_READS)],
	personalMixApprovalsChanged: [
		key('admin', 'me', 'scrobble-preferences', 'personal-mix-approvals')
	],
	sessionsChanged: [key(U, 'auth', 'sessions', 'list')],
	apiKeysChanged: [key('admin', 'api-keys', 'list')],
	backupsChanged: [key('admin', 'system', 'backups'), key('admin', 'health', 'problems')],
	cacheStatsChanged: [key(U, 'admin', 'cache', 'stats')],
	unheldPreviewChanged: [key(U, 'settings', 'retention', 'unheld-preview')],
	anyArtistChanged: [{ everyScope: ['artist'], dropSaved: true }],
	lyricsChanged: [every('lyrics')],
	albumVideoChanged: [key('shared', 'albums', 'youtube-link', 'u')],
	anyDiscoverChanged: [every('discover')],
	editionChanged: [
		key(U, 'albums', 'unlinked-copies'),
		key(U, 'library', 'catalog', 'edition', 'job'),
		key(U, 'library', 'catalog', 'album-detail', 'job'),
		key(U, 'library', 'catalog', 'album-tracks', 'job'),
		key(U, 'library', 'catalog', 'album-copies'),
		key(U, 'library', 'album'),
		key(U, 'library', 'catalog', 'unconfirmed'),
		key(U, 'library', 'catalog', 'stats'),
		key('admin', 'library', 'reviews'),
		every('library-management')
	],
	albumGroupChanged: [
		key(U, 'albums', 'basic', 'job'),
		key(U, 'albums', 'tracks', 'job'),
		key(U, 'albums', 'editions', 'job'),
		key('shared', 'albums', 'purchase-options', 'job')
	],
	editionPlansChanged: [key(U, 'library', 'catalog', 'edition', 'job', 'plan')],
	albumHistoryChanged: [key(U, 'library', 'catalog', 'album-history', 'job')],
	favoritesChanged: [
		{ key: [U, 'library', 'catalog'], mark: true },
		{ key: [U, 'library', 'album'], mark: true },
		{ key: [U, 'library', 'catalog', 'stats'], exact: true },
		{ key: [U, 'library', 'catalog'], favoritesLists: true },
		key(U, 'playlists', 'smart-list'),
		key(U, 'playlists', 'smart-detail'),
		key(U, 'playlists', 'smart-matches'),
		...cardRead(...LIBRARY_LIST_CARD_READS, 'smart_playlists.tracks')
	],
	downloadTaskListChanged: [{ key: [U, 'downloads', 'tasks', 'anon', 0], exact: true }],
	downloadActivityChanged: [{ key: [U, 'downloads', 'tasks', 'anon', 0, 'activity'], exact: true }],
	heldFilesChanged: [{ key: [U, 'downloads', 'tasks', 'anon', 0, 'held'] }],
	integrationStatusChanged: [key(U, 'home', 'integration-status')],
	albumCopiesChanged: [key(U, 'album-match', 'job')],
	albumCopiesStale: [{ key: [U, 'album-match', 'job'], mark: true }],
	artistChanged: [key(U, 'artist', 'job')],
	artistLinkChanged: [
		key(U, 'library', 'artist-link', 'job'),
		key(U, 'library', 'catalog', 'artist-detail', 'job'),
		key(U, 'library', 'catalog', 'artist-detail', 'x'),
		key(U, 'artist', 'x'),
		every('library', 'artist-reconciliation')
	],
	playlistRequestStatesChanged: [every('playlists', 'request-state')],
	playlistSourcesDropped: [
		{ key: [U, 'playlists', 'sources', 'job'], exact: true, dropSaved: true }
	],
	discoverRadioChanged: [{ key: [U, 'discover', 'radio', 'job', 'x', {}] }]
};

describe('effects', () => {
	it.each(Object.keys(EXPECTED) as (keyof typeof EFFECTS)[])('%s refreshes its areas', (name) => {
		const build = EFFECTS[name] as (...args: string[]) => Sweep[];
		expect(JSON.parse(JSON.stringify(build('u', 'job', 'x')))).toEqual(EXPECTED[name]);
	});

	it("layoutChanged refreshes Home's page with Home's board", () => {
		expect(EFFECTS.layoutChanged('u', 'home')).toEqual([
			key(U, 'layouts', 'home'),
			key('admin', 'layouts', 'house', 'home'),
			key(U, 'home', 'page')
		]);
	});

	it('names every fact in the table', () => {
		expect(Object.keys(EFFECTS).sort()).toEqual(Object.keys(EXPECTED).sort());
	});

	it('downloadsChanged refreshes the Audio Health replacement overlay without reloading findings', () => {
		const sweeps = EFFECTS.downloadsChanged('u');
		expect(sweeps).toContainEqual(key('admin', 'library-management', 'audio-health-replacements'));
		expect(
			sweeps.some(
				(sweep) =>
					'key' in sweep &&
					sweep.key[0] === 'admin' &&
					sweep.key[1] === 'library-management' &&
					sweep.key[2] === 'audio-health'
			)
		).toBe(false);
	});

	it('favoritesChanged actively refetches stats and mounted favourites list queries only', async () => {
		const mockInvalidate = vi.mocked(invalidateQueriesWithPersister);
		mockInvalidate.mockClear();

		await applyEffectsIn(undefined, [favoritesChanged('u')]);

		const filters = mockInvalidate.mock.calls.map(([filter]) => filter);
		expect(filters).toContainEqual({
			queryKey: [U, 'library', 'catalog', 'stats'],
			exact: true
		});
		const listSweep = filters.find(
			(filter) =>
				Array.isArray(filter?.queryKey) &&
				filter.queryKey.join('/') === `${U}/library/catalog` &&
				typeof filter.predicate === 'function'
		);
		expect(listSweep).toBeDefined();
		const matches = listSweep!.predicate!;
		const check = (queryKey: readonly unknown[]) =>
			matches({ queryKey } as Parameters<typeof matches>[0]);

		expect(check([U, 'library', 'catalog', 'album-block', { favorites: true }, 0])).toBe(true);
		expect(check([U, 'library', 'catalog', 'artist-block', { favorites: true }, 0])).toBe(true);
		expect(check([U, 'library', 'catalog', 'track-block', { favorites: true }, 0])).toBe(true);
		expect(check([U, 'library', 'catalog', 'album-letters', { favorites: true }])).toBe(true);
		expect(check([U, 'library', 'catalog', 'album-block', { favorites: false }, 0])).toBe(false);
		expect(check([U, 'library', 'catalog', 'track-block', { limit: 100 }, 0])).toBe(false);
		expect(check([U, 'library', 'catalog', 'album-detail', 'a1'])).toBe(false);
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-block',
				{
					ruleGroup: JSON.stringify({ match: 'all', rules: [{ field: 'favorite', value: false }] })
				},
				0
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-letters',
				{ ruleGroup: JSON.stringify({ match: 'all', rules: [{ field: 'favorite', value: true }] }) }
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-block',
				{
					ruleGroup: JSON.stringify({ match: 'all', rules: [{ field: 'favorite', value: false }] })
				},
				0
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-letters',
				{ ruleGroup: JSON.stringify({ match: 'all', rules: [{ field: 'favorite', value: true }] }) }
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-count',
				{ ruleGroup: JSON.stringify({ match: 'all', rules: [{ field: 'favorite', value: true }] }) }
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'artist-block',
				{
					ruleGroup: JSON.stringify({ match: 'all', rules: [{ field: 'favorite', value: false }] })
				},
				0
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'artist-letters',
				{ ruleGroup: JSON.stringify({ match: 'all', rules: [{ field: 'favorite', value: true }] }) }
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'artist-count',
				{ ruleGroup: JSON.stringify({ match: 'all', rules: [{ field: 'favorite', value: true }] }) }
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'year', op: 'at_least', value: 2000 }]
					})
				},
				0
			])
		).toBe(false);
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'genre', op: 'is', value: 'Rock' }]
					})
				},
				0
			])
		).toBe(false);
	});

	it('ratingsChanged actively refetches mounted rating-filtered lists and rating smart rules only', async () => {
		const mockInvalidate = vi.mocked(invalidateQueriesWithPersister);
		mockInvalidate.mockClear();

		await applyEffectsIn(undefined, [ratingsChanged('u')]);

		const filters = mockInvalidate.mock.calls.map(([filter]) => filter);
		const listSweep = filters.find(
			(filter) =>
				Array.isArray(filter?.queryKey) &&
				filter.queryKey.join('/') === `${U}/library/catalog` &&
				typeof filter.predicate === 'function'
		);
		expect(listSweep).toBeDefined();
		const matches = listSweep!.predicate!;
		const check = (queryKey: readonly unknown[]) =>
			matches({ queryKey } as Parameters<typeof matches>[0]);

		expect(check([U, 'library', 'catalog', 'track-block', { rating: 4 }, 0])).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'is_unrated' }]
					})
				},
				0
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-count',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'at_least', value: 4 }]
					})
				}
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'is_unrated' }]
					})
				},
				0
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-letters',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'at_least', value: 4 }]
					})
				}
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-count',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'at_least', value: 4 }]
					})
				}
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'artist-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'at_most', value: 3 }]
					})
				},
				0
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'artist-letters',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'is_unrated' }]
					})
				}
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'artist-count',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'is', value: 5 }]
					})
				}
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'genre', op: 'is_not', value: 'Holiday' }]
					})
				},
				0
			])
		).toBe(false);
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'artist', op: 'is', artist_id: 'a1' }]
					})
				},
				0
			])
		).toBe(false);
		expect(check([U, 'library', 'catalog', 'track-block', { limit: 100 }, 0])).toBe(false);
	});

	it('playbackRecorded actively refetches mounted history-rule track lists and marks smart playlists stale', async () => {
		const mockInvalidate = vi.mocked(invalidateQueriesWithPersister);
		mockInvalidate.mockClear();

		await applyEffectsIn(undefined, [playbackRecorded('u')]);

		const filters = mockInvalidate.mock.calls.map(([filter]) => filter);
		expect(filters).toContainEqual({
			queryKey: [U, 'library', 'catalog'],
			refetchType: 'none'
		});
		expect(filters).toContainEqual({
			queryKey: [U, 'playlists', 'smart-list'],
			refetchType: 'none'
		});
		expect(filters).toContainEqual({
			queryKey: [U, 'playlists', 'smart-detail'],
			refetchType: 'none'
		});
		expect(filters).toContainEqual({
			queryKey: [U, 'playlists', 'smart-matches'],
			refetchType: 'none'
		});
		expect(filters).toContainEqual({
			queryKey: [U, 'sound', 'clock'],
			refetchType: 'none'
		});

		const historySweep = filters.find(
			(filter) =>
				Array.isArray(filter?.queryKey) &&
				filter.queryKey.join('/') === `${U}/library/catalog` &&
				typeof filter.predicate === 'function'
		);
		expect(historySweep).toBeDefined();
		expect(historySweep?.refetchType).toBeUndefined();
		const matches = historySweep!.predicate!;
		const check = (queryKey: readonly unknown[]) =>
			matches({ queryKey } as Parameters<typeof matches>[0]);

		expect(
			check([
				U,
				'library',
				'catalog',
				'track-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'play_count', op: 'at_least', value: 3 }]
					})
				},
				0
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-letters',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'last_played', op: 'not_in_last', days: 90 }]
					})
				}
			])
		).toBe(true);
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-count',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'last_played', op: 'never' }]
					})
				}
			])
		).toBe(true);
		// Non-history track lists and album/artist lists are NOT actively refetched.
		expect(
			check([
				U,
				'library',
				'catalog',
				'track-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'rating', op: 'at_least', value: 4 }]
					})
				},
				0
			])
		).toBe(false);
		expect(check([U, 'library', 'catalog', 'track-block', { limit: 100 }, 0])).toBe(false);
		expect(
			check([
				U,
				'library',
				'catalog',
				'album-block',
				{
					ruleGroup: JSON.stringify({
						match: 'all',
						rules: [{ field: 'play_count', op: 'at_least', value: 1 }]
					})
				},
				0
			])
		).toBe(false);
	});

	it('recurses into nested RuleGroup.groups up to depth 16 for favorite, rating, and history filters', async () => {
		const mockInvalidate = vi.mocked(invalidateQueriesWithPersister);
		const predicateFor = async (effect: Effect) => {
			mockInvalidate.mockClear();
			await applyEffectsIn(undefined, [effect]);
			const sweep = mockInvalidate.mock.calls
				.map(([filter]) => filter)
				.find(
					(filter) =>
						Array.isArray(filter?.queryKey) &&
						filter.queryKey.join('/') === `${U}/library/catalog` &&
						typeof filter.predicate === 'function'
				);
			expect(sweep).toBeDefined();
			const matches = sweep!.predicate!;
			return (ruleGroup: unknown) => {
				const queryKey: readonly unknown[] = [
					U,
					'library',
					'catalog',
					'track-block',
					{ ruleGroup: JSON.stringify(ruleGroup) },
					0
				];
				return matches({ queryKey } as Parameters<typeof matches>[0]);
			};
		};

		const nested = (depth: number, rule: Record<string, unknown>) => {
			let node: Record<string, unknown> = { match: 'all', rules: [rule] };
			for (let i = 0; i < depth; i++) {
				node = { match: 'any', rules: [], groups: [node] };
			}
			return node;
		};

		const favCheck = await predicateFor(favoritesChanged('u'));
		expect(favCheck(nested(3, { field: 'favorite', value: true }))).toBe(true);
		expect(favCheck(nested(16, { field: 'favorite', value: true }))).toBe(true);
		expect(favCheck(nested(17, { field: 'favorite', value: true }))).toBe(false);

		const ratingCheck = await predicateFor(ratingsChanged('u'));
		expect(ratingCheck(nested(2, { field: 'rating', op: 'at_least', value: 4 }))).toBe(true);
		expect(ratingCheck(nested(17, { field: 'rating', op: 'at_least', value: 4 }))).toBe(false);

		const historyCheck = await predicateFor(playbackRecorded('u'));
		expect(historyCheck(nested(2, { field: 'play_count', op: 'at_least', value: 1 }))).toBe(true);
		expect(historyCheck(nested(2, { field: 'last_played', op: 'never' }))).toBe(true);
		expect(historyCheck(nested(17, { field: 'play_count', op: 'at_least', value: 1 }))).toBe(false);
	});

	it('keeps cssSaves as a sibling of mine so myAppearanceChanged never refetches mine', async () => {
		const mine = AppearanceQueryKeyFactory.mine('u');
		const cssSaves = AppearanceQueryKeyFactory.cssSaves('u');
		expect(cssSaves.slice(0, mine.length)).not.toEqual(mine);

		const mockInvalidate = vi.mocked(invalidateQueriesWithPersister);
		mockInvalidate.mockClear();
		await applyEffectsIn(undefined, [myAppearanceChanged('u')]);

		expect(mockInvalidate).toHaveBeenCalledOnce();
		expect(mockInvalidate).toHaveBeenCalledWith({ queryKey: cssSaves });
	});

	it('collapses mark: true sweeps when an active sweep for the same target is in the batch', async () => {
		const mockInvalidate = vi.mocked(invalidateQueriesWithPersister);
		mockInvalidate.mockClear();

		const markFirst: Effect = {
			name: 'catalogChanged',
			sweeps: [
				{ key: [U, 'discover', 'week'], mark: true },
				{ everyScope: ['library-management'], mark: true }
			]
		};
		const activeSecond: Effect = {
			name: 'discoverPoolReady',
			sweeps: [{ key: [U, 'discover', 'week'] }, { everyScope: ['library-management'] }]
		};

		await applyEffectsIn(undefined, [markFirst, activeSecond]);
		const filters = mockInvalidate.mock.calls.map(([filter]) => filter);
		expect(filters).toHaveLength(2);
		expect(filters[0]).toEqual({ queryKey: [U, 'discover', 'week'] });
		expect(filters[1]?.refetchType).toBeUndefined();

		// Reverse order (active first, mark second) also collapses to active.
		mockInvalidate.mockClear();
		await applyEffectsIn(undefined, [activeSecond, markFirst]);
		const reverseFilters = mockInvalidate.mock.calls.map(([filter]) => filter);
		expect(reverseFilters).toHaveLength(2);
		expect(reverseFilters[0]).toEqual({ queryKey: [U, 'discover', 'week'] });
		expect(reverseFilters[1]?.refetchType).toBeUndefined();
	});

	it('catalogChanged marks discover.week stale without actively refetching it', async () => {
		const mockInvalidate = vi.mocked(invalidateQueriesWithPersister);
		mockInvalidate.mockClear();

		await applyEffectsIn(undefined, [catalogChanged('u')]);
		const filters = mockInvalidate.mock.calls.map(([filter]) => filter);
		expect(filters).toContainEqual({
			queryKey: DiscoverQueryKeyFactory.v3.week('u'),
			refetchType: 'none'
		});
	});
});

describe('buildAppMutationOptions errorFallback', () => {
	const ctx = {} as Parameters<
		NonNullable<ReturnType<typeof buildAppMutationOptions>['onError']>
	>[3];

	it('wires string and per-variable errorFallback through toastStore.fromError', () => {
		toastStore.hide();
		const built = buildAppMutationOptions({
			mutationFn: async () => undefined,
			effects: () => [],
			errorFallback: "Couldn't save that."
		});
		const error = new ApiError(500, 'Internal server error', 'INTERNAL_ERROR', {
			error_id: '4f1c2a9e-7d3b-4c1a-9e2f-0123456789ab'
		});
		built.onError?.(error, undefined, undefined, ctx);
		expect(get(toastStore)).toMatchObject({
			type: 'error',
			message: "Couldn't save that.",
			ref: '4f1c2a9e'
		});

		toastStore.hide();
		built.onError?.(new SessionExpiredError(), undefined, undefined, ctx);
		expect(get(toastStore)).toBeNull();

		const dynamic = buildAppMutationOptions<void, Error, { title: string }, unknown>({
			mutationFn: async () => undefined,
			effects: () => [],
			errorFallback: (vars) => `Couldn't stop watching ${vars.title}.`
		});
		dynamic.onError?.(new Error('network'), { title: 'Kid A' }, undefined, ctx);
		expect(get(toastStore)).toMatchObject({
			type: 'error',
			message: "Couldn't stop watching Kid A."
		});
		toastStore.hide();
	});

	it('lets a custom onError override errorFallback and omits onError when neither is given', () => {
		toastStore.hide();
		const custom = vi.fn();
		const withCustom = buildAppMutationOptions({
			mutationFn: async () => undefined,
			effects: () => [],
			errorFallback: 'Should not run',
			onError: custom
		});
		const err = new Error('boom');
		withCustom.onError?.(err, undefined, undefined, ctx);
		expect(custom).toHaveBeenCalledWith(err, undefined, undefined, ctx);
		expect(get(toastStore)).toBeNull();

		const plain = buildAppMutationOptions({
			mutationFn: async () => undefined,
			effects: () => []
		});
		expect(plain.onError).toBeUndefined();
	});
});

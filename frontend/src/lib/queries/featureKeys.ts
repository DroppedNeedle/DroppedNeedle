import type { SourceType } from '$lib/features/player/playback/types';
import { ADMIN, key, SHARED, userScope } from '$lib/queries/keys';
import type { RemoteMatchHints } from '$lib/queries/remotes/params';
import type { RemoteSource } from '$lib/features/remote-library/queries/types';

// The keys of the small features that effects.ts sweeps. They live apart from
// those features' one file so that effects.ts, which every mutation imports,
// does not import every hook in turn.
type UserId = string | null | undefined;

// An artist's MusicBrainz link. The caller's: it says whether they set it.
// Under the library feature, so a catalog refresh reloads it.
// The caller's theme and custom CSS, which also carry the site's CSS. The
// site section and one person's CSS summary are the admin's.
export const AppearanceQueryKeyFactory = {
	feature: 'appearance',
	mine: (userId: UserId) => key(userScope(userId), 'appearance', 'mine'),
	cssSaves: (userId: UserId) => key(userScope(userId), 'appearance', 'css-saves'),
	cssThemes: (userId: UserId) => key(userScope(userId), 'appearance', 'css-themes'),
	cssTheme: (userId: UserId, themeId: string) =>
		[...AppearanceQueryKeyFactory.cssThemes(userId), themeId] as const,
	// Shared themes are other people's, so the list differs per caller and
	// is the caller's; an admin's moderation list and reviews are the admins'.
	sharedCssThemes: (userId: UserId) => key(userScope(userId), 'appearance', 'shared-css-themes'),
	adminCssThemes: () => key(ADMIN, 'appearance', 'css-themes'),
	adminCssTheme: (themeId: string) =>
		[...AppearanceQueryKeyFactory.adminCssThemes(), themeId] as const,
	site: () => key(ADMIN, 'appearance', 'site'),
	userCustomCss: (accountId: string) => key(ADMIN, 'appearance', 'user-custom-css', accountId)
};

export const ArtistLinkQueryKeyFactory = {
	link: (userId: UserId, artistId: string) =>
		key(userScope(userId), 'library', 'artist-link', artistId)
};

export const GenreQueryKeyFactory = {
	feature: 'genre',
	detail: (userId: UserId, genre: string) =>
		key(userScope(userId), 'genre', genre.trim().toLocaleLowerCase()),
	artistPages: (userId: UserId, genre: string) =>
		[...GenreQueryKeyFactory.detail(userId, genre), 'artists'] as const,
	albumPages: (userId: UserId, genre: string) =>
		[...GenreQueryKeyFactory.detail(userId, genre), 'albums'] as const
};

export const HomeQueryKeyFactory = {
	feature: 'home',
	home: (userId: UserId) => key(userScope(userId), 'home', 'page'),
	integrationStatus: (userId: UserId) => key(userScope(userId), 'home', 'integration-status')
};

// Each curator sees their own import jobs (admins may see all), so the jobs
// are the caller's.
export const DropImportQueryKeyFactory = {
	feature: 'drop-import',
	jobs: (userId: string | null | undefined, all: boolean) =>
		key(userScope(userId), 'drop-import', 'jobs', { all })
};

// The caller's Jam, invites, and (only while the host's sheet is open) its guest link.
export const JamQueryKeyFactory = {
	feature: 'jam',
	mine: (userId: UserId) => key(userScope(userId), 'jam', 'mine'),
	guests: (userId: UserId, stamp: string) => key(userScope(userId), 'jam', 'guests', stamp)
};

export const LyricsQueryKeyFactory = {
	feature: 'lyrics',
	lyrics: (
		userId: string | null | undefined,
		navidromeScope: string | undefined,
		sourceType: SourceType | undefined,
		trackSourceId: string | undefined,
		artistName: string | undefined,
		trackName: string | undefined
	) =>
		key(
			userScope(userId),
			'lyrics',
			navidromeScope,
			sourceType,
			trackSourceId,
			artistName,
			trackName
		)
};

type RatingUserId = string | null | undefined;

/** Sorted and de-duplicated, so the same ids in any order share a key. */
function keyIds(ids: string[]): string[] {
	return [...new Set(ids)].sort();
}

// The caller's own star ratings. Every key sits under the user's root, so
// one invalidation refreshes every page's lookup.
export const RatingQueryKeyFactory = {
	feature: 'ratings',
	user: (userId: RatingUserId) => key(userScope(userId), 'ratings'),
	lookup: (userId: RatingUserId, albumIds: string[], trackIds: string[], artistIds: string[]) =>
		[
			...RatingQueryKeyFactory.user(userId),
			'lookup',
			keyIds(albumIds),
			keyIds(trackIds),
			keyIds(artistIds)
		] as const,
	// Its own root, so a star click's sweep of the ratings leaves it alone.
	sharing: (userId: RatingUserId) => key(userScope(userId), 'rating-sharing')
};

export const WantedQueryKeyFactory = {
	feature: 'wanted',
	list: (userId: string | null | undefined) => key(userScope(userId), 'wanted', 'list')
};

// Keyed by user (the remote sources are the caller's own connections), then
// album, so one album's sources or all of a user's refresh together.
export const AlbumMatchKeyFactory = {
	user: (userId: UserId) => key(userScope(userId), 'album-match'),
	album: (userId: UserId, mbid: string) => [...AlbumMatchKeyFactory.user(userId), mbid] as const,
	local: (userId: UserId, mbid: string) =>
		[...AlbumMatchKeyFactory.album(userId, mbid), 'local'] as const,
	remote: (userId: UserId, source: RemoteSource, mbid: string, hints: RemoteMatchHints) =>
		[
			...AlbumMatchKeyFactory.album(userId, mbid),
			source,
			source === 'jellyfin' ? '' : (hints.title ?? ''),
			source === 'jellyfin' ? '' : (hints.artist ?? '')
		] as const
};

export const ConnectAppsQueryKeyFactory = {
	feature: 'connect-apps',
	settings: () => key(SHARED, 'connect-apps', 'settings'),
	// Whether the web player's tracks are converted: the same for everyone.
	conversion: () => key(SHARED, 'connect-apps', 'conversion'),
	appPasswords: (userId: string) => key(userScope(userId), 'connect-apps', 'app-passwords'),
	mine: (userId: string) => key(userScope(userId), 'connect-apps', 'mine'),
	// The caller's share links.
	shares: (userId: string) => key(userScope(userId), 'connect-apps', 'shares'),
	// The oversight roster is the same for every admin.
	adminAppPasswords: () => key(ADMIN, 'connect-apps', 'app-passwords'),
	// The apps that may sign in through the browser.
	appConnect: () => key(ADMIN, 'connect-apps', 'app-connect'),
	// What an app asks of the caller at /connect.
	appConnectRequest: (userId: string | null | undefined, request: object | null) =>
		key(userScope(userId), 'connect-apps', 'app-connect-request', request)
};

// The connection is the one admin setting. The candidates say which artists
// the caller already follows, so they are the caller's.
export const LidarrImportQueryKeyFactory = {
	feature: 'lidarr-import',
	config: () => key(ADMIN, 'lidarr-import', 'config'),
	candidates: (userId: string | null | undefined) =>
		key(userScope(userId), 'lidarr-import', 'candidates')
};

export const ProfileQueryKeyFactory = {
	profile: (userId: string) => key(userScope(userId), 'profile')
};

// Outbound notification settings, admin targets, and each person's own
// ntfy/Discord targets and event switches.
export const NotificationQueryKeyFactory = {
	feature: 'notifications',
	settings: (userId: UserId) => key(userScope(userId), 'notifications', 'settings'),
	adminTargets: () => key(ADMIN, 'notifications', 'admin-targets'),
	mine: (userId: UserId) => key(userScope(userId), 'notifications', 'mine')
};

export const ScrobblePreferencesQueryKeyFactory = {
	get: (userId: string | null | undefined) => key(userScope(userId), 'me', 'scrobble-preferences'),
	status: (userId: string | null | undefined) => key(userScope(userId), 'me', 'scrobble-status'),
	// The caller's admin-listed scrobble server roster.
	servers: (userId: string | null | undefined) => key(userScope(userId), 'me', 'scrobble-servers'),
	// The admin-configured scrobble server list, the same for every admin.
	adminServers: () => key(ADMIN, 'admin', 'scrobble-servers'),
	// The admin queue, the same for every admin.
	personalMixApprovals: () => key(ADMIN, 'me', 'scrobble-preferences', 'personal-mix-approvals')
};

// The admin queue of synced playlists asking for their requests, the same
// for every admin.
export const PlaylistSyncApprovalsQueryKeyFactory = {
	list: () => key(ADMIN, 'requests', 'playlist-sync-approvals')
};

// The caller's listening history imported from ListenBrainz.
export const ListeningHistoryQueryKeyFactory = {
	get: (userId: UserId) => key(userScope(userId), 'me', 'listening-history')
};

// A page's board as the caller sees it (their own layout, the house layout
// or the default), the house layout admins edit, and the admins'
// personalization mode.
export const LayoutQueryKeyFactory = {
	feature: 'layouts',
	me: (userId: UserId, page: string) => key(userScope(userId), 'layouts', page),
	// What the caller's board falls back to once their own is dropped.
	inherited: (userId: UserId, page: string) => key(userScope(userId), 'layouts', page, 'inherited'),
	shared: (page: string) => key(ADMIN, 'layouts', 'house', page),
	personalization: () => key(ADMIN, 'layouts', 'personalization'),
	statMetrics: (userId: UserId) => key(userScope(userId), 'layouts', 'stat-metrics')
};

// Reusable custom cards (personal and house), card-private per-user KV state,
// and the admins' code cards policy and usage summary.
export const CardQueryKeyFactory = {
	feature: 'cards',
	user: (userId: UserId) => key(userScope(userId), 'cards'),
	lists: (userId: UserId) => key(userScope(userId), 'cards', 'list'),
	list: (userId: UserId, scope: string) => key(userScope(userId), 'cards', 'list', scope),
	detail: (userId: UserId, cardId: string, hash: string) =>
		key(userScope(userId), 'cards', 'detail', cardId, hash),
	state: (userId: UserId, cardId: string) => key(userScope(userId), 'cards', 'state', cardId),
	reads: (userId: UserId) => key(userScope(userId), 'cards', 'read'),
	read: (userId: UserId, feed: string, params?: unknown) =>
		params === undefined
			? key(userScope(userId), 'cards', 'read', feed)
			: key(userScope(userId), 'cards', 'read', feed, params),
	pluginRoutes: (userId: UserId) => key(userScope(userId), 'cards', 'plugin-routes'),
	viewerFeeds: (userId: UserId) => key(userScope(userId), 'cards', 'feeds'),
	feedData: (userId: UserId, slug: string) => key(userScope(userId), 'cards', 'feed-data', slug),
	adminFeeds: () => key(ADMIN, 'cards', 'admin-feeds'),
	settings: () => key(ADMIN, 'cards', 'settings'),
	usage: () => key(ADMIN, 'cards', 'usage')
};

// Which Discover and sidebar sections the caller shows.
export const SectionPrefsQueryKeyFactory = {
	prefs: (userId: UserId) => key(userScope(userId), 'section-prefs')
};

// Under the auth feature, beside the other sign-in data.
export const SessionsQueryKeyFactory = {
	list: (userId: string | null | undefined) => key(userScope(userId), 'auth', 'sessions', 'list')
};

export const SourcePlaylistQueryKeyFactory = {
	user: (userId: UserId) => key(userScope(userId), 'source-playlists'),
	source: (userId: UserId, source: RemoteSource) =>
		[...SourcePlaylistQueryKeyFactory.user(userId), source] as const,
	list: (userId: UserId, source: RemoteSource, limit: number) =>
		[...SourcePlaylistQueryKeyFactory.source(userId, source), 'list', limit] as const,
	detail: (userId: UserId, source: RemoteSource, playlistId: string) =>
		[...SourcePlaylistQueryKeyFactory.source(userId, source), 'detail', playlistId] as const
};

export const SpotifyQueryKeyFactory = {
	playlists: (userId: UserId) => key(userScope(userId), 'spotify', 'playlists'),
	// The caller's own link and what it may read.
	link: (userId: UserId) => key(userScope(userId), 'spotify', 'link'),
	// The address follows the saved redirect origin, so a saved change reads it again.
	redirectUri: (userId: UserId, origin: string | null) =>
		key(userScope(userId), 'spotify', 'redirect-uri', origin)
};

export const ListenBrainzQueryKeyFactory = {
	// The caller's own ListenBrainz playlists, made and edited.
	playlists: (userId: UserId) => key(userScope(userId), 'listenbrainz', 'playlists')
};

// Service health is the server's, the same for everyone.
export const SystemQueryKeyFactory = {
	health: () => key(SHARED, 'system', 'health'),
	/** The database backups and every check made of one. */
	backups: () => key(ADMIN, 'system', 'backups'),
	restoreReport: (name: string) => key(ADMIN, 'system', 'backups', name, 'restore-report')
};

// What is wrong now, for the admin's Health page and header mark.
export const ProblemsQueryKeyFactory = {
	list: () => key(ADMIN, 'health', 'problems')
};

// The caller's year in review, counted in the time zone in its key.
export const YearReviewQueryKeyFactory = {
	feature: 'year',
	all: (userId: UserId) => key(userScope(userId), 'year'),
	years: (userId: UserId, zone: string) => key(userScope(userId), 'year', 'list', zone),
	year: (userId: UserId, year: number, zone: string) =>
		key(userScope(userId), 'year', 'review', year, zone)
};

// Sound Hub, 2D Sound Map, Listening Clock, Sound Tags and Similar Albums by Ear.
// Caller-scoped because library visibility, skip learning and listening clocks are per-user.
export const SoundQueryKeyFactory = {
	feature: 'sound',
	root: (userId: UserId) => key(userScope(userId), 'sound'),
	status: (userId: UserId) => key(userScope(userId), 'sound', 'status'),
	map: (userId: UserId, view: string) => key(userScope(userId), 'sound', 'map', view),
	mapAlbumTracks: (userId: UserId, albumId: string, view: string) =>
		key(userScope(userId), 'sound', 'map-album-tracks', albumId, view),
	tags: (userId: UserId, view: string, selected: readonly string[]) =>
		key(userScope(userId), 'sound', 'tags', view, [...selected].sort().join(',')),
	tagTracks: (userId: UserId, tags: readonly string[], view: string, limit?: number) =>
		key(userScope(userId), 'sound', 'tag-tracks', [...tags].sort().join(','), view, limit ?? 50),
	clockPrefix: (userId: UserId) => key(userScope(userId), 'sound', 'clock'),
	clock: (userId: UserId, tz?: string | null) => key(userScope(userId), 'sound', 'clock', tz ?? ''),
	clockDrift: (userId: UserId, tz?: string | null) =>
		key(userScope(userId), 'sound', 'clock-drift', tz ?? ''),
	similarAlbums: (userId: UserId, albumId: string, view: string) =>
		key(userScope(userId), 'sound', 'similar-albums', albumId, view)
};

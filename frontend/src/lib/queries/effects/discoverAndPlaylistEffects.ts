// Discover, weekly set, Later pile, stated artists, playlists, smart playlists,
// rotation, folders, Spotify sync, Jam, and sound analysis facts.
import { key, userScope } from '$lib/queries/keys';
import { AlbumQueryKeyFactory } from '$lib/features/album/queries/AlbumQueryKeyFactory';
import { ArtistQueryKeyFactory } from '$lib/features/artist/queries/ArtistQueryKeyFactory';
import { DiscoverQueryKeyFactory } from '$lib/features/discover/queries/DiscoverQueryKeyFactory';
import { PlaylistQueryKeyFactory } from '$lib/features/playlists/queries/PlaylistQueryKeyFactory';
import { SettingsQueryKeyFactory } from '$lib/features/settings/queries/SettingsQueryKeyFactory';
import {
	HomeQueryKeyFactory,
	JamQueryKeyFactory,
	PlaylistSyncApprovalsQueryKeyFactory,
	SectionPrefsQueryKeyFactory,
	SoundQueryKeyFactory,
	SourcePlaylistQueryKeyFactory,
	SpotifyQueryKeyFactory
} from '$lib/queries/featureKeys';
import { cardReads, type Sweep, type UserId } from './shared';

type SourcePlaylistSource = Parameters<typeof SourcePlaylistQueryKeyFactory.source>[1];

export const DISCOVER_AND_PLAYLIST_EFFECTS = {
	/** The caller's playlists, the weekly mix included. */
	playlistsChanged: (userId: UserId): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.root(userId) },
		...cardReads(userId, ['playlists.list'])
	],
	/** The caller's Jam and invites, read whole: for a page that may have missed a message. */
	jamChanged: (userId: UserId): Sweep[] => [{ key: JamQueryKeyFactory.mine(userId) }],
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
	/**
	 * The caller's Discover candidate pool or weekly set finished building:
	 * refresh their week (and dig-further under it), taste groups, and pick evidence.
	 */
	discoverPoolReady: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.week(userId) },
		{ key: DiscoverQueryKeyFactory.v3.taste(userId) },
		{ key: DiscoverQueryKeyFactory.v3.allPickEvidence(userId) }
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
	/** Sound analysis's switch or pause: status, integration flags, sections, Discover and Sound. */
	soundAnalysisChanged: (userId: UserId): Sweep[] => [
		{ key: SettingsQueryKeyFactory.soundAnalysisStatus(userId) },
		{ key: HomeQueryKeyFactory.integrationStatus(userId) },
		{ key: SectionPrefsQueryKeyFactory.prefs(userId) },
		{ key: DiscoverQueryKeyFactory.v3.root(userId) },
		{ key: SoundQueryKeyFactory.root(userId) }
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
	/** Every playlist detail for the caller, when one change spans several playlists. */
	playlistDetailsChanged: (userId: UserId): Sweep[] => [
		{ key: PlaylistQueryKeyFactory.details(userId) }
	],
	/** Discover, in every scope. */
	anyDiscoverChanged: (): Sweep[] => [{ everyScope: [DiscoverQueryKeyFactory.feature] }],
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

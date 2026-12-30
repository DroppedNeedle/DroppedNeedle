// Listening, history, and scrobbling facts composed by effects.ts.
import { key, userScope } from '$lib/queries/keys';
import { AlbumQueryKeyFactory } from '$lib/features/album/queries/AlbumQueryKeyFactory';
import { ArtistQueryKeyFactory } from '$lib/features/artist/queries/ArtistQueryKeyFactory';
import { DiscoverQueryKeyFactory } from '$lib/features/discover/queries/DiscoverQueryKeyFactory';
import { ConnectionsQueryKeyFactory } from '$lib/features/profile/queries/ConnectionsQueryKeyFactory';
import {
	HomeQueryKeyFactory,
	LayoutQueryKeyFactory,
	ListenBrainzQueryKeyFactory,
	ListeningHistoryQueryKeyFactory,
	ScrobblePreferencesQueryKeyFactory,
	SectionPrefsQueryKeyFactory,
	SoundQueryKeyFactory,
	SpotifyQueryKeyFactory,
	YearReviewQueryKeyFactory
} from '$lib/queries/featureKeys';
import type { Sweep, UserId } from './shared';

export const LISTENING_EFFECTS = {
	/** The caller's linked accounts. */
	connectionsChanged: (userId: UserId): Sweep[] => [
		{ key: ConnectionsQueryKeyFactory.list(userId) },
		{ key: ConnectionsQueryKeyFactory.sonos(userId) },
		{ key: SpotifyQueryKeyFactory.link(userId) },
		{ key: ListenBrainzQueryKeyFactory.playlists(userId) },
		{ key: ScrobblePreferencesQueryKeyFactory.status(userId) },
		// a ListenBrainz link decides whether Weekly Exploration can show on Home
		{ key: LayoutQueryKeyFactory.me(userId, 'home') }
	],
	/** Sonos settings changed: the caller's Sonos link status and active session. */
	sonosSettingsChanged: (userId: UserId): Sweep[] => [
		{ key: ConnectionsQueryKeyFactory.sonos(userId) }
	],
	/** The caller changed one of their admin-listed scrobble server links. */
	myScrobbleServersChanged: (userId: UserId): Sweep[] => [
		{ key: ScrobblePreferencesQueryKeyFactory.servers(userId) },
		{ key: ScrobblePreferencesQueryKeyFactory.get(userId) }
	],
	/** An admin changed the scrobble server list or one server. */
	scrobbleServersChanged: (): Sweep[] => [
		{ key: ScrobblePreferencesQueryKeyFactory.adminServers() },
		{ everyScope: ['me', 'scrobble-servers'] },
		{ everyScope: ['me', 'scrobble-preferences'] }
	],
	/**
	 * The caller forgot their history: everything Discover answered them and
	 * the home page, saved copies included, since they were built from it,
	 * where their imported listening history stands, and their year in
	 * review, whose new artists read that history.
	 */
	discoverHistoryForgotten: (userId: UserId): Sweep[] => [
		{ key: DiscoverQueryKeyFactory.v3.root(userId), dropSaved: true },
		{ key: HomeQueryKeyFactory.home(userId), dropSaved: true },
		{ key: ListeningHistoryQueryKeyFactory.get(userId) },
		{ key: YearReviewQueryKeyFactory.all(userId) },
		{ key: SoundQueryKeyFactory.clockPrefix(userId), dropSaved: true }
	],
	/**
	 * The caller uploaded or asked for a ListenBrainz export: where their
	 * history stands, and their year in review, whose new artists read it.
	 */
	listeningHistoryChanged: (userId: UserId): Sweep[] => [
		{ key: ListeningHistoryQueryKeyFactory.get(userId) },
		{ key: YearReviewQueryKeyFactory.all(userId) }
	],
	/**
	 * The caller toggled counting imported ListenBrainz listens in Your year:
	 * their year list, every year review, and their scrobble preferences.
	 */
	yearReviewListensChanged: (userId: UserId): Sweep[] => [
		{ key: YearReviewQueryKeyFactory.all(userId) },
		{ key: ScrobblePreferencesQueryKeyFactory.get(userId) }
	],
	/** The caller's Listening Clock timezone or scrobble preferences changed. */
	soundClockChanged: (userId: UserId): Sweep[] => [
		{ key: SoundQueryKeyFactory.clockPrefix(userId) }
	],
	/**
	 * Where recommendations come from changed (the ListenBrainz switch or the
	 * caller's primary source): the album and artist shelves and which
	 * sections can show.
	 */
	recommendationSourcesChanged: (userId: UserId): Sweep[] => [
		{ key: key(userScope(userId), AlbumQueryKeyFactory.feature, 'similar') },
		{ key: key(userScope(userId), ArtistQueryKeyFactory.feature) },
		{ key: SectionPrefsQueryKeyFactory.prefs(userId) },
		// the ListenBrainz reads switch decides which board widgets can show
		{ everyScope: [LayoutQueryKeyFactory.feature] }
	],
	/** Weekly Mix auto-requests waiting for an admin. */
	personalMixApprovalsChanged: (): Sweep[] => [
		{ key: ScrobblePreferencesQueryKeyFactory.personalMixApprovals() }
	]
};

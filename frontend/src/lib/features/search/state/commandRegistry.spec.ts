import { describe, expect, it } from 'vitest';
import {
	buildCommandEntries,
	detectMusicLink,
	filterCommands,
	getQuickJumps,
	type PlayerCommandState
} from './commandRegistry';

const IDLE_PLAYER: PlayerCommandState = {
	hasTrack: false,
	isPlaying: false,
	shuffleEnabled: false,
	canOpenDrawer: false
};

const ACTIVE_PLAYER: PlayerCommandState = {
	hasTrack: true,
	isPlaying: true,
	shuffleEnabled: true,
	canOpenDrawer: true
};

const RG_MBID = 'b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d';
const RELEASE_MBID = '11111111-2222-4333-8444-555555555555';
const ARTIST_MBID = 'a74b1b7f-71a5-4011-9441-d0b5e4122711';
const RECORDING_MBID = '99999999-8888-4777-8666-555555555555';

describe('detectMusicLink', () => {
	it('recognizes Spotify tracks, albums, artists, locale URLs, and playlists', () => {
		const trackUrl = 'https://open.spotify.com/track/3n3Ppam7vgaVa1iaRUc9Lp?si=abc';
		const track = detectMusicLink(trackUrl);
		expect(track).toMatchObject({
			source: 'spotify',
			kind: 'track',
			direct: false,
			href: `/search?q=${encodeURIComponent(trackUrl)}`
		});

		const intlAlbumUrl = 'https://open.spotify.com/intl-en/album/6dVIqQ8qmQ5GBnJ9shOYGE';
		expect(detectMusicLink(intlAlbumUrl)).toMatchObject({
			source: 'spotify',
			kind: 'album',
			direct: false,
			href: `/search?q=${encodeURIComponent(intlAlbumUrl)}`
		});

		const artistUrl = 'https://open.spotify.com/artist/4Z8W4fKeB5YxbusRsdQVPb';
		expect(detectMusicLink(artistUrl)).toMatchObject({
			source: 'spotify',
			kind: 'artist',
			direct: false,
			href: `/search?q=${encodeURIComponent(artistUrl)}`
		});

		const playlist = detectMusicLink('https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M');
		expect(playlist).toMatchObject({
			source: 'spotify',
			kind: 'playlist',
			direct: true,
			href: '/playlists/spotify'
		});
	});

	it('routes MusicBrainz release-group and artist directly, but sends release and recording to search', () => {
		const rg = detectMusicLink(`https://musicbrainz.org/release-group/${RG_MBID.toUpperCase()}`);
		expect(rg).toMatchObject({
			source: 'musicbrainz',
			kind: 'release-group',
			direct: true,
			href: `/album/${RG_MBID}`
		});

		const artist = detectMusicLink(`https://musicbrainz.org/artist/${ARTIST_MBID}`);
		expect(artist).toMatchObject({
			source: 'musicbrainz',
			kind: 'artist',
			direct: true,
			href: `/artist/${ARTIST_MBID}`
		});

		// /release/<uuid> MUST NOT navigate to /album/<release_uuid> because /albums/{id}/basic expects a release-group MBID.
		const release = detectMusicLink(`https://musicbrainz.org/release/${RELEASE_MBID}`);
		expect(release).toMatchObject({
			source: 'musicbrainz',
			kind: 'release',
			direct: false,
			href: `/search?q=${RELEASE_MBID}`
		});
		expect(release?.href).not.toContain(`/album/${RELEASE_MBID}`);

		const recording = detectMusicLink(`https://musicbrainz.org/recording/${RECORDING_MBID}`);
		expect(recording).toMatchObject({
			source: 'musicbrainz',
			kind: 'recording',
			direct: false,
			href: `/search?q=${RECORDING_MBID}`
		});

		// Malformed UUIDs are rejected cleanly.
		expect(detectMusicLink('https://musicbrainz.org/release-group/not-a-uuid')).toBeNull();
		expect(detectMusicLink('https://musicbrainz.org/artist/12345')).toBeNull();
	});

	it('recognizes ListenBrainz and YouTube links and rejects non-music or unsafe URLs', () => {
		const lbUrl = 'https://listenbrainz.org/user/alice/recommendations/';
		expect(detectMusicLink(lbUrl)).toMatchObject({
			source: 'listenbrainz',
			href: `/search?q=${encodeURIComponent(lbUrl)}`
		});
		expect(detectMusicLink('https://listenbrainz.org/')).toBeNull();

		const ytWatch = 'https://www.youtube.com/watch?v=dQw4w9WgXcQ';
		expect(detectMusicLink(ytWatch)).toMatchObject({
			source: 'youtube',
			kind: 'video',
			href: `/search?q=${encodeURIComponent(ytWatch)}`
		});

		const ytMusic = 'https://music.youtube.com/watch?v=abc123XYZ';
		expect(detectMusicLink(ytMusic)).toMatchObject({
			source: 'youtube',
			kind: 'video',
			href: `/search?q=${encodeURIComponent(ytMusic)}`
		});

		const ytShort = 'https://youtu.be/dQw4w9WgXcQ';
		expect(detectMusicLink(ytShort)).toMatchObject({
			source: 'youtube',
			kind: 'video',
			href: `/search?q=${encodeURIComponent(ytShort)}`
		});

		expect(detectMusicLink('https://www.youtube.com/watch')).toBeNull();
		expect(detectMusicLink('https://example.com/album/123')).toBeNull();
		expect(detectMusicLink('javascript:alert(1)')).toBeNull();
		expect(detectMusicLink('Radiohead OK Computer')).toBeNull();
	});
});

describe('buildCommandEntries role gating and player state', () => {
	it('hides admin Settings pages, Settings blocks, and admin routes from plain users', () => {
		const entries = buildCommandEntries({
			viewer: { isAdmin: false, isCurator: false, soundAnalysisEnabled: false },
			theme: 'dark',
			player: IDLE_PLAYER
		});

		expect(entries.some((e) => e.id.startsWith('settings-page:'))).toBe(false);
		expect(entries.some((e) => e.id.startsWith('settings-block:'))).toBe(false);
		expect(entries.some((e) => e.id === 'nav:settings')).toBe(false);
		expect(entries.some((e) => e.id === 'nav:library-management')).toBe(false);
		expect(entries.some((e) => e.id === 'nav:approvals')).toBe(false);
		expect(entries.some((e) => e.id === 'nav:review')).toBe(false);
		expect(entries.some((e) => e.id === 'nav:sound')).toBe(false);
		expect(entries.some((e) => e.id === 'mgmt:rules')).toBe(false);

		// Non-admins still see Profile sections/blocks, general nav, and theme actions.
		expect(entries.some((e) => e.id === 'profile-section:appearance')).toBe(true);
		expect(entries.some((e) => e.id === 'profile-block:my-listenbrainz')).toBe(true);
		expect(entries.some((e) => e.id === 'action:theme:midnight')).toBe(true);

		const quick = getQuickJumps(entries);
		expect(quick.some((e) => e.id === 'nav:settings')).toBe(false);
		expect(quick.some((e) => e.id === 'nav:library')).toBe(true);
	});

	it('exposes curator routes to curators while keeping Settings strictly admin-only', () => {
		const entries = buildCommandEntries({
			viewer: { isAdmin: false, isCurator: true, soundAnalysisEnabled: true },
			theme: 'light',
			player: IDLE_PLAYER
		});

		expect(entries.some((e) => e.id === 'nav:review')).toBe(true);
		expect(entries.some((e) => e.id === 'nav:recycle-bin')).toBe(true);
		expect(entries.some((e) => e.id === 'nav:sound')).toBe(true);
		expect(entries.some((e) => e.id.startsWith('settings-page:'))).toBe(false);
		expect(entries.some((e) => e.id.startsWith('settings-block:'))).toBe(false);
	});

	it('includes Settings pages, Settings blocks, and management tabs for admins', () => {
		const entries = buildCommandEntries({
			viewer: { isAdmin: true, isCurator: true, soundAnalysisEnabled: false },
			theme: 'midnight',
			player: ACTIVE_PLAYER
		});

		expect(entries.some((e) => e.id === 'settings-page:library')).toBe(true);
		expect(entries.some((e) => e.id === 'settings-block:slskd')).toBe(true);
		expect(entries.some((e) => e.id === 'mgmt:rules')).toBe(true);
		expect(entries.some((e) => e.id === 'nav:sound')).toBe(true);
		expect(entries.find((e) => e.id === 'action:theme:midnight')?.statusHint).toBe('Active');
	});

	it('hides playback and drawer actions while player is idle and shows them when active', () => {
		const idle = buildCommandEntries({
			viewer: { isAdmin: false, isCurator: false },
			theme: 'dark',
			player: IDLE_PLAYER
		});
		expect(idle.some((e) => e.actionId === 'player:toggle-play')).toBe(false);
		expect(idle.some((e) => e.actionId === 'player:toggle-shuffle')).toBe(false);
		expect(idle.some((e) => e.actionId === 'player:drawer-lyrics')).toBe(false);

		const active = buildCommandEntries({
			viewer: { isAdmin: false, isCurator: false },
			theme: 'dark',
			player: ACTIVE_PLAYER
		});
		expect(active.find((e) => e.actionId === 'player:toggle-play')?.label).toBe('Pause playback');
		expect(active.find((e) => e.actionId === 'player:toggle-shuffle')?.label).toBe(
			'Turn shuffle off'
		);
		expect(active.some((e) => e.actionId === 'player:drawer-queue')).toBe(true);
		expect(active.some((e) => e.actionId === 'player:drawer-lyrics')).toBe(true);
		expect(active.some((e) => e.actionId === 'player:drawer-eq')).toBe(true);
	});
});

describe('filterCommands', () => {
	const adminEntries = buildCommandEntries({
		viewer: { isAdmin: true, isCurator: true, soundAnalysisEnabled: true },
		theme: 'dark',
		player: ACTIVE_PLAYER
	});

	it('returns actions first when `>` mode has an empty filter', () => {
		const results = filterCommands(adminEntries, '>', { commandMode: true, limit: 10 });
		expect(results.length).toBeGreaterThan(0);
		expect(results[0].group).toBe('action');
	});

	it('matches `> theme`, `> rules`, `> lyrics`, and fuzzy/word-prefix queries accurately', () => {
		const themes = filterCommands(adminEntries, '> theme', { commandMode: true });
		expect(themes.filter((e) => e.group === 'action').map((e) => e.actionId)).toEqual(
			expect.arrayContaining(['theme:dark', 'theme:light', 'theme:midnight'])
		);
		expect(themes.some((e) => e.id === 'profile-block:theme')).toBe(true);

		const rules = filterCommands(adminEntries, '> rules', { commandMode: true });
		expect(rules[0].id).toBe('mgmt:rules');

		const lyrics = filterCommands(adminEntries, '> lyrics', { commandMode: true });
		expect(lyrics[0].actionId).toBe('player:drawer-lyrics');

		const slskd = filterCommands(adminEntries, 'slsk', { commandMode: true });
		expect(slskd[0].id).toBe('settings-block:slskd');

		// Subsequence fuzzy match ("plst" -> "Playlists").
		const fuzzy = filterCommands(adminEntries, 'plst', { commandMode: true });
		expect(fuzzy.some((e) => e.id === 'nav:playlists')).toBe(true);
	});
});

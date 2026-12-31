import '../../../../app.css';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { page } from 'vitest/browser';

// Keep album covers on their initial source: these specs have no image server.
vi.mock('$lib/media/lazyImage', () => ({
	lazyImage: () => ({ destroy() {} }),
	resetLazyImage: () => {},
	swapEagerImage: () => {}
}));

import { launchRadio } from '$lib/features/player/playback/launchRadio';
import type { QueueItem } from '$lib/features/player/playback/types';
import { deckFocus } from '$lib/features/player/state/deckFocus.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { apiError, fakeApi, type FakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { dragSeekBar, expectSeekNear, playSeekableTrack, seekBar } from '$lib/test/seekBar';
import Player from './Player.svelte';

describe("the player bar's seek bar", () => {
	beforeEach(() => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
			'GET /api/v3/me/section-prefs': { pages: {} }
		});
	});

	afterEach(() => {
		deckFocus.set(false);
		playerStore.stop();
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it('keeps the YouTube player mounted through a Listening Room visit, seeks on a phone, and plays the next YouTube track', async () => {
		const seekTo = vi.fn();
		const videoIds: string[] = [];
		const iframes: HTMLIFrameElement[] = [];
		let length = 0;
		vi.stubGlobal('YT', {
			Player: class {
				private iframe: HTMLIFrameElement | null = null;
				constructor(
					target: string | HTMLElement,
					{ videoId, events }: ConstructorParameters<typeof window.YT.Player>[1]
				) {
					if (videoId) videoIds.push(videoId);
					const el = typeof target === 'string' ? document.getElementById(target) : target;
					if (el) {
						const iframe = document.createElement('iframe');
						for (const attr of el.attributes) iframe.setAttribute(attr.name, attr.value);
						el.replaceWith(iframe);
						this.iframe = iframe;
						iframes.push(iframe);
					}
					this.playVideo = () => events?.onStateChange?.({ data: 1 });
					queueMicrotask(() => events?.onReady?.({ target: this }));
				}
				playVideo: () => void;
				pauseVideo = vi.fn();
				setVolume = vi.fn();
				seekTo = seekTo;
				getPlayerState = () => 1;
				getCurrentTime = () => 0;
				getDuration = () => length;
				destroy = vi.fn(() => {
					this.iframe?.remove();
				});
			}
		});
		const prevWidth = window.innerWidth;
		const prevHeight = window.innerHeight;
		await page.viewport(390, 844);
		try {
			await renderWithQuery(Player, {});
			const video: QueueItem = {
				trackSourceId: 'video',
				trackName: 'Track',
				artistName: 'Artist',
				trackNumber: 1,
				albumId: 'album',
				albumName: 'Album',
				coverUrl: null,
				sourceType: 'youtube'
			};
			playerStore.playQueue([video, { ...video, trackSourceId: 'next' }]);
			const mount = page.getByTestId('youtube-player-mount');
			await expect.element(mount).toBeVisible();
			await expect.poll(() => playerStore.isPlaying).toBe(true);
			await expect.element(page.getByRole('button', { name: 'Open Now Playing' })).toBeVisible();
			const original = mount.element();
			deckFocus.set(true);
			await expect
				.element(page.getByRole('button', { name: 'Open Now Playing' }))
				.not.toBeInTheDocument();
			expect(original.isConnected).toBe(true);
			expect(playerStore.isPlaying).toBe(true);
			deckFocus.set(false);
			await page.getByRole('button', { name: 'Open Now Playing' }).click();
			await expect.element(page.getByRole('dialog')).toBeVisible();
			await expect.element(mount).toBeVisible();
			expect(mount.element()).toBe(original);
			expect(original.isConnected).toBe(true);
			await expect
				.poll(() => {
					const ytRect = page.getByTestId('youtube-player').element().getBoundingClientRect();
					const panelEl = document.querySelector<HTMLElement>('.dn-mobile-sheet__panel');
					const tabsEl = document.querySelector<HTMLElement>('.dn-mobile-sheet__tabs');
					if (!panelEl || !tabsEl) return false;
					const panelRect = panelEl.getBoundingClientRect();
					const tabsRect = tabsEl.getBoundingClientRect();
					return (
						ytRect.width >= 200 &&
						ytRect.height >= 200 &&
						panelRect.bottom <= ytRect.top &&
						ytRect.bottom <= tabsRect.top
					);
				})
				.toBe(true);
			const slider = page.getByRole('slider', { name: 'Seek' });
			await expect.element(slider).toBeDisabled();
			length = 200;
			await expect.element(slider).toBeEnabled();
			await dragSeekBar(await seekBar(), 0.75);
			expect(seekTo).toHaveBeenCalledTimes(1);
			expect(Math.abs(seekTo.mock.calls[0][0] - 150)).toBeLessThan(15);
			expect(mount.element()).toBe(original);
			playerStore.nextTrack();
			await expect.poll(() => videoIds).toEqual(['video', 'next']);
			await expect.poll(() => playerStore.isPlaying).toBe(true);
			expect(mount.element()).toBe(original);
			expect(original.isConnected).toBe(true);
			expect(iframes[0]?.isConnected).toBe(false);
			expect(iframes[1]?.parentElement).toBe(original);
			expect(iframes[1]?.isConnected).toBe(true);
		} finally {
			await page.viewport(prevWidth, prevHeight);
		}
	});

	it('seeks to where a drag lets go', async () => {
		await playSeekableTrack();
		await renderWithQuery(Player, {});
		await dragSeekBar(await seekBar(), 0.75);
		await expectSeekNear(150);
	});

	it('opens YouTube links with encodeURIComponent and noopener,noreferrer', async () => {
		const open = vi.spyOn(window, 'open').mockReturnValue(null);
		vi.stubGlobal('YT', {
			Player: class {
				constructor(
					_target: string | HTMLElement,
					{ events }: ConstructorParameters<typeof window.YT.Player>[1]
				) {
					queueMicrotask(() => events?.onReady?.({ target: this }));
				}
				playVideo = vi.fn();
				pauseVideo = vi.fn();
				setVolume = vi.fn();
				seekTo = vi.fn();
				getPlayerState = () => 1;
				getCurrentTime = () => 0;
				getDuration = () => 100;
				destroy = vi.fn();
			}
		});
		await page.viewport(1280, 800);
		await renderWithQuery(Player, {});
		playerStore.playQueue([
			{
				trackSourceId: 'abc&list=1',
				trackName: 'Track',
				artistName: 'Artist',
				trackNumber: 1,
				albumId: 'album',
				albumName: 'Album',
				coverUrl: null,
				sourceType: 'youtube'
			}
		]);
		await page.getByRole('button', { name: 'Open in YouTube' }).click();
		expect(open).toHaveBeenCalledWith(
			'https://www.youtube.com/watch?v=abc%26list%3D1',
			'_blank',
			'noopener,noreferrer'
		);
	});
});

describe("the player bar's Repeat", () => {
	beforeEach(async () => {
		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Ada',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'Ada'
			})
		);
		await playSeekableTrack();
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
			'GET /api/v3/me/section-prefs': { pages: {} },
			'GET /api/v3/library/tracks': { total: 0, next: null, items: [] },
			'GET /api/v3/library/tracks/{id}': apiError(404, 'NOT_FOUND'),
			'PUT /api/v3/me/play-queue': { changed_at: 1 },
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
		});
	});

	afterEach(() => {
		playerStore.stop();
		for (let i = 0; i < 3 && playerStore.repeatMode !== 'off'; i++) playerStore.cycleRepeat();
		authStore.clear();
		vi.restoreAllMocks();
	});

	it('cycles off, the queue and this track', async () => {
		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Repeat: off' }).click();
		await expect
			.element(page.getByRole('button', { name: 'Repeat: queue' }))
			.toHaveAttribute('aria-pressed', 'true');
		await page.getByRole('button', { name: 'Repeat: queue' }).click();
		await page.getByRole('button', { name: 'Repeat: this track' }).click();
		await expect
			.element(page.getByRole('button', { name: 'Repeat: off' }))
			.toHaveAttribute('aria-pressed', 'false');

		// A queue that is not theirs has its own line and no modes. Played elsewhere, its song
		// can't be chosen here, and the locked buttons say why.
		const why = 'Press Play to bring it here';
		const keeper = {
			name: 'Shared',
			Panel: () => ({}),
			line: 'Shared',
			count: 3,
			upcoming: null,
			locked: why,
			playLocked: 'Harvey paused',
			takesNext: true,
			passes: () => 0,
			elsewhere: true,
			play: () => true,
			add: () => {},
			resume: () => true,
			close: () => false
		};
		const shared = playerStore.share(keeper);
		onTestFinished(() => shared.letGo('left'));
		shared.show([playerStore.currentQueueItem!], 0, 5);
		await expect.element(page.getByText('Shared', { exact: true })).toBeVisible();
		for (const name of [/^Repeat/, /shuffle/, /^Skip by rating/]) {
			expect(page.getByRole('button', { name }).query()).toBeNull();
		}
		const next = page.getByRole('button', { name: 'Next' });
		await expect.element(next).toBeDisabled();
		await expect.element(next).toHaveAccessibleDescription(why);
		const play = page.getByRole('button', { name: 'Play', exact: true });
		await expect.element(play).toBeDisabled();
		await expect.element(play).toHaveAccessibleDescription('Harvey paused');
		await expect.element(page.getByRole('slider', { name: 'Seek' })).toBeDisabled();
		await expect.element(page.getByLabelText('3 waiting')).toBeVisible();
	});
});

describe('a station in the player bar', () => {
	const GROUP = '11111111-2222-4333-8444-555555555555';
	const owned = (n: number) => ({
		track_name: `Song ${n}`,
		artist_name: 'Julie Christmas',
		artist_mbid: '',
		in_library: true,
		local_file_id: `t${n}`,
		file_format: 'mp3',
		duration_s: 200,
		reason: {
			kind: 'sounds_like' as const,
			line: 'Sounds close to Supernatural',
			seed_name: 'Supernatural',
			seed_track_id: 'seed',
			closeness: 'close' as const
		}
	});
	let api: FakeApi;

	beforeEach(async () => {
		await playSeekableTrack();
		api = fakeApi({
			'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
			'GET /api/v3/me/section-prefs': { pages: {} },
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/tracks': { total: 0, next: null, items: [] },
			'GET /api/v3/library/tracks/{id}': apiError(404, 'NOT_FOUND'),
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} },
			'POST /api/v3/discover/radio/plan': { title: 'Radio', tracks: [owned(1), owned(2)] },
			'POST /api/v3/requests/albums': {
				success: true,
				status: 'queued',
				message: 'Requested',
				musicbrainz_id: GROUP
			}
		});
		expect(await launchRadio({ seed_type: 'track', seed_id: 'seed' }, false)).toBe(true);
		await expect.poll(() => playerStore.playbackState).toBe('playing');
	});

	afterEach(() => {
		playerStore.stop();
		authStore.clear();
		vi.restoreAllMocks();
	});

	it('greys Repeat while the station plays', async () => {
		await renderWithQuery(Player, {});
		await expect.element(page.getByRole('button', { name: 'Repeat: off' })).toBeDisabled();
	});

	it('says why the track is on and steers by it', async () => {
		await renderWithQuery(Player, {});
		await expect.element(page.getByText('Sounds close to Supernatural')).toBeVisible();
		await expect.element(page.getByText('Found by sound')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Keep' })).not.toBeInTheDocument();

		await page.getByRole('button', { name: 'More like this' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/discover/radio/plan').length)
			.toBeGreaterThan(1);
		expect(api.calls('POST /api/v3/discover/radio/plan').at(-1)?.body).toMatchObject({
			seed_type: 'track',
			seed_id: 'seed',
			more_like: ['t1']
		});
	});

	it('skips a track said Not this to and keeps it off the station', async () => {
		const next = vi.spyOn(playerStore, 'nextTrack');
		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Not this' }).click();
		expect(next).toHaveBeenCalled();
		await expect
			.poll(() => api.calls('POST /api/v3/discover/radio/plan').length)
			.toBeGreaterThan(1);
		expect(api.calls('POST /api/v3/discover/radio/plan').at(-1)?.body).toMatchObject({
			not_this: ['t1']
		});
	});

	it('keeps an unowned track by asking for its album, from the radio', async () => {
		const unowned: QueueItem = {
			trackSourceId: 'vid',
			trackName: 'Hudsonville, MI 1956',
			artistName: 'La Dispute',
			trackNumber: 0,
			albumId: GROUP,
			albumName: 'Wildlife',
			coverUrl: null,
			sourceType: 'youtube',
			queueOrigin: 'context',
			playlistTrackId: 'radio:la dispute|hudsonville, mi 1956'
		};
		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Ada',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'Ada'
			})
		);
		vi.spyOn(playerStore, 'currentQueueItem', 'get').mockReturnValue(unowned);
		await renderWithQuery(Player, {});

		await page.getByRole('button', { name: 'Keep' }).click();
		await expect.element(page.getByRole('button', { name: 'Requested' })).toBeDisabled();
		await expect.poll(() => api.calls('POST /api/v3/requests/albums').length).toBe(1);
		expect(api.calls('POST /api/v3/requests/albums')[0].body).toMatchObject({
			musicbrainz_id: GROUP,
			album: 'Wildlife',
			made_from: 'radio'
		});
	});

	it('keeps an unowned song with no known album by asking for the song', async () => {
		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Ada',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'Ada'
			})
		);
		api.use({ 'POST /api/v3/requests/tracks': { status: 'queued' } });
		const song: QueueItem = {
			trackSourceId: 'vid',
			trackName: 'King Park',
			artistName: 'La Dispute',
			trackNumber: 0,
			albumId: '',
			albumName: '',
			coverUrl: null,
			sourceType: 'youtube',
			recordingIds: { youtube: '22222222-3333-4444-8555-666666666666' },
			queueOrigin: 'context',
			playlistTrackId: 'radio:la dispute|king park'
		};
		vi.spyOn(playerStore, 'currentQueueItem', 'get').mockReturnValue(song);
		await renderWithQuery(Player, {});

		await page.getByRole('button', { name: 'Keep' }).click();
		await expect.element(page.getByRole('button', { name: 'Requested' })).toBeDisabled();
		await expect.poll(() => api.calls('POST /api/v3/requests/tracks').length).toBe(1);
		expect(api.calls('POST /api/v3/requests/tracks')[0].body).toMatchObject({
			recording_mbid: '22222222-3333-4444-8555-666666666666',
			track_title: 'King Park'
		});
		// The song request route has no field for where it came from.
		expect(api.calls('POST /api/v3/requests/tracks')[0].body).not.toHaveProperty('made_from');
	});

	it('shows nothing of the station for a track queued beside it', async () => {
		const queued: QueueItem = {
			trackSourceId: 't9',
			trackName: 'Queued by hand',
			artistName: 'Someone',
			trackNumber: 1,
			albumId: 'album',
			albumName: 'Album',
			coverUrl: null,
			sourceType: 'local',
			reason: {
				kind: 'sounds_like',
				line: 'Sounds close to Supernatural',
				seed_name: 'Supernatural',
				seed_track_id: 'seed'
			}
		};
		vi.spyOn(playerStore, 'currentQueueItem', 'get').mockReturnValue(queued);
		await renderWithQuery(Player, {});
		await expect.element(page.getByRole('button', { name: 'Close player' })).toBeVisible();
		await expect.element(page.getByText('Sounds close to Supernatural')).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'More like this' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Not this' })).not.toBeInTheDocument();
	});

	it('perches the station tab on the top-left edge without changing the 88px bar height or clipping track marks', async () => {
		const prevWidth = window.innerWidth;
		const prevHeight = window.innerHeight;
		await page.viewport(1280, 800);
		try {
			await renderWithQuery(Player, {});
			await expect.element(page.getByText('Found by sound')).toBeVisible();
			const heart = page.getByRole('button', { name: 'Add to favourites' }).first();
			const stars = page.getByRole('group', { name: /Song 1/i });
			await expect.element(heart).toBeVisible();
			await expect.element(stars).toBeVisible();

			const barEl = document.querySelector<HTMLElement>('.dn-player');
			const stationEl = document.querySelector<HTMLElement>('.dn-player__station');
			const tabsEl = document.querySelector<HTMLElement>('.dn-player__tabs');
			expect(barEl).not.toBeNull();
			expect(stationEl).not.toBeNull();
			expect(tabsEl).not.toBeNull();

			for (const width of [1280, 1024, 768]) {
				await page.viewport(width, 800);
				await expect
					.poll(() => {
						const bar = barEl!.getBoundingClientRect();
						const station = stationEl!.getBoundingClientRect();
						const tabs = tabsEl!.getBoundingClientRect();
						const heartRect = heart.element().getBoundingClientRect();
						const starsOk =
							width < 1280 ||
							(stars.element().getBoundingClientRect().top >= bar.top &&
								stars.element().getBoundingClientRect().bottom <= bar.bottom);
						return (
							Math.round(bar.height) === 88 &&
							station.bottom <= bar.top + 1 &&
							station.right < tabs.left &&
							heartRect.top >= bar.top &&
							heartRect.bottom <= bar.bottom &&
							starsOk
						);
					})
					.toBe(true);
			}
		} finally {
			await page.viewport(prevWidth, prevHeight);
		}
	});
});

describe('local album artwork in the player bar', () => {
	const LOCAL_ALBUM_ID = '0b6f5f7e-3f4c-4d3a-9d2e-6a1c8e5b7d10';
	const RG_MBID = '8a7b6c5d-1234-4abc-9def-0123456789ab';

	beforeEach(async () => {
		await playSeekableTrack();
		fakeApi({
			'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
			'GET /api/v3/me/section-prefs': { pages: {} },
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/tracks': { total: 0, next: null, items: [] },
			'GET /api/v3/library/tracks/{id}': apiError(404, 'NOT_FOUND'),
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
		});
	});

	afterEach(() => {
		playerStore.stop();
		vi.restoreAllMocks();
	});

	it('uses coverUrl for a local track with a UUID albumId and draws only the placeholder when art is missing', async () => {
		const cases: [string, string | null][] = [
			['Own Art', `/api/v3/library/albums/${LOCAL_ALBUM_ID}/artwork?size=250`],
			['Linked Art', `/api/v3/covers/release-group/${RG_MBID}?size=250`],
			['Missing Art', null]
		];

		for (const [albumName, coverUrl] of cases) {
			playerStore.playQueue([
				{
					trackSourceId: 't-local',
					trackName: 'Local Song',
					artistName: 'Local Artist',
					trackNumber: 1,
					albumId: LOCAL_ALBUM_ID,
					albumName,
					coverUrl,
					sourceType: 'local',
					format: 'mp3',
					duration: 200,
					availableSources: ['local'],
					sourceIds: { local: 't-local' }
				}
			]);
			await expect.poll(() => playerStore.nowPlaying?.albumName).toBe(albumName);

			const view = await renderWithQuery(Player, {});
			const image = page.getByRole('img', { name: albumName });
			if (coverUrl) {
				await expect.element(image).toHaveAttribute('data-src', coverUrl);
			} else {
				await expect.element(page.getByTestId('cover-placeholder')).toBeInTheDocument();
				await expect.element(image).not.toBeInTheDocument();
			}
			view.unmount();
		}
	});
});

describe('the player bar opens the Listening Room', () => {
	const statusKey = HomeQueryKeyFactory.integrationStatus('user-1');
	const routes = (localFilesShown: boolean) => ({
		'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
		'GET /api/v3/me/section-prefs': {
			pages: {
				sidebar: [
					{
						key: 'localfiles',
						title: 'Local Files',
						description: '',
						available: true,
						enabled: localFilesShown,
						turned_off: false,
						zone: 'Services'
					}
				]
			}
		},
		'GET /api/v3/library/tracks': { total: 0, next: null, items: [] },
		'GET /api/v3/library/tracks/{id}': apiError(404, 'NOT_FOUND'),
		'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
	});

	beforeEach(async () => {
		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Ada',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'Ada'
			})
		);
		// after playSeekableTrack, which clears the app's query cache
		await playSeekableTrack();
		await setQueryDataWithPersister(statusKey, {
			download_client: false,
			jellyfin: false,
			lastfm: false,
			library: true,
			listenbrainz: false,
			localfiles: true,
			navidrome: false,
			plex: false,
			youtube: false,
			youtube_api: false
		});
	});

	afterEach(() => {
		playerStore.stop();
		queryClient.removeQueries({ queryKey: statusKey });
		authStore.clear();
		vi.restoreAllMocks();
	});

	it('from the cover and the track title while Local Files is in the navigation', async () => {
		fakeApi(routes(true));
		await renderWithQuery(Player, {});
		await expect
			.element(page.getByRole('link', { name: 'Open the Listening Room', exact: true }))
			.toHaveAttribute('href', '/library/local');
		const title = page.getByRole('link', { name: 'Track', exact: true });
		await expect.element(title).toHaveAttribute('href', '/library/local');
		await expect.element(title).toHaveAttribute('title', 'Open the Listening Room');
	});

	it('not while Local Files is hidden', async () => {
		fakeApi(routes(false));
		await renderWithQuery(Player, {});
		await expect.element(page.getByText('Track', { exact: true })).toBeVisible();
		const toRoom = () =>
			page
				.getByRole('link')
				.elements()
				.filter(
					(a) =>
						new URL(a.getAttribute('href') ?? '', location.origin).pathname === '/library/local'
				);
		await expect.poll(() => toRoom().length).toBe(0);
	});
});

const LONG_GENRE = 'Experimental Post-Industrial Ambient Shoegaze';

async function serveLongGenreTrack() {
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
	await playSeekableTrack();
	fakeApi({
		'GET /api/v3/library/tracks/{id}/loudness': {},
		'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
		'GET /api/v3/me/section-prefs': { pages: {} },
		'GET /api/v3/me/scrobble-preferences': {
			scrobble_to_lastfm: true,
			scrobble_to_listenbrainz: false,
			scrobble_to_servers: false
		},
		'GET /api/v3/library/tracks': { total: 0, next: null, items: [] },
		'GET /api/v3/library/tracks/{id}': {
			id: 't1',
			title: 'Concrete',
			album_id: 'album-1',
			album_title: 'I Disagree (more)',
			artist_id: 'artist-1',
			artist_name: 'Poppy',
			album_artist_id: 'artist-1',
			album_artist_name: 'Poppy',
			row_revision: 1,
			disc_number: 1,
			track_number: 1,
			year: 2020,
			genre: LONG_GENRE,
			duration_seconds: 200,
			format: 'flac',
			bit_rate: null,
			sample_rate: 44100,
			bit_depth: 16,
			channels: 2,
			file_size_bytes: 1024,
			date_added: 1,
			cover_available: true,
			art_missing: false,
			favorite: false,
			place: 'yours'
		},
		'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} },
		'PUT /api/v3/me/play-queue': { changed_at: 1 }
	});
}

describe("the desktop player bar's genre chip", () => {
	beforeEach(async () => {
		await serveLongGenreTrack();
	});

	afterEach(() => {
		playerStore.stop();
		authStore.clear();
		vi.restoreAllMocks();
	});

	it('hides below 1024px and truncates only the genre pill without crushing Track 1 of 1', async () => {
		const prevWidth = window.innerWidth;
		const prevHeight = window.innerHeight;
		try {
			await page.viewport(768, 800);
			await renderWithQuery(Player, {});
			const hiddenLink = page.getByRole('link', { name: LONG_GENRE, includeHidden: true });
			await expect.element(hiddenLink).toBeInTheDocument();
			await expect.element(hiddenLink).not.toBeVisible();

			for (const width of [1024, 1280]) {
				await page.viewport(width, 800);
				const link = page.getByRole('link', { name: LONG_GENRE });
				const queue = page.getByText('Track 1 of 1', { exact: true });
				await expect.element(link).toBeVisible();
				await expect.element(queue).toBeVisible();
				await expect
					.poll(() => {
						const queueEl = queue.element();
						const queueRect = queueEl.getBoundingClientRect();
						const linkRect = link.element().getBoundingClientRect();
						return (
							queueEl.scrollWidth <= queueEl.clientWidth + 1 && linkRect.right <= queueRect.left + 1
						);
					})
					.toBe(true);
			}
		} finally {
			await page.viewport(prevWidth, prevHeight);
		}
	});
});

describe("the desktop player bar's metadata row with a tracking scrobble", () => {
	function queueItems(count: number) {
		return Array.from({ length: count }, (_, index) => ({
			trackSourceId: `t${index + 1}`,
			trackName: index === 0 ? 'Concrete' : `Track ${index + 1}`,
			artistName: 'Poppy',
			trackNumber: index + 1,
			albumId: 'album-1',
			albumName: 'I Disagree (more)',
			coverUrl: null,
			sourceType: 'local' as const,
			format: 'flac',
			duration: 200,
			availableSources: ['local' as const],
			sourceIds: { local: `t${index + 1}` }
		}));
	}

	function metaRowParts(queueEl: Element): { meta: HTMLElement; marks: HTMLElement } | null {
		const meta = queueEl.parentElement;
		const marks = queueEl.nextElementSibling;
		if (!(meta instanceof HTMLElement) || !(marks instanceof HTMLElement)) return null;
		return { meta, marks };
	}

	function metaRowClear(
		queueEl: Element,
		options: { truncated?: boolean; genre?: Element | null } = {}
	): boolean {
		const parts = metaRowParts(queueEl);
		if (!parts) return false;
		const { meta, marks } = parts;
		const queueRect = queueEl.getBoundingClientRect();
		const metaRect = meta.getBoundingClientRect();
		if (queueRect.width <= 0) return false;
		if (queueRect.right > metaRect.right + 1 || queueRect.left < metaRect.left - 1) return false;
		if (options.truncated === true && queueEl.scrollWidth <= queueEl.clientWidth + 1) return false;
		if (options.truncated === false && queueEl.scrollWidth > queueEl.clientWidth + 1) return false;
		if (marks.scrollWidth > marks.clientWidth + 1) return false;
		const children = Array.from(marks.children).filter(
			(el): el is HTMLElement =>
				el instanceof HTMLElement &&
				el.getBoundingClientRect().width > 0 &&
				getComputedStyle(el).display !== 'none'
		);
		if (!children.every((el) => el.getBoundingClientRect().right <= queueRect.left + 1)) {
			return false;
		}
		if (options.genre) {
			const link = options.genre;
			const wrapper = link.parentElement;
			const visible =
				!!wrapper &&
				getComputedStyle(wrapper).display !== 'none' &&
				link.getBoundingClientRect().width > 0;
			if (visible) {
				const linkRect = link.getBoundingClientRect();
				if (linkRect.width < 48) return false;
				if (wrapper && linkRect.right > wrapper.getBoundingClientRect().right + 1) return false;
			}
		}
		return true;
	}

	function iconClass(root: Element): string {
		return root.getElementsByTagName('svg')[0]?.getAttribute('class') ?? '';
	}

	beforeEach(async () => {
		await serveLongGenreTrack();
		await scrobbleManager.refreshSettings();
		playerStore.playQueue(queueItems(14));
		await expect.poll(() => playerStore.playbackState).toBe('playing');
		await expect.poll(() => scrobbleManager.status).toBe('tracking');
	});

	afterEach(() => {
		playerStore.stop();
		scrobbleManager.reset();
		authStore.clear();
		queryClient.clear();
		vi.restoreAllMocks();
	});

	it('keeps the tracking chip, genre and track count clear at every width', async () => {
		const prevWidth = window.innerWidth;
		const prevHeight = window.innerHeight;
		try {
			await page.viewport(1280, 800);
			await renderWithQuery(Player, {});
			const tracking = page.getByTitle('Tracking');
			const queue = page.getByText('Track 1 of 14', { exact: true });
			const genre = page.getByRole('link', { name: LONG_GENRE, includeHidden: true });
			const label = tracking.getByText('Tracking', { exact: true });
			await expect.element(tracking).toBeVisible();
			await expect.element(queue).toBeVisible();
			expect(iconClass(tracking.element())).toContain('lucide-clock');

			for (const width of [
				768, 800, 900, 1024, 1100, 1200, 1280, 1366, 1440, 1536, 1600, 1720, 1920
			]) {
				await page.viewport(width, 800);
				await expect.element(tracking).toBeVisible();
				await expect.element(queue).toBeVisible();
				await expect
					.poll(() => metaRowClear(queue.element(), { genre: genre.element() }))
					.toBe(true);
			}

			await page.viewport(1024, 800);
			await expect.element(genre).not.toBeVisible();
			await page.viewport(1600, 800);
			await expect.element(genre).toBeVisible();
			await expect
				.poll(() => genre.element().getBoundingClientRect().width)
				.toBeGreaterThanOrEqual(48);

			// The scrobble chip keeps its icon at every width and shows its word
			// only when the row has room for it; the word stays in the DOM as
			// visually hidden text when tight.
			await expect.poll(() => tracking.element().getBoundingClientRect().width).toBeLessThan(40);
			await expect.element(label).toBeInTheDocument();
			expect(getComputedStyle(label.element()).display).not.toBe('none');
			expect(getComputedStyle(label.element()).position).toBe('absolute');
			await expect.poll(() => label.element().getBoundingClientRect().width).toBeLessThanOrEqual(1);
			await page.viewport(1920, 800);
			await expect.poll(() => tracking.element().getBoundingClientRect().width).toBeGreaterThan(60);
			await expect.poll(() => label.element().getBoundingClientRect().width).toBeGreaterThan(1);
		} finally {
			await page.viewport(prevWidth, prevHeight);
		}
	});

	it.each(['scrobbled', 'error'] as const)(
		'keeps the longer %s label clear and hides its word only when tight',
		async (status) => {
			const labelText = status === 'scrobbled' ? 'Scrobbled' : 'Scrobble failed';
			const icon = status === 'scrobbled' ? 'lucide-check' : 'lucide-circle-x';
			vi.spyOn(scrobbleManager, 'status', 'get').mockReturnValue(status);
			vi.spyOn(scrobbleManager, 'tooltip', 'get').mockReturnValue(labelText);
			const prevWidth = window.innerWidth;
			const prevHeight = window.innerHeight;
			try {
				await page.viewport(1280, 800);
				await renderWithQuery(Player, {});
				const queue = page.getByText('Track 1 of 14', { exact: true });
				const chip = page.getByText(labelText, { exact: true });
				const wrapper = page.getByTitle(labelText);
				await expect.element(queue).toBeVisible();
				await expect.element(wrapper).toBeVisible();
				expect(iconClass(wrapper.element())).toContain(icon);
				for (const width of [1280, 1720, 1920]) {
					await page.viewport(width, 800);
					await expect.element(queue).toBeVisible();
					await expect.poll(() => metaRowClear(queue.element(), { truncated: false })).toBe(true);
				}
				await page.viewport(1280, 800);
				await expect.element(chip).toBeInTheDocument();
				expect(getComputedStyle(chip.element()).display).not.toBe('none');
				expect(getComputedStyle(chip.element()).position).toBe('absolute');
				await expect
					.poll(() => chip.element().getBoundingClientRect().width)
					.toBeLessThanOrEqual(1);
				await page.viewport(1920, 800);
				await expect.element(chip).toBeVisible();
				await expect.poll(() => chip.element().getBoundingClientRect().width).toBeGreaterThan(1);
			} finally {
				await page.viewport(prevWidth, prevHeight);
			}
		}
	);

	it('keeps a long queue count clear by truncating the queue and hiding the genre', async () => {
		const prevWidth = window.innerWidth;
		const prevHeight = window.innerHeight;
		try {
			await page.viewport(1280, 800);
			await renderWithQuery(Player, {});
			playerStore.playQueue(queueItems(10000));
			playerStore.jumpToTrack(9999);
			const queue = page.getByText('Track 10000 of 10000', { exact: true });
			const tracking = page.getByTitle('Tracking');
			const genre = page.getByRole('link', { name: LONG_GENRE, includeHidden: true });
			await expect.element(queue).toBeVisible();
			await expect.element(tracking).toBeVisible();
			await expect.element(genre).not.toBeVisible();
			expect(queue.element().getAttribute('title')).toBe('Track 10000 of 10000');
			await expect.poll(() => metaRowClear(queue.element(), { truncated: true })).toBe(true);
		} finally {
			await page.viewport(prevWidth, prevHeight);
		}
	});

	it('hides a crushed genre without the scrobble chip', async () => {
		scrobbleManager.reset();
		const prevWidth = window.innerWidth;
		const prevHeight = window.innerHeight;
		try {
			await page.viewport(1024, 800);
			await renderWithQuery(Player, {});
			playerStore.playQueue(queueItems(100));
			playerStore.jumpToTrack(99);
			const queue = page.getByText('Track 100 of 100', { exact: true });
			const genre = page.getByRole('link', { name: LONG_GENRE, includeHidden: true });
			await expect.element(queue).toBeVisible();
			await expect.element(genre).not.toBeVisible();
			await expect.poll(() => metaRowClear(queue.element(), { truncated: false })).toBe(true);
		} finally {
			await page.viewport(prevWidth, prevHeight);
		}
	});

	it('keeps a shared Sonos line and remote badge clear', async () => {
		const prevWidth = window.innerWidth;
		const prevHeight = window.innerHeight;
		try {
			await page.viewport(1280, 800);
			await renderWithQuery(Player, {});
			const keeper = {
				name: 'Sonos',
				Panel: () => ({}),
				line: 'Sonos · Living Room · 1 of 5',
				count: 3,
				upcoming: null,
				locked: null,
				playLocked: null,
				takesNext: true,
				passes: () => 0,
				elsewhere: true,
				remoteOutput: {
					transport: 'sonos_lan' as const,
					roomName: 'Living Room',
					playing: true,
					maxBitDepth: 24,
					volume: 45,
					muted: false,
					converted: false,
					targetRate: 48000,
					targetBits: 24
				},
				play: () => true,
				add: () => {},
				resume: () => true,
				close: () => false
			};
			const shared = playerStore.share(keeper);
			onTestFinished(() => shared.letGo('left'));
			shared.show([playerStore.currentQueueItem!], 0, 5);
			const queue = page.getByText('Sonos · Living Room', { exact: false });
			const badge = page.getByText('Sonos Direct', { exact: true });
			await expect.element(queue).toBeVisible();
			await expect.element(badge).toBeVisible();
			expect(queue.element().getAttribute('title')).toContain('Sonos · Living Room');
			await expect.poll(() => metaRowClear(queue.element(), { truncated: true })).toBe(true);
		} finally {
			await page.viewport(prevWidth, prevHeight);
		}
	});
});

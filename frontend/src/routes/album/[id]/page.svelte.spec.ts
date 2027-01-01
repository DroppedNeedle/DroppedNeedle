import { QueryClient } from '@tanstack/svelte-query';
import { page, type Locator } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type FakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

const h = vi.hoisted(() => ({
	goto: vi.fn(),
	getUrl: () => new URL('http://localhost/album/x'),
	setUrl: (_next: URL) => {}
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return h.getUrl();
		}
	}
}));
vi.mock('$app/navigation', () => ({ goto: (...args: unknown[]) => h.goto(...args) }));
vi.mock('$lib/features/player/state/player.svelte', () => ({
	playerStore: {
		isPlaying: false,
		nowPlaying: null,
		currentQueueItem: null,
		playQueue: vi.fn(),
		playMultipleNext: vi.fn(),
		addMultipleToQueue: vi.fn(),
		dropTracks: vi.fn()
	}
}));

import { editionSheet } from '$lib/features/library/components/edition/editionSheetState.svelte';
import AlbumCard from '$lib/features/album/components/AlbumCard.svelte';
import AlbumPage from '$lib/features/album/components/ProviderAlbumPage.svelte';
import AlbumRoute from './+page.svelte';
import type { Album } from '$lib/features/album/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { AppearanceQueryKeyFactory, HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { STALE_DEFAULT } from '$lib/queries/staleTime';
import { libraryStore } from '$lib/stores/library';
import { localAlbumHref } from '$lib/utils/entityRoutes';

const albumId = '3f3a6d95-326e-4384-80b0-0744f20f24ff';
const localAlbumId = 'local-album-1';

let pageUrl = $state(new URL('http://localhost/album/x'));
h.getUrl = () => pageUrl;
h.setUrl = (next: URL) => {
	pageUrl = next;
};

type Basic = RouteData<'GET /api/v3/albums/{album_id}/basic'>;
type Status = RouteData<'GET /api/v3/library/albums/{id}/status'>;
type Plan = RouteData<'GET /api/v3/library/albums/{album_id}/edition/plan'>;
type History = RouteData<'GET /api/v3/library/albums/{album_id}/history'>;
type Fetch = RouteData<'GET /api/v3/albums/{album_id}/edition/acquire'>['latest'];
type LocalTrack = RouteData<'GET /api/v3/library/albums/{id}/tracks'>['items'][number];

// [disc, position, title, length in ms]
const songs: [number, number, string, number][] = [
	[1, 1, 'Infinite ❤️ Without Fulfillment', 95327],
	[1, 5, 'Circumambient', 223280],
	[2, 1, 'Ambrosia', 213093],
	[2, 5, 'Be a Body (Baarsden rework)', 204626]
];

function basic(id: string): Basic {
	return {
		title: 'Daylight Hours',
		musicbrainz_id: id,
		artist_name: 'Lumen',
		artist_id: 'artist-1',
		in_library: true,
		place: 'yours',
		requested: false,
		cover_url: null,
		service_status: null,
		source: 'musicbrainz'
	};
}

function localTrack(i: number, albumIdOfFile: string): LocalTrack {
	const [disc, position, title, length] = songs[i];
	return {
		id: `file-${i}`,
		row_revision: 4,
		title,
		album_id: albumIdOfFile,
		album_title: 'Daylight Hours',
		album_artist_name: 'Lumen',
		artist_name: 'Lumen',
		disc_number: disc,
		track_number: position,
		duration_seconds: Math.round(length / 1000),
		file_size_bytes: 1,
		format: 'flac',
		cover_available: false,
		art_missing: false,
		favorite: false,
		place: 'yours' as const
	};
}

// An id the library holds no tracks for: the local album answers for itself,
// any other id names no album.
function notHeld(id: string): Status {
	return {
		album_id: id === localAlbumId ? id : null,
		in_library: false,
		place: 'not_held',
		track_count: 0,
		tracks: []
	};
}

function localAlbum(): RouteData<'GET /api/v3/library/albums/{id}'> {
	return {
		id: localAlbumId,
		title: 'Daylight Hours',
		artist_id: 'local-artist-1',
		artist_name: 'Lumen',
		release_group_mbid: albumId,
		cover_available: false,
		art_missing: false,
		favorite: false,
		place: 'yours',
		identity_state: 'matched',
		guess_contradicted: guessContradicted,
		is_compilation: false,
		total_duration_seconds: 736,
		total_size_bytes: 4,
		track_count: 4,
		row_revision: 1,
		listing_revision: 1,
		can_forget: false,
		grouping_locked: false
	};
}

function removed(id: string): RouteData<'DELETE /api/v3/library/tracks/{id}'> {
	return { id, removed_track_ids: [id] };
}

let status: (id: string) => Status;
let guessContradicted: boolean;
let plan: Plan | null;
let history: History;
let editionFetch: Fetch;
let downloadAllowed: boolean;
let api: FakeApi;

const defaultAppearance: RouteData<'GET /api/v3/me/appearance'> = {
	theme: null,
	sidebar_expanded: false,
	custom_css: { text: '', enabled: true, saved_at: null },
	site: { css: '', allow_user_css: true, direct_remote_images: true },
	stored: false,
	track_popularity_flames: 'all'
};

function routes(): FakeApi {
	return fakeApi({
		'GET /api/v3/me/shares': { can_share: false, max_days: 365, shares: [] },
		'GET /api/v3/me/appearance': defaultAppearance,
		'GET /api/v3/library/albums/{album_id}/removals': { items: [] },
		'GET /api/v3/albums/{album_id}/basic': ({ params }) => basic(params.album_id),
		'GET /api/v3/albums/{album_id}/tracks': {
			tracks: songs.map(([disc, position, title, length]) => ({
				disc_number: disc,
				position,
				title,
				length
			})),
			labels: [
				{
					id: '11111111-1111-4111-8111-111111111111',
					name: 'Example Records',
					catalog_number: 'EX001'
				},
				{ id: '22222222-2222-4222-8222-222222222222', name: 'Second Label', catalog_number: null }
			],
			total_tracks: 4,
			total_length: 736326,
			selected_release_mbid: 'release-remaster'
		},
		'GET /api/v3/albums/{album_id}/more-by-artist': { artist_name: 'Lumen', albums: [] },
		'GET /api/v3/albums/{album_id}/similar': {
			albums: [],
			configured: false,
			source: 'listenbrainz'
		},
		'GET /api/v3/albums/{album_id}/editions': {
			items: [
				{
					release_mbid: 'release-1',
					date: '2012-02-21',
					country: 'US',
					track_count: 4,
					is_owned: false,
					is_pinned: false
				}
			],
			selected_release_mbid: 'release-1'
		},
		'GET /api/v3/library/albums/match/{mbid}': ({ params }) => ({
			items: params.mbid === albumId ? songs.map((_, i) => localTrack(i, localAlbumId)) : [],
			total: params.mbid === albumId ? 4 : 0,
			offset: 0,
			limit: 500,
			verified_track_ids: []
		}),
		'GET /api/v3/remotes/{source}/match': ({ params }) => ({
			found: params.source === 'navidrome',
			remote_album_id: params.source === 'navidrome' ? 'nav-1' : null,
			source: params.source === 'navidrome' ? 'navidrome' : 'jellyfin',
			tracks:
				params.source === 'navidrome'
					? songs.map(([disc, position, title, length], i) => ({
							id: `n${i + 1}`,
							title,
							track_number: position,
							disc_number: disc,
							duration_secs: Math.round(length / 1000),
							album_name: 'Daylight Hours',
							artist_name: 'Lumen',
							source: 'navidrome' as const
						}))
					: []
		}),
		'GET /api/v3/download/access': () => ({ allowed: downloadAllowed }),
		'GET /api/v3/library/albums/{id}/status': ({ params }) => status(params.id),
		'GET /api/v3/library/albums/{id}': ({ params }) =>
			params.id === localAlbumId ? localAlbum() : apiError(404, 'NOT_FOUND', 'Unknown album'),
		'GET /api/v3/library/albums/{id}/copies': { items: [], total: 0, next: null },
		'GET /api/v3/library/albums/unlinked-copies': { copies: [] },
		'GET /api/v3/discover/later': { items: [], next_cursor: null, total: 0 },
		'GET /api/v3/discover/found': { items: [] },
		'GET /api/v3/library/albums/{album_id}/edition': () => ({
			album_id: localAlbumId,
			candidates: [],
			edition_kind: plan ? 'release' : 'none',
			files_by_itself: true,
			keeps_own_tags: false,
			identifying: false,
			identity_revision: 0,
			placing: null,
			reason: plan
				? { code: 'CHOSEN', message: '', action: '' }
				: { code: 'UNIDENTIFIED', message: 'Not matched yet.', action: '' },
			release_mbid: plan?.release_mbid ?? null,
			release_group_mbid: plan ? albumId : null,
			state: plan ? 'chosen' : 'unidentified',
			undo_available: false,
			writing: false,
			disputed_tracks: [],
			looks_wrong: false,
			looks_wrong_count: 0
		}),
		'GET /api/v3/library/albums/{album_id}/edition/plan': () =>
			plan ?? apiError(404, 'NOT_FOUND', 'No edition chosen'),
		'GET /api/v3/library/albums/{album_id}/history': () => history,
		'GET /api/v3/library/tracks/{id}/loudness': {},
		'GET /api/v3/albums/{album_id}/edition/acquire': () => ({ latest: editionFetch }),
		'GET /api/v3/albums/{album_id}/about': { summary: null, source_url: null, tags: [] },
		'GET /api/v3/albums/{album_id}/plugin-details': { links: [], tags: [] },
		'GET /api/v3/albums/{album_id}/purchase-options': {
			bandcamp_search_url: 'https://bandcamp.com/search?q=Daylight%20Hours',
			digital: [],
			free: [],
			physical: []
		},
		'GET /api/v3/youtube/link/{album_id}': undefined,
		'GET /api/v3/youtube/track-links/{album_id}': [],
		'GET /api/v3/covers/release-group/{release_group_id}': undefined,
		'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} },
		'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
		'GET /api/v3/held': { items: [], next_cursor: null, total: 0 },
		'DELETE /api/v3/library/tracks/{id}': ({ params }) => removed(params.id)
	});
}

function signIn(role: 'admin' | 'trusted' | 'user'): void {
	signInAs(role, {
		id: 'user-1',
		display_name: 'Someone',
		username: 'someone',
		username_display: 'Someone'
	});
}

async function renderPage(id = albumId) {
	const view = await renderWithQuery(AlbumPage, { data: { albumId: id } });
	await expect
		.element(page.getByRole('heading', { name: 'Daylight Hours', level: 1 }))
		.toBeVisible();
	return view;
}

const trackRow = (title: string) => page.getByRole('listitem').filter({ hasText: title }).first();

// A phone-sized screen short enough that the panels under the track list
// start more than a screen below it.
async function shortScreen(): Promise<void> {
	const [width, height] = [window.innerWidth, window.innerHeight];
	await page.viewport(width, 320);
	onTestFinished(() => page.viewport(width, height));
}

// Scroll down a screen at a time, as a person does, until `target` is there.
async function scrollTo(target: Locator): Promise<void> {
	await vi.waitFor(
		() => {
			window.scrollBy(0, window.innerHeight);
			expect(target.elements().length).toBeGreaterThan(0);
		},
		{ timeout: 5000 }
	);
}

beforeEach(async () => {
	localStorage.clear();
	window.scrollTo(0, 0);
	h.goto.mockReset();
	// A request marks the album requested in the shared library store.
	libraryStore.removeMbid(albumId);
	status = notHeld;
	guessContradicted = false;
	pageUrl = new URL('http://localhost/album/x');
	plan = null;
	history = { items: [] };
	editionFetch = null;
	downloadAllowed = true;
	await setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus('user-1'), {
		download_client: false,
		jellyfin: false,
		lastfm: false,
		library: true,
		listenbrainz: false,
		localfiles: true,
		navidrome: true,
		plex: false,
		youtube: false,
		youtube_api: false
	});
	signIn('admin');
	api = routes();
});

describe('album detail page remote match', () => {
	it('sends the album title and artist so Navidrome can match by name', async () => {
		await renderPage();
		await expect
			.element(page.getByRole('link', { name: 'Example Records', exact: true }).first())
			.toHaveAttribute('href', '/labels/11111111-1111-4111-8111-111111111111');
		await expect
			.element(page.getByRole('link', { name: 'Second Label', exact: true }).first())
			.toHaveAttribute('href', '/labels/22222222-2222-4222-8222-222222222222');
		const matchRoute = 'GET /api/v3/remotes/{source}/match' as const;
		await vi.waitFor(() => expect(api.calls(matchRoute).length).toBeGreaterThan(0));
		const query = api.calls(matchRoute)[0].url.searchParams;
		expect([query.get('mbid'), query.get('title'), query.get('artist')]).toEqual([
			albumId,
			'Daylight Hours',
			'Lumen'
		]);
	});
});

describe('popular track flames', () => {
	const recordingMbids = [
		'78d4c1be-5701-4651-9b37-15664d6a8418',
		'09db8a2b-5d97-4dbf-b2b4-303f0b838d28',
		'4e7d3c1a-2b6f-4a8e-9c0d-1f2e3a4b5c6d',
		'5f8e4d2b-3c7a-4b9f-8d1e-2a3b4c5d6e7f'
	];
	const tracksWithRecordings = {
		tracks: songs.map(([disc, position, title, length], index) => ({
			disc_number: disc,
			position,
			title,
			length,
			recording_id: recordingMbids[index]
		})),
		total_tracks: songs.length,
		total_length: songs.reduce((sum, song) => sum + song[3], 0),
		selected_release_mbid: 'release-remaster'
	};
	const widelyPlayed = { name: 'Widely played' };
	const standout = { name: 'Album standout' };

	it('fills a breakout hit, outlines the standout and follows the Appearance choice', async () => {
		const popularity = Promise.withResolvers<RouteData<'POST /api/v3/albums/track-popularity'>>();
		api.use({
			'GET /api/v3/albums/{album_id}/tracks': tracksWithRecordings,
			'POST /api/v3/albums/track-popularity': () => popularity.promise
		});
		const { client } = await renderPage();
		await expect.element(trackRow('Ambrosia')).toBeVisible();
		await expect.element(page.getByRole('img', widelyPlayed)).not.toBeInTheDocument();

		popularity.resolve({
			recordings: {
				[recordingMbids[0]]: { listens: 500, listeners: 20_000 },
				[recordingMbids[1]]: { listens: 5000, listeners: 22_000 },
				[recordingMbids[2]]: { listens: 3000, listeners: 150_000 },
				[recordingMbids[3]]: { listens: 100, listeners: 21_000 }
			}
		});
		await expect
			.element(trackRow('Ambrosia').getByRole('img', widelyPlayed))
			.toHaveClass(/\btext-base-content\b/);
		await expect
			.element(trackRow('Circumambient').getByRole('img', standout))
			.toHaveClass(/\btext-muted\b/);
		const flames = page.getByRole('img', { name: /Widely played|Album standout/ });
		await expect.element(flames.nth(0)).toHaveAccessibleName('Album standout');
		await expect.element(flames.nth(1)).toHaveAccessibleName('Widely played');

		const appearanceKey = AppearanceQueryKeyFactory.mine(authStore.user?.id);
		client.setQueryData(appearanceKey, {
			...defaultAppearance,
			track_popularity_flames: 'standouts'
		});
		await expect.element(page.getByRole('img', widelyPlayed)).not.toBeInTheDocument();
		await expect.element(trackRow('Circumambient').getByRole('img', standout)).toBeVisible();

		client.setQueryData(appearanceKey, { ...defaultAppearance, track_popularity_flames: 'off' });
		await expect.element(page.getByRole('img', standout)).not.toBeInTheDocument();
		await expect.element(page.getByText('Album standout')).not.toBeInTheDocument();
		expect(api.calls('POST /api/v3/albums/track-popularity')).toHaveLength(1);
	});

	it('reads counts once, for the held copy edition, when its plan lands after the tracklist', async () => {
		const deluxeIds = [
			'6a9f5e3c-4d8b-4c0a-9e2f-3b4c5d6e7f80',
			'7b0a6f4d-5e9c-4d1b-8f3a-4c5d6e7f8091'
		];
		status = (id) =>
			id === albumId
				? { album_id: localAlbumId, in_library: true, place: 'yours', track_count: 2, tracks: [] }
				: notHeld(id);
		const deluxePlan: Plan = {
			album_id: localAlbumId,
			artist_name: 'Lumen',
			title: 'Daylight Hours',
			release_group_mbid: albumId,
			release_mbid: 'release-deluxe',
			identity_revision: 0,
			is_current: true,
			same_album: true,
			edition: {
				title: 'Daylight Hours',
				disc_count: 1,
				track_count: 2,
				video_discs: [],
				formats: ['CD']
			},
			kept_count: 0,
			missing_count: 2,
			other_version_count: 0,
			unowned_count: 2,
			duplicate_count: 0,
			extra_count: 0,
			files: [],
			tracks: ['Deluxe Opener', 'Deluxe Closer'].map((title, i) => ({
				disc_number: 1,
				position: i + 1,
				title,
				length_ms: 200_000,
				local_track_id: null,
				recording_mbid: deluxeIds[i],
				release_track_mbid: `rt-deluxe-${i}`
			}))
		};
		plan = deluxePlan;
		const planGate = Promise.withResolvers<void>();
		api.use({
			'GET /api/v3/albums/{album_id}/tracks': tracksWithRecordings,
			'GET /api/v3/library/albums/{album_id}/edition/plan': async () => {
				await planGate.promise;
				return deluxePlan;
			},
			'POST /api/v3/albums/track-popularity': { recordings: {} }
		});
		await renderPage();
		await expect.element(trackRow('Ambrosia')).toBeVisible();
		await vi.waitFor(() =>
			expect(api.calls('GET /api/v3/library/albums/{album_id}/edition/plan')).toHaveLength(1)
		);

		planGate.resolve();
		await expect.element(trackRow('Deluxe Closer')).toBeVisible();
		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/albums/track-popularity')).toHaveLength(1)
		);
		expect(api.calls('POST /api/v3/albums/track-popularity')[0].body).toEqual({
			recording_mbids: [...deluxeIds].sort()
		});
	});

	it('reads no counts while flames are off', async () => {
		api.use({
			'GET /api/v3/me/appearance': { ...defaultAppearance, track_popularity_flames: 'off' },
			'GET /api/v3/albums/{album_id}/tracks': tracksWithRecordings
		});
		await renderPage();
		await expect.element(trackRow('Ambrosia')).toBeVisible();
		await expect.poll(() => api.calls('GET /api/v3/me/appearance').length).toBeGreaterThan(0);
		expect(api.calls('POST /api/v3/albums/track-popularity')).toHaveLength(0);
	});
});

describe('album download', () => {
	it('offers a restricted user no Download', async () => {
		downloadAllowed = false;
		status = (id) => ({
			album_id: id,
			in_library: true,
			place: 'yours',
			track_count: 4,
			tracks: []
		});
		signIn('user');
		await renderPage();

		await expect.element(page.getByText('In your library').first()).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /Download album/ }))
			.not.toBeInTheDocument();
	});
});

describe('album detail page track removal', () => {
	const removeRoute = 'DELETE /api/v3/library/tracks/{id}' as const;
	const matchRoute = 'GET /api/v3/library/albums/match/{mbid}' as const;

	async function openRemoveFileDialog(): Promise<void> {
		await trackRow('Infinite ❤️ Without Fulfillment').getByLabelText('More actions').click();
		await page.getByRole('menuitem', { name: 'Remove file' }).click();
		await expect
			.element(page.getByRole('dialog'))
			.toHaveTextContent('Infinite ❤️ Without Fulfillment');
	}

	it('removes the file and refetches only that album', async () => {
		await renderPage();
		await openRemoveFileDialog();
		const before = api.calls(matchRoute).length;

		await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click();

		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		expect(api.calls(removeRoute).map((call) => call.params.id)).toEqual(['file-0']);
		expect(api.calls(removeRoute)[0].query.get('expected_revision')).toBe('4');
		await vi.waitFor(() => expect(api.calls(matchRoute).length).toBe(before + 1));
		expect(api.calls(matchRoute).every((call) => call.params.mbid === albumId)).toBe(true);
	});

	it('cancel closes the dialog without removing the file', async () => {
		await renderPage();
		await openRemoveFileDialog();

		await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();

		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		expect(api.calls(removeRoute)).toHaveLength(0);
	});

	it('surfaces a removal failure in the dialog and refetches nothing', async () => {
		await renderPage();
		await openRemoveFileDialog();
		const before = api.calls(matchRoute).length;
		api.use({ [removeRoute]: apiError(409, 'CONFLICT', 'Busy') });

		await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click();

		await expect.element(page.getByRole('alert')).toHaveTextContent("Couldn't remove this file");
		await expect.element(page.getByRole('dialog')).toBeVisible();
		expect(api.calls(matchRoute)).toHaveLength(before);
	});

	it('a refused stale removal says so, closes and rereads the album', async () => {
		await renderPage();
		await openRemoveFileDialog();
		const before = api.calls(matchRoute).length;
		const shown = vi.spyOn(toastStore, 'show');
		api.use({
			[removeRoute]: apiError(409, 'STALE_REVISION', 'This track changed after you opened it.')
		});

		await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click();

		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		expect(shown).toHaveBeenCalledWith({
			message: 'This track changed after you opened it.',
			type: 'error'
		});
		await vi.waitFor(() => expect(api.calls(matchRoute).length).toBe(before + 1));
	});

	it('asks an admin whether to remove a file someone else has, and tells a curator', async () => {
		const refusal = 'Someone else has this music in their library, so nothing was removed.';
		api.use({
			[removeRoute]: ({ params, query }) =>
				query.get('for_everyone') === 'true'
					? removed(params.id)
					: apiError(409, 'OTHERS_HAVE_IT', refusal)
		});
		signIn('trusted');
		const curators = await renderPage();
		await openRemoveFileDialog();
		await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click();
		await expect.element(page.getByRole('alert')).toHaveTextContent(refusal);
		expect(page.getByRole('button', { name: 'Remove for everyone' }).elements()).toHaveLength(0);
		curators.unmount();

		signIn('admin');
		await renderPage();
		await openRemoveFileDialog();
		await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click();
		await expect.element(page.getByRole('heading', { name: 'Remove for everyone?' })).toBeVisible();
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent(
				"Other listeners hold tracks here in their libraries. Removing these files from the server takes them out of everyone's library."
			);
		await page.getByRole('button', { name: 'Remove for everyone' }).click();
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
	});

	it('drops the dialog on navigation and never refetches the old album', async () => {
		const view = await renderPage();
		await openRemoveFileDialog();
		let finishRemoval: () => void = () => {};
		api.use({
			[removeRoute]: ({ params }) =>
				new Promise((resolve) => (finishRemoval = () => resolve(removed(params.id))))
		});
		await page.getByRole('dialog').getByRole('button', { name: 'Remove', exact: true }).click();
		await vi.waitFor(() => expect(api.calls(removeRoute)).toHaveLength(1));

		await view.rerender({ data: { albumId: '5b0f0f11-1111-4111-8111-111111111111' } });
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		const oldAlbumReads = () =>
			api.calls().filter((call) => call.method === 'GET' && call.url.pathname.endsWith(albumId))
				.length;
		const before = oldAlbumReads();

		finishRemoval();
		await vi.waitFor(() => expect(view.client.isMutating()).toBe(0));
		expect(oldAlbumReads()).toBe(before);
	});
});

describe('a matched album they have a part of', () => {
	it('marks a song they lack, adds it alone, and plays only theirs', async () => {
		const tracks = songs.map((_, i) => ({
			...localTrack(i, localAlbumId),
			place: i === 1 ? ('on_server' as const) : ('yours' as const),
			below_cutoff: false,
			current_tier: 'lossless'
		}));
		status = (id) =>
			id === albumId
				? { album_id: localAlbumId, in_library: true, place: 'yours', track_count: 4, tracks }
				: notHeld(id);
		api.use({
			'GET /api/v3/library/albums/{id}': { ...localAlbum(), mine_track_count: 3 },
			'GET /api/v3/library/albums/match/{mbid}': {
				items: tracks,
				total: 4,
				offset: 0,
				limit: 500,
				verified_track_ids: []
			},
			'POST /api/v3/me/library/tracks': { tracks: [{ id: 'file-1', place: 'yours' }] },
			'DELETE /api/v3/me/library/tracks': { tracks: [{ id: 'file-2', place: 'on_server' }] }
		});
		const played = vi.mocked(playerStore.playQueue);
		played.mockClear();
		const playedIds = () => played.mock.calls.at(-1)?.[0].map((item) => item.trackSourceId);
		await renderPage();

		await expect.element(page.getByText(/In your library\s+·\s+3 of 4 tracks/)).toBeVisible();
		await page.getByRole('button', { name: 'Play', exact: true }).first().click();
		expect(playedIds()).toEqual(['file-0', 'file-2', 'file-3']);

		const lacked = trackRow('Circumambient');
		await expect.element(lacked.getByText('On the server')).toBeVisible();
		await lacked.getByRole('button', { name: 'Play local file' }).click();
		expect(playedIds()).toEqual(['file-0', 'file-1', 'file-2', 'file-3']);
		expect(played.mock.calls.at(-1)?.[1]).toBe(1);

		await lacked.getByRole('button', { name: 'Add Circumambient to your library' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/library/tracks').map((call) => call.body))
			.toEqual([{ track_ids: ['file-1'] }]);

		await trackRow('Ambrosia').getByLabelText('More actions').click();
		await page.getByRole('menuitem', { name: 'Remove from my library' }).click();
		await expect
			.poll(() => api.calls('DELETE /api/v3/me/library/tracks').map((call) => call.body))
			.toEqual([{ track_ids: ['file-2'] }]);
	});
});

describe('share links on a matched album', () => {
	const shareRoute = 'POST /api/v3/me/shares' as const;

	function mayShare(): void {
		status = (id) =>
			id === albumId
				? { album_id: localAlbumId, in_library: true, place: 'yours', track_count: 4, tracks: [] }
				: notHeld(id);
		api.use({
			'GET /api/v3/me/shares': { can_share: true, max_days: 365, shares: [] },
			[shareRoute]: {
				id: 7,
				title: 'Daylight Hours',
				path: '/share/7?sig=abc',
				url: 'https://music.example/share/7?sig=abc',
				song_count: 4,
				created_at: 0,
				expires_at: 0,
				visit_count: 0
			}
		});
	}

	it('shares the copy the release group holds', async () => {
		mayShare();
		const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined);
		await renderPage();

		await page.getByLabelText('More album actions').click();
		const menuLabels = page
			.getByRole('menuitem')
			.elements()
			.map((el) => el.textContent?.trim());
		expect(menuLabels.indexOf('Share link')).toBe(menuLabels.indexOf('Start radio') + 1);
		await page.getByRole('menuitem', { name: 'Share link' }).click();

		const dialog = page.getByRole('dialog', { name: 'Share link' });
		await expect.element(dialog.getByText('https://music.example/share/7?sig=abc')).toBeVisible();
		await dialog.getByRole('button', { name: 'Copy' }).click();
		await expect.element(dialog.getByRole('button', { name: 'Copied' })).toBeVisible();
		expect(writeText).toHaveBeenCalledWith('https://music.example/share/7?sig=abc');
		expect(api.calls(shareRoute).map((call) => call.body)).toEqual([
			{ kind: 'album', id: localAlbumId }
		]);
		writeText.mockRestore();
	});

	it('shares one of its songs by its library track', async () => {
		mayShare();
		await renderPage();

		await trackRow('Circumambient').getByLabelText('More actions').click();
		const menuLabels = page
			.getByRole('menuitem')
			.elements()
			.map((el) => el.textContent?.trim());
		expect(menuLabels.indexOf('Share link')).toBeGreaterThan(-1);
		expect(menuLabels.indexOf('Share link')).toBeLessThan(menuLabels.indexOf('Remove file'));
		await page.getByRole('menuitem', { name: 'Share link' }).click();

		await expect.element(page.getByRole('dialog', { name: 'Share link' })).toBeVisible();
		expect(api.calls(shareRoute).map((call) => call.body)).toEqual([
			{ kind: 'track', id: 'file-1' }
		]);
	});

	it('offers no Share link to someone who may not share', async () => {
		signIn('user');
		await renderPage();

		await trackRow('Circumambient').getByLabelText('More actions').click();
		await expect.element(page.getByRole('menuitem').first()).toBeVisible();
		await expect
			.element(page.getByRole('menuitem', { name: 'Share link' }))
			.not.toBeInTheDocument();
	});
});

describe('matched album edition controls', () => {
	function holdLocalCopy(): void {
		status = (id) =>
			id === albumId
				? { album_id: localAlbumId, in_library: true, place: 'yours', track_count: 0, tracks: [] }
				: notHeld(id);
	}

	it('shows the edition plate of the copy the release group holds', async () => {
		holdLocalCopy();
		await renderPage();

		await expect
			.element(page.getByRole('button', { name: /^Edition: No edition yet\./ }))
			.toBeVisible();
	});

	it('shows no edition plate when the library holds no copy', async () => {
		await renderPage();

		await expect.element(page.getByRole('button', { name: /^Edition:/ })).not.toBeInTheDocument();
	});
});

describe('choosing the edition to request', () => {
	const requestRoute = 'POST /api/v3/requests/albums' as const;

	function editions(): void {
		api.use({
			'GET /api/v3/albums/{album_id}/editions': {
				items: [
					{
						release_mbid: 'release-remaster',
						disambiguation: 'remaster',
						date: '2012-02-21',
						country: 'US',
						track_count: 4,
						is_owned: false,
						is_pinned: false
					},
					{
						release_mbid: 'release-deluxe',
						disambiguation: 'deluxe',
						date: '2013-05-01',
						country: 'GB',
						track_count: 2,
						is_owned: false,
						is_pinned: false
					}
				]
			},
			'GET /api/v3/albums/{album_id}/editions/{release_mbid}/tracks': {
				tracks: [
					{ disc_number: 1, position: 1, title: 'Ambrosia', length: 213093 },
					{ disc_number: 1, position: 2, title: 'Circumambient', length: 223280 }
				],
				total_tracks: 2
			},
			'GET /api/v3/requests/active': { count: 0, items: [] },
			'GET /api/v3/downloads/tasks': {
				items: [],
				page: 1,
				page_size: 100,
				total: 0,
				has_more: false,
				retry_ladder_minutes: []
			},
			'GET /api/v3/albums/{album_id}/basic': ({ params }) => ({
				...basic(params.album_id),
				in_library: false,
				place: 'not_held'
			}),
			[requestRoute]: {
				success: true,
				message: 'Request accepted',
				musicbrainz_id: albumId,
				status: 'pending'
			}
		});
	}

	it('requests the edition a curator picked', async () => {
		editions();
		await renderPage();

		await page
			.getByRole('button', { name: 'Any edition. Best available copy. Change edition' })
			.click();
		const sheet = page.getByRole('dialog');
		await sheet.getByRole('button', { name: /Deluxe/ }).click();
		await expect.element(sheet.getByText('Circumambient')).toBeVisible();
		await sheet.getByRole('button', { name: 'Pin this edition' }).first().click();
		await expect.element(sheet).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Add to Library' }).click();

		await vi.waitFor(() => expect(api.calls(requestRoute)).toHaveLength(1));
		expect(api.calls(requestRoute)[0].body).toMatchObject({
			musicbrainz_id: albumId,
			release_mbid: 'release-deluxe',
			made_from: 'album_page'
		});
	});

	it('requests the shown edition only as a preference', async () => {
		editions();
		await renderPage();

		await expect
			.element(
				page.getByRole('button', { name: 'Any edition. Best available copy. Change edition' })
			)
			.toBeVisible();
		expect(api.calls('GET /api/v3/albums/{album_id}/editions')).toHaveLength(0);
		await page.getByRole('button', { name: 'Add to Library' }).click();

		await vi.waitFor(() => expect(api.calls(requestRoute)).toHaveLength(1));
		expect(api.calls(requestRoute)[0].body).toMatchObject({ musicbrainz_id: albumId });
		expect(api.calls(requestRoute)[0].body).not.toHaveProperty('release_mbid', expect.anything());
	});

	it('a curator can choose the edition the page shows', async () => {
		editions();
		await renderPage();

		await page
			.getByRole('button', { name: 'Any edition. Best available copy. Change edition' })
			.click();
		const sheet = page.getByRole('dialog');
		await sheet.getByRole('button', { name: /Remaster/ }).click();
		await expect.element(sheet.getByText('Circumambient')).toBeVisible();
		await sheet.getByRole('button', { name: 'Pin this edition' }).first().click();
		await expect.element(sheet).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Add to Library' }).click();

		await vi.waitFor(() => expect(api.calls(requestRoute)).toHaveLength(1));
		expect(api.calls(requestRoute)[0].body).toMatchObject({
			musicbrainz_id: albumId,
			release_mbid: 'release-remaster'
		});
	});

	it('names the edition on its way once the download has started', async () => {
		editions();
		api.use({
			'GET /api/v3/albums/{album_id}/basic': ({ params }) => ({
				...basic(params.album_id),
				in_library: false,
				requested: true
			}),
			'GET /api/v3/requests/active': {
				count: 1,
				items: [
					{
						musicbrainz_id: albumId,
						artist_name: 'Lumen',
						album_title: 'Daylight Hours',
						requested_at: 1,
						status: 'downloading',
						request_kind: 'album',
						origin: 'user',
						requester_count: 1,
						task_id: 'task-1',
						release_mbid: 'release-deluxe'
					}
				]
			}
		});
		await renderPage();

		await expect.element(page.getByRole('group', { name: 'Downloading: Deluxe.' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /^Downloading:/ }))
			.not.toBeInTheDocument();
	});

	it('shows a plain user no picker', async () => {
		editions();
		signIn('user');
		await renderPage();

		await expect.element(page.getByRole('button', { name: 'Add to Library' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: /Any edition/ })).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: /^Pinned edition:/ }))
			.not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Add to Library' }).click();

		await vi.waitFor(() => expect(api.calls(requestRoute)).toHaveLength(1));
		expect(api.calls(requestRoute)[0].body).not.toHaveProperty('release_mbid', expect.anything());
	});

	it('picks the edition of an album removed to the recycle bin', async () => {
		const editionRoute = 'GET /api/v3/library/albums/{album_id}/edition' as const;
		const planRoute = 'GET /api/v3/library/albums/{album_id}/edition/plan' as const;
		const removalsRoute = 'GET /api/v3/library/albums/{album_id}/removals' as const;
		editions();
		// The copy was removed: the status names it but holds no files.
		status = (id) =>
			id === albumId
				? {
						album_id: localAlbumId,
						in_library: false,
						place: 'not_held',
						track_count: 0,
						tracks: []
					}
				: notHeld(id);
		api.use({
			'GET /api/v3/library/albums/{id}': ({ params }) =>
				params.id === localAlbumId
					? { ...localAlbum(), track_count: 0 }
					: apiError(404, 'NOT_FOUND', 'Unknown album'),
			'GET /api/v3/albums/{album_id}/basic': ({ params }) => ({
				...basic(params.album_id),
				in_library: false,
				place: 'not_held'
			})
		});
		plan = {
			album_id: localAlbumId,
			artist_name: 'Lumen',
			title: 'Daylight Hours',
			release_group_mbid: albumId,
			release_mbid: 'release-remaster',
			identity_revision: 0,
			is_current: true,
			same_album: true,
			edition: {
				title: 'Daylight Hours',
				disc_count: 1,
				track_count: 4,
				video_discs: [],
				formats: ['CD']
			},
			kept_count: 0,
			missing_count: 4,
			other_version_count: 0,
			unowned_count: 4,
			duplicate_count: 0,
			extra_count: 0,
			files: [],
			tracks: []
		};
		const view = await renderPage();
		await vi.waitFor(() =>
			expect(
				api.calls('GET /api/v3/library/albums/{id}').some((call) => call.params.id === localAlbumId)
			).toBe(true)
		);
		await vi.waitFor(() => expect(view.client.isFetching()).toBe(0));

		const anyPlate = page.getByRole('button', {
			name: 'Any edition. Best available copy. Change edition'
		});
		await expect.element(anyPlate).toBeVisible();
		await expect.element(page.getByRole('button', { name: /^Edition:/ })).not.toBeInTheDocument();
		expect(api.calls(planRoute)).toHaveLength(0);
		expect(api.calls(editionRoute)).toHaveLength(0);

		await anyPlate.click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet.getByRole('button', { name: /Deluxe/ })).toBeVisible();
		await expect.element(sheet.getByText('Yours now')).not.toBeInTheDocument();

		window.scrollTo(0, document.body.scrollHeight);
		await vi.waitFor(() => expect(api.calls(removalsRoute).length).toBeGreaterThan(0));
		expect(api.calls(removalsRoute)[0].params.album_id).toBe(localAlbumId);
	});
});

describe('a copy the library holds under the same name', () => {
	const unlinkedRoute = 'GET /api/v3/library/albums/unlinked-copies' as const;
	const note = () => page.getByRole('region', { name: 'You may already have this' });

	function notOwned(): void {
		api.use({
			'GET /api/v3/albums/{album_id}/basic': ({ params }) => ({
				...basic(params.album_id),
				in_library: false
			}),
			'GET /api/v3/requests/active': { count: 0, items: [] },
			'GET /api/v3/downloads/tasks': {
				items: [],
				page: 1,
				page_size: 100,
				total: 0,
				has_more: false,
				retry_ladder_minutes: []
			},
			[unlinkedRoute]: {
				copies: [{ id: 'local-only-1', title: 'Daylight Hours', track_count: 4, format: 'flac' }]
			}
		});
	}

	it('points a user at the copy without offering its edition', async () => {
		notOwned();
		signIn('user');
		await renderPage();

		await expect.element(note()).toHaveTextContent('Daylight Hours · 4 tracks · FLAC');
		await expect
			.element(note().getByRole('link', { name: 'Open your copy' }))
			.toHaveAttribute('href', '/album/local-only-1');
		await expect
			.element(note().getByRole('link', { name: 'Pick its edition' }))
			.not.toBeInTheDocument();
		const query = api.calls(unlinkedRoute)[0].query;
		expect([query.get('title'), query.get('artist')]).toEqual(['Daylight Hours', 'Lumen']);
	});

	it("offers a trusted user the copy's edition chooser", async () => {
		notOwned();
		signIn('trusted');
		await renderPage();

		await expect
			.element(note().getByRole('link', { name: 'Pick its edition' }))
			.toHaveAttribute('href', '/album/local-only-1?edition=choose');
	});

	it('shows no note on an album the library holds', async () => {
		status = (id) => ({
			album_id: id,
			in_library: true,
			place: 'yours',
			track_count: 4,
			tracks: []
		});
		await renderPage();

		await expect.element(page.getByText('In your library').first()).toBeVisible();
		await expect.element(note()).not.toBeInTheDocument();
		expect(api.calls(unlinkedRoute)).toHaveLength(0);
	});
});

describe('the page agrees with the edition', () => {
	// After choosing the remaster: Circumambient's file is another version
	// (3:30 against the edition's 3:43), the others sit on their tracks.
	function chooseRemaster(): void {
		status = (id) =>
			id === albumId
				? {
						album_id: localAlbumId,
						in_library: true,
						place: 'yours',
						track_count: 4,
						tracks: songs.map((_, i) => ({
							...localTrack(i, localAlbumId),
							below_cutoff: false,
							current_tier: 'lossless'
						}))
					}
				: notHeld(id);
		plan = {
			album_id: localAlbumId,
			artist_name: 'Lumen',
			title: 'Daylight Hours',
			release_group_mbid: albumId,
			release_mbid: 'release-remaster',
			identity_revision: 0,
			is_current: true,
			same_album: true,
			edition: {
				title: 'Daylight Hours',
				disc_count: 2,
				track_count: 4,
				video_discs: [],
				formats: ['CD']
			},
			kept_count: 3,
			missing_count: 1,
			other_version_count: 1,
			unowned_count: 0,
			duplicate_count: 0,
			extra_count: 0,
			files: songs.map(([disc, position, title], i) => ({
				local_track_id: `file-${i}`,
				title,
				disc_number: disc,
				track_number: position,
				edition_disc_number: disc,
				edition_position: position,
				fate: title === 'Circumambient' ? 'other_version' : 'keep',
				length_ms: title === 'Circumambient' ? 210000 : 200000,
				match_written: false,
				matched_by_hand: false,
				note: null
			})),
			tracks: songs.map(([disc, position, title, length], i) => ({
				disc_number: disc,
				position,
				title,
				length_ms: length,
				local_track_id: title === 'Circumambient' ? null : `file-${i}`,
				recording_mbid: `rec-${i}`,
				release_track_mbid: `track-${i}`
			}))
		};
	}

	for (const role of ['admin', 'user'] as const) {
		it(`shows the chosen edition's counts and gaps to ${role === 'admin' ? 'an admin' : 'a plain user'}`, async () => {
			signIn(role);
			chooseRemaster();
			await renderPage();

			const missing = trackRow('Circumambient');
			await expect.element(missing.getByText('Missing', { exact: true })).toBeVisible();
			await expect.element(missing.getByText('3:43')).toBeVisible();
			await expect.element(missing.getByText('Your version 3:30')).toBeVisible();
			await expect.element(trackRow('Ambrosia').getByText('3:20')).toBeVisible();
			await expect.element(page.getByText('3/4', { exact: true }).first()).toBeVisible();
			await expect.element(page.getByText('Edition complete')).not.toBeInTheDocument();
			await expect
				.element(page.getByText('Another version of track 5', { exact: true }))
				.toBeVisible();
		});
	}

	it('says which missing tracks an edition fetch is getting, and which it failed to get', async () => {
		chooseRemaster();
		editionFetch = {
			task_id: 'task-1',
			release_mbid: 'release-remaster',
			state: 'failed',
			tracks: [{ disc: 1, position: 5, state: 'failed' }],
			replace_versions: true,
			can_retry: true,
			can_stop: false
		};
		await renderPage();

		const missing = trackRow('Circumambient');
		await expect.element(missing.getByText('Failed', { exact: true })).toBeVisible();
		await expect.element(missing.getByText('Missing', { exact: true })).not.toBeInTheDocument();
	});

	it("says once how many files carry another edition's track id, and a left-out file's note on its row", async () => {
		chooseRemaster();
		const files = plan?.files ?? [];
		files[0].note = { code: 'TRACK_ID_CORRECTED', message: '', action: '' };
		files[2].note = { code: 'TRACK_ID_CORRECTED', message: '', action: '' };
		files.push({
			...files[0],
			local_track_id: 'file-other',
			title: 'Genesis',
			fate: 'extra',
			edition_position: null,
			note: { code: 'TRACK_ID_ELSEWHERE', message: '', action: '' }
		});
		await renderPage();

		await expect
			.element(
				page.getByText(
					"2 files have another edition's track id. Writing this album's MusicBrainz tags fixes this."
				)
			)
			.toBeVisible();
		await expect.element(trackRow('Ambrosia').getByText(/track id/)).not.toBeInTheDocument();
		const leftOut = page.getByRole('listitem').filter({ hasText: 'Genesis' });
		await expect.element(leftOut.getByText('Not on this edition')).toBeVisible();
		await expect
			.element(leftOut.getByText("This file's track id belongs to another edition of this album"))
			.toBeVisible();
	});

	it('shows the album history below the track list once it nears view', async () => {
		await shortScreen();
		chooseRemaster();
		history = {
			items: [
				{
					kind: 'tracks_continued',
					at: Date.UTC(2026, 9, 12),
					by: null,
					track_count: 1,
					track_titles: ['Ambrosia'],
					other_album_title: null,
					undo_id: null
				}
			]
		};
		await renderPage();
		await expect.element(trackRow('Ambrosia')).toBeVisible();
		expect(api.calls('GET /api/v3/library/albums/{album_id}/history')).toHaveLength(0);

		const historyHeading = page.getByRole('heading', { name: 'Album history' });
		await scrollTo(historyHeading);
		await expect.element(historyHeading).toBeVisible();
		const tracks = page.getByRole('heading', { name: 'Tracks', exact: true }).element();
		expect(
			tracks.compareDocumentPosition(historyHeading.element()) & Node.DOCUMENT_POSITION_FOLLOWING
		).toBeTruthy();
	});

	it('never reads the release group id as a local album', async () => {
		chooseRemaster();
		await renderWithQuery(AlbumRoute, { data: { albumId } });
		await expect
			.element(page.getByRole('heading', { name: 'Daylight Hours', level: 1 }))
			.toBeVisible();

		const localReads = api.calls('GET /api/v3/library/albums/{id}').map((call) => call.params.id);
		expect(localReads).toContain(localAlbumId);
		expect(localReads).not.toContain(albumId);
	});
});

describe('a local album opened by its own id', () => {
	const groupPage = () =>
		h.goto.mock.calls.some(([to]) => String(to).includes(`/album/${albumId}`));

	beforeEach(() => {
		api.use({
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{id}/tracks': {
				items: songs.map((_, i) => localTrack(i, localAlbumId)),
				total: songs.length,
				offset: 0,
				limit: 500,
				verified_track_ids: []
			},
			'GET /api/v3/library/albums/{album_id}/reidentification/releases': {
				items: [],
				next_cursor: null,
				total: 0,
				artist_query: 'Lumen',
				title_query: 'Daylight Hours'
			}
		});
	});

	async function renderLocal() {
		await renderWithQuery(AlbumRoute, { data: { albumId: localAlbumId } });
		await expect
			.element(page.getByRole('heading', { name: 'Daylight Hours', level: 1 }))
			.toBeVisible();
	}

	it('follows an ordinary match to its release group', async () => {
		await renderWithQuery(AlbumRoute, { data: { albumId: localAlbumId } });
		await vi.waitFor(() => expect(groupPage()).toBe(true));
	});

	it('stays on its own page when its files contradict its guess', async () => {
		guessContradicted = true;
		await renderLocal();

		expect(groupPage()).toBe(false);
	});

	it('opens the edition sheet that Check albums asks for there', async () => {
		guessContradicted = true;
		pageUrl = new URL(`http://localhost/album/${localAlbumId}?edition=choose`);
		await renderLocal();

		await vi.waitFor(() => expect(editionSheet.open).toBe(true));
		await expect
			.element(page.getByRole('dialog', { name: 'Edition of Daylight Hours' }))
			.toBeVisible();
		expect(groupPage()).toBe(false);
	});
});

describe('the reads of a cold album page', () => {
	const lower = [
		'GET /api/v3/albums/{album_id}/more-by-artist',
		'GET /api/v3/albums/{album_id}/similar',
		'GET /api/v3/albums/{album_id}/about',
		'GET /api/v3/albums/{album_id}/plugin-details'
	] as const;

	it('asks each read once, and the panels below the fold only as they near view', async () => {
		await shortScreen();
		await setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus('user-1'), {
			download_client: false,
			jellyfin: false,
			lastfm: true,
			library: true,
			listenbrainz: false,
			localfiles: true,
			navidrome: true,
			plex: false,
			youtube: false,
			youtube_api: false
		});
		// Answers stay fresh as long as in the app, so a read asked twice is the page's.
		const client = new QueryClient({
			defaultOptions: {
				queries: { retry: false, refetchOnWindowFocus: false, staleTime: STALE_DEFAULT }
			}
		});
		await renderWithQuery(AlbumRoute, { data: { albumId } }, { client });
		await expect.element(trackRow('Ambrosia')).toBeVisible();

		expect(api.calls('GET /api/v3/library/albums/{id}')).toHaveLength(0);
		for (const route of lower) expect(api.calls(route), route).toHaveLength(0);

		await scrollTo(page.getByText('More by Lumen'));
		await vi.waitFor(() => {
			for (const route of lower) expect(api.calls(route), route).toHaveLength(1);
		});

		expect(api.calls('GET /api/v3/library/albums/{id}')).toHaveLength(0);
		expect(api.calls('GET /api/v3/library/albums/{album_id}/history')).toHaveLength(0);
		expect(api.calls('GET /api/v3/youtube/link/{album_id}')).toHaveLength(0);
		expect(api.calls('GET /api/v3/youtube/track-links/{album_id}')).toHaveLength(0);
		const reads = api
			.calls()
			.filter((call) => call.method === 'GET')
			.map((call) => `${call.url.pathname}${call.url.search}`);
		expect(reads.filter((read, i) => reads.indexOf(read) !== i)).toEqual([]);
	});
});

describe('empty copies and forgetting an empty album', () => {
	const forgetRoute = 'POST /api/v3/library/albums/{id}/forget' as const;
	const liveCopyId = 'local-album-live';

	function emptyCopy(overrides: Partial<RouteData<'GET /api/v3/library/albums/{id}'>> = {}) {
		return {
			...localAlbum(),
			id: localAlbumId,
			track_count: 0,
			total_duration_seconds: 0,
			total_size_bytes: 0,
			format: null,
			row_revision: 7,
			listing_revision: 2,
			can_forget: true,
			...overrides
		};
	}

	function liveCopy() {
		return {
			...localAlbum(),
			id: liveCopyId,
			track_count: 4,
			format: 'flac',
			can_forget: false
		};
	}

	it('hides a 0-track copy from Copies in your library', async () => {
		const secondLiveId = 'local-album-live-2';
		status = (id) => ({
			album_id: id === albumId ? liveCopyId : id,
			in_library: true,
			place: 'yours',
			track_count: 4,
			tracks: []
		});
		api.use({
			'GET /api/v3/library/albums/{id}': ({ params }) =>
				params.id === liveCopyId
					? { ...liveCopy(), title: 'Daylight Hours (FLAC)' }
					: params.id === localAlbumId
						? emptyCopy({ title: 'Daylight Hours (Empty)' })
						: apiError(404, 'NOT_FOUND', 'Unknown album'),
			'GET /api/v3/library/albums/{id}/copies': {
				items: [emptyCopy({ title: 'Daylight Hours (Empty)' })],
				total: 1,
				next: null
			}
		});

		const firstView = await renderPage(albumId);
		await expect.element(page.getByText('In your library').first()).toBeVisible();
		await vi.waitFor(() => {
			expect(api.calls('GET /api/v3/library/albums/{id}').length).toBeGreaterThanOrEqual(1);
			expect(api.calls('GET /api/v3/library/albums/{id}/copies').length).toBeGreaterThanOrEqual(1);
			expect(firstView.client.isFetching()).toBe(0);
		});
		await expect
			.element(page.getByRole('region', { name: 'Copies in your library' }))
			.not.toBeInTheDocument();
		firstView.unmount();

		// Positive case: 2 live copies + 1 empty copy renders only the 2 live copies.
		api.use({
			'GET /api/v3/library/albums/{id}/copies': {
				items: [
					{ ...liveCopy(), id: secondLiveId, title: 'Daylight Hours (MP3)', format: 'mp3' },
					emptyCopy({ title: 'Daylight Hours (Empty)' })
				],
				total: 2,
				next: null
			}
		});
		const secondView = await renderPage(albumId);
		const copiesSection = page.getByRole('region', { name: 'Copies in your library' });
		await expect.element(copiesSection).toBeVisible();
		await expect.element(copiesSection.getByText('Daylight Hours (FLAC)')).toBeVisible();
		await expect.element(copiesSection.getByText('Daylight Hours (MP3)')).toBeVisible();
		await expect.element(copiesSection.getByText('Daylight Hours (Empty)')).not.toBeInTheDocument();
		secondView.unmount();
	});

	it('keeps an empty duplicate open by its local id with EmptyCopyNote and live copy link', async () => {
		status = (id) => ({
			album_id: id === localAlbumId ? localAlbumId : liveCopyId,
			in_library: id !== localAlbumId,
			place: id !== localAlbumId ? 'yours' : 'not_held',
			track_count: id === localAlbumId ? 0 : 4,
			tracks: []
		});
		api.use({
			'GET /api/v3/library/albums/{id}': ({ params }) =>
				params.id === localAlbumId
					? emptyCopy()
					: params.id === liveCopyId
						? liveCopy()
						: apiError(404, 'NOT_FOUND', 'Unknown album'),
			'GET /api/v3/library/albums/{id}/tracks': {
				items: [],
				total: 0,
				offset: 0,
				limit: 100,
				verified_track_ids: []
			},
			'GET /api/v3/library/albums': { items: [], total: 0, next: null },
			'GET /api/v3/library/albums/{id}/copies': {
				items: [liveCopy()],
				total: 1,
				next: null
			},
			[forgetRoute]: { id: localAlbumId, forgotten_track_ids: ['file-0'] }
		});

		await renderWithQuery(AlbumRoute, { data: { albumId: localAlbumId } });
		await expect.element(page.getByText('This copy has no files')).toBeVisible();
		const liveLink = page.getByRole('link', { name: /Open live copy \(FLAC · 4 tracks\)/ });
		await expect.element(liveLink).toBeVisible();
		await expect.element(liveLink).toHaveAttribute('href', `/album/${albumId}`);
		expect(h.goto).not.toHaveBeenCalled();

		const forgetBtn = page.getByRole('button', { name: 'Forget empty copy' });
		await expect.element(forgetBtn).toBeVisible();
		await forgetBtn.click();

		const dialog = page.getByRole('dialog');
		await expect
			.element(dialog)
			.toHaveTextContent('Any hearts or ratings on this copy move to your live copy.');
		await dialog.getByRole('button', { name: 'Forget album' }).click();

		await vi.waitFor(() => expect(api.calls(forgetRoute)).toHaveLength(1));
		expect(api.calls(forgetRoute)[0].params.id).toBe(localAlbumId);
		expect(api.calls(forgetRoute)[0].body).toEqual({
			expected_revision: 7,
			expected_listing_revision: 2
		});
		await vi.waitFor(() =>
			expect(
				h.goto.mock.calls.some(
					([dest]) => typeof dest === 'string' && dest.endsWith(`/album/${albumId}`)
				)
			).toBe(true)
		);
	});

	it('redirects a solo empty album to its release group where admin can forget it from the menu', async () => {
		status = () => ({
			album_id: localAlbumId,
			in_library: false,
			place: 'not_held',
			track_count: 0,
			tracks: []
		});
		api.use({
			'GET /api/v3/library/albums/{id}': ({ params }) =>
				params.id === localAlbumId ? emptyCopy() : apiError(404, 'NOT_FOUND', 'Unknown album'),
			'GET /api/v3/library/albums/{id}/copies': { items: [], total: 0, next: null },
			[forgetRoute]: { id: localAlbumId, forgotten_track_ids: ['file-0'] }
		});

		const routeView = await renderWithQuery(AlbumRoute, { data: { albumId: localAlbumId } });
		await vi.waitFor(() =>
			expect(
				h.goto.mock.calls.some(
					([dest]) => typeof dest === 'string' && dest.endsWith(`/album/${albumId}`)
				)
			).toBe(true)
		);
		routeView.unmount();

		const shown = vi.spyOn(toastStore, 'show');
		const view = await renderPage(albumId);
		try {
			await expect.element(page.getByText('No files')).toBeVisible();
			await page.getByLabelText('More album actions').click();
			await page.getByRole('menuitem', { name: 'Forget album...' }).click();
			await expect
				.element(page.getByRole('dialog'))
				.toHaveTextContent('Files on disk and play history are untouched.');
			await page.getByRole('dialog').getByRole('button', { name: 'Forget album' }).click();

			await vi.waitFor(() => expect(api.calls(forgetRoute)).toHaveLength(1));
			expect(api.calls(forgetRoute)[0].params.id).toBe(localAlbumId);
			expect(api.calls(forgetRoute)[0].body).toEqual({
				expected_revision: 7,
				expected_listing_revision: 2
			});
			expect(shown).toHaveBeenCalledWith(expect.objectContaining({ message: 'Album forgotten' }));
		} finally {
			shown.mockRestore();
			view.unmount();
		}
	});

	it('refetches album detail and shows the server message when forget is refused on stale revision', async () => {
		status = () => ({
			album_id: localAlbumId,
			in_library: false,
			place: 'not_held',
			track_count: 0,
			tracks: []
		});
		let detailCalls = 0;
		api.use({
			'GET /api/v3/library/albums/{id}': ({ params }) => {
				if (params.id !== localAlbumId) return apiError(404, 'NOT_FOUND', 'Unknown album');
				detailCalls += 1;
				return emptyCopy({ row_revision: detailCalls === 1 ? 7 : 8 });
			},
			'GET /api/v3/library/albums/{id}/copies': { items: [], total: 0, next: null },
			[forgetRoute]: apiError(
				409,
				'STALE_REVISION',
				'This album changed after you opened it, so nothing was removed.'
			)
		});

		await renderPage(albumId);
		await page.getByLabelText('More album actions').click();
		await page.getByRole('menuitem', { name: 'Forget album...' }).click();
		const beforeDetailCalls = detailCalls;
		await page.getByRole('dialog').getByRole('button', { name: 'Forget album' }).click();

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('This album changed after you opened it, so nothing was removed.');
		await vi.waitFor(() => expect(detailCalls).toBeGreaterThan(beforeDetailCalls));
		await expect.element(page.getByRole('dialog')).toBeVisible();
	});
});

describe('per-copy album switcher and admin merge', () => {
	const copy1Id = 'local-copy-1';
	const copy2Id = 'local-copy-2';

	function makeCopy(
		id: string,
		overrides: Partial<RouteData<'GET /api/v3/library/albums/{id}'>>
	): RouteData<'GET /api/v3/library/albums/{id}'> {
		return {
			...localAlbum(),
			id,
			title: 'Daylight Hours',
			track_count: 1,
			format: 'flac',
			...overrides
		};
	}

	function setupTwoCopies(options: { withPaths?: boolean } = {}): void {
		const withPaths = options.withPaths ?? false;
		const copy1 = makeCopy(copy1Id, {
			expected_track_count: 4,
			release_mbid: 'release-remaster',
			edition_label: '1998 · US · CD',
			sample_track_title: 'Infinite ❤️ Without Fulfillment',
			folder_path: withPaths ? 'Lumen/Daylight Hours' : undefined,
			date_added: 100
		});
		const copy2 = makeCopy(copy2Id, {
			expected_track_count: 6,
			release_mbid: 'release-deluxe-6',
			edition_label: '2018 · US · CD · Deluxe',
			sample_track_title: 'Bonus Finale',
			folder_path: withPaths ? 'Lumen/Daylight Hours (Deluxe)' : undefined,
			date_added: 200
		});
		const copy1Track = {
			...localTrack(0, copy1Id),
			id: 'track-c1',
			relative_path: withPaths
				? 'Lumen/Daylight Hours/01 Infinite Without Fulfillment.flac'
				: undefined
		};
		const copy2Track = {
			...localTrack(0, copy2Id),
			id: 'track-c2',
			title: 'Bonus Finale',
			disc_number: 1,
			track_number: 6,
			relative_path: withPaths ? 'Lumen/Daylight Hours (Deluxe)/06 Bonus Finale.flac' : undefined
		};
		const plan1: Plan = {
			album_id: copy1Id,
			artist_name: 'Lumen',
			title: 'Daylight Hours',
			release_group_mbid: albumId,
			release_mbid: 'release-remaster',
			identity_revision: 1,
			is_current: true,
			same_album: true,
			edition: {
				title: 'Daylight Hours',
				disambiguation: null,
				date: '1998-07-07',
				country: 'US',
				disc_count: 2,
				video_discs: [],
				track_count: 4,
				formats: ['CD']
			},
			kept_count: 1,
			missing_count: 3,
			other_version_count: 0,
			unowned_count: 3,
			duplicate_count: 0,
			extra_count: 0,
			files: [
				{
					local_track_id: 'track-c1',
					title: 'Infinite ❤️ Without Fulfillment',
					disc_number: 1,
					track_number: 1,
					edition_disc_number: 1,
					edition_position: 1,
					fate: 'keep',
					length_ms: 95327,
					match_written: false,
					matched_by_hand: false,
					note: null
				}
			],
			tracks: songs.map(([disc, position, title, length], i) => ({
				disc_number: disc,
				position,
				title,
				length_ms: length,
				local_track_id: i === 0 ? 'track-c1' : null,
				recording_mbid: `rec-1-${i}`,
				release_track_mbid: `rt-1-${i}`
			}))
		};
		const deluxeSongs: [number, number, string, number][] = [
			[1, 1, 'Deluxe Intro', 90000],
			[1, 2, 'Deluxe Two', 180000],
			[1, 3, 'Deluxe Three', 190000],
			[1, 4, 'Deluxe Four', 200000],
			[1, 5, 'Deluxe Five', 210000],
			[1, 6, 'Bonus Finale', 240000]
		];
		const plan2: Plan = {
			album_id: copy2Id,
			artist_name: 'Lumen',
			title: 'Daylight Hours',
			release_group_mbid: albumId,
			release_mbid: 'release-deluxe-6',
			identity_revision: 2,
			is_current: true,
			same_album: true,
			edition: {
				title: 'Daylight Hours',
				disambiguation: 'Deluxe',
				date: '2018-07-07',
				country: 'US',
				disc_count: 1,
				video_discs: [],
				track_count: 6,
				formats: ['CD']
			},
			kept_count: 1,
			missing_count: 5,
			other_version_count: 0,
			unowned_count: 5,
			duplicate_count: 0,
			extra_count: 0,
			files: [
				{
					local_track_id: 'track-c2',
					title: 'Bonus Finale',
					disc_number: 1,
					track_number: 6,
					edition_disc_number: 1,
					edition_position: 6,
					fate: 'keep',
					length_ms: 240000,
					match_written: false,
					matched_by_hand: false,
					note: null
				}
			],
			tracks: deluxeSongs.map(([disc, position, title, length], i) => ({
				disc_number: disc,
				position,
				title,
				length_ms: length,
				local_track_id: i === 5 ? 'track-c2' : null,
				recording_mbid: `rec-2-${i}`,
				release_track_mbid: `rt-2-${i}`
			}))
		};

		status = (id) => {
			if (id === copy2Id) {
				return {
					album_id: copy2Id,
					in_library: true,
					place: 'yours',
					track_count: 1,
					tracks: [{ ...copy2Track, below_cutoff: false, current_tier: 'lossless' }]
				};
			}
			return {
				album_id: copy1Id,
				in_library: true,
				place: 'yours',
				track_count: 1,
				tracks: [{ ...copy1Track, below_cutoff: false, current_tier: 'lossless' }]
			};
		};
		api.use({
			'GET /api/v3/library/albums/{id}': ({ params }) =>
				params.id === copy1Id
					? copy1
					: params.id === copy2Id
						? copy2
						: apiError(404, 'NOT_FOUND', 'Unknown album'),
			'GET /api/v3/library/albums/{id}/copies': ({ params }) => ({
				items: params.id === copy1Id ? [copy2] : [copy1],
				total: 1,
				next: null
			}),
			'GET /api/v3/library/albums/match/{mbid}': ({ params }) => ({
				items: params.mbid === copy2Id ? [copy2Track] : [copy1Track],
				total: 1,
				offset: 0,
				limit: 500,
				verified_track_ids: []
			}),
			'GET /api/v3/library/albums/{album_id}/edition': ({ params }) => ({
				album_id: params.album_id,
				candidates: [],
				edition_kind: 'release',
				files_by_itself: true,
				keeps_own_tags: false,
				identifying: false,
				identity_revision: params.album_id === copy2Id ? 2 : 1,
				placing: null,
				reason: { code: 'CHOSEN', message: '', action: '' },
				release_mbid: params.album_id === copy2Id ? 'release-deluxe-6' : 'release-remaster',
				release_group_mbid: albumId,
				state: 'chosen',
				undo_available: false,
				writing: false,
				disputed_tracks: [],
				looks_wrong: false,
				looks_wrong_count: 0
			}),
			'GET /api/v3/library/albums/{album_id}/edition/plan': ({ params }) =>
				params.album_id === copy2Id ? plan2 : plan1
		});
		h.goto.mockImplementation((to: unknown) => {
			if (typeof to === 'string') {
				pageUrl = new URL(to, 'http://localhost');
			} else if (to instanceof URL) {
				pageUrl = new URL(to.toString());
			}
		});
	}

	it('switches tracks, edition plate, and Viewing badge in place when clicking copy #2', async () => {
		setupTwoCopies();
		pageUrl = new URL(`http://localhost/album/${albumId}`);
		await renderPage(albumId);

		const copiesSection = page.getByRole('region', { name: 'Copies in your library' });
		await expect.element(copiesSection).toBeVisible();
		await expect.element(copiesSection.getByText('1998 · US · CD')).toBeVisible();
		await expect.element(copiesSection.getByText('2018 · US · CD · Deluxe')).toBeVisible();
		await expect.element(copiesSection.getByText('Bonus Finale')).toBeVisible();
		await expect.element(page.getByText('4 tracks', { exact: true })).toBeVisible();

		const copy2Card = copiesSection.getByRole('link', { name: /2018 · US · CD · Deluxe/ });
		await expect.element(copy2Card).toHaveAttribute('href', `/album/${albumId}?copy=${copy2Id}`);
		await copy2Card.click();

		await expect.element(copy2Card.getByText('Viewing')).toBeVisible();
		await expect.element(page.getByText('6 tracks', { exact: true })).toBeVisible();
		await expect.element(trackRow('Bonus Finale')).toBeVisible();
		await expect.element(page.getByRole('button', { name: /^Edition: Deluxe\./ })).toBeVisible();
	});

	it('exposes Merge copies and grouping menu actions to admins and pre-lists siblings', async () => {
		setupTwoCopies();
		pageUrl = new URL(`http://localhost/album/${albumId}`);
		await renderPage(albumId);

		const copiesSection = page.getByRole('region', { name: 'Copies in your library' });
		await expect
			.element(copiesSection.getByRole('button', { name: 'Merge copies...' }))
			.toBeVisible();

		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Merge with another album...' }))
			.toBeVisible();
		await expect.element(page.getByRole('menuitem', { name: 'Split album...' })).toBeVisible();
		await expect.element(page.getByRole('menuitem', { name: 'Move tracks...' })).toBeVisible();
		await expect
			.element(page.getByRole('menuitem', { name: 'Reset manual grouping...' }))
			.toBeVisible();
		await page.getByRole('menuitem', { name: 'Merge with another album...' }).click();

		const dialog = page.getByRole('dialog');
		await expect.element(dialog).toBeVisible();
		await expect.element(dialog.getByText('Other copies of this album')).toBeVisible();
		await expect
			.element(dialog.getByRole('radio', { name: /2018 · US · CD · Deluxe/ }))
			.toBeChecked();
	});

	it('renders folder_path on copy cards when present, omits it when absent, and toggles File details from the 3-dot menu', async () => {
		setupTwoCopies({ withPaths: true });
		pageUrl = new URL(`http://localhost/album/${albumId}`);
		const withPathsView = await renderPage(albumId);

		const copiesSection = page.getByRole('region', { name: 'Copies in your library' });
		await expect
			.element(copiesSection.getByText('Lumen/Daylight Hours', { exact: true }))
			.toBeVisible();
		await expect
			.element(copiesSection.getByText('Lumen/Daylight Hours (Deluxe)', { exact: true }))
			.toBeVisible();

		const trackPath = 'Lumen/Daylight Hours/01 Infinite Without Fulfillment.flac';
		await expect.element(page.getByText(trackPath)).not.toBeInTheDocument();
		await trackRow('Infinite ❤️ Without Fulfillment').getByLabelText('More actions').click();
		await page.getByRole('menuitem', { name: 'File details' }).click();
		await expect.element(page.getByText(trackPath)).toBeVisible();

		await trackRow('Infinite ❤️ Without Fulfillment').getByLabelText('More actions').click();
		await page.getByRole('menuitem', { name: 'Hide file details' }).click();
		await expect.element(page.getByText(trackPath)).not.toBeInTheDocument();
		withPathsView.unmount();

		signIn('user');
		setupTwoCopies({ withPaths: false });
		await renderPage(albumId);
		const userCopies = page.getByRole('region', { name: 'Copies in your library' });
		await expect.element(userCopies).toBeVisible();
		await expect
			.element(userCopies.getByText('Lumen/Daylight Hours', { exact: true }))
			.not.toBeInTheDocument();
	});

	it('redirects a live matched local album id to its release group preserving ?copy=', async () => {
		setupTwoCopies();
		pageUrl = new URL(`http://localhost/album/${copy2Id}`);
		await renderWithQuery(AlbumRoute, { data: { albumId: copy2Id } });

		await vi.waitFor(() =>
			expect(
				h.goto.mock.calls.some(
					([dest]) => typeof dest === 'string' && dest === `/album/${albumId}?copy=${copy2Id}`
				)
			).toBe(true)
		);
	});

	it('shows Organize this album to admins on a live copy and hides it for keeps_own_tags or non-admins', async () => {
		setupTwoCopies();
		pageUrl = new URL(`http://localhost/album/${albumId}`);
		const adminView = await renderPage(albumId);

		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Organize this album...' }))
			.toBeVisible();
		await expect.element(page.getByRole('menuitem', { name: 'Edit genres...' })).toBeVisible();
		adminView.unmount();

		api.use({
			'GET /api/v3/library/albums/{album_id}/edition': ({ params }) => ({
				album_id: params.album_id,
				candidates: [],
				edition_kind: 'none',
				files_by_itself: false,
				keeps_own_tags: true,
				identifying: false,
				identity_revision: 0,
				placing: null,
				reason: { code: 'FOLDER_KEEPS_TAGS', message: 'Folder keeps its own tags.', action: '' },
				release_mbid: null,
				release_group_mbid: albumId,
				state: 'unidentified',
				undo_available: false,
				writing: false,
				disputed_tracks: [],
				looks_wrong: false,
				looks_wrong_count: 0
			})
		});
		const keptView = await renderPage(albumId);
		await expect
			.element(page.getByText('Folder keeps its own tags', { exact: true }))
			.toBeVisible();
		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Organize this album...' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('menuitem', { name: 'Edit genres...' }))
			.not.toBeInTheDocument();
		keptView.unmount();

		signInAs('trusted', {
			id: 'user-2',
			display_name: 'Trusted',
			username: 'trusted',
			username_display: 'Trusted'
		});
		api.use({
			'GET /api/v3/library/albums/{album_id}/edition': ({ params }) => ({
				album_id: params.album_id,
				candidates: [],
				edition_kind: 'none',
				files_by_itself: false,
				keeps_own_tags: false,
				identifying: false,
				identity_revision: 0,
				placing: null,
				reason: { code: 'UNIDENTIFIED', message: 'Not matched yet.', action: '' },
				release_mbid: null,
				release_group_mbid: albumId,
				state: 'unidentified',
				undo_available: false,
				writing: false,
				disputed_tracks: [],
				looks_wrong: false,
				looks_wrong_count: 0
			})
		});
		await renderPage(albumId);
		await page.getByLabelText('More album actions').click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Organize this album...' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('menuitem', { name: 'Edit genres...' }))
			.not.toBeInTheDocument();
	});
});

describe('album about card', () => {
	const aboutRoute = 'GET /api/v3/albums/{album_id}/about' as const;

	it('shows Wikipedia summary, attribution link, and genre tag pills', async () => {
		api.use({
			[aboutRoute]: {
				summary: 'Daylight Hours is the second studio album by Lumen.',
				source_url: 'https://en.wikipedia.org/wiki/Daylight_Hours',
				tags: ['dream pop', 'shoegaze']
			}
		});
		await renderPage();

		const aboutRegion = page.getByRole('region', { name: 'About' });
		await expect.element(aboutRegion).toBeVisible();
		await expect
			.element(aboutRegion.getByText('Daylight Hours is the second studio album by Lumen.'))
			.toBeVisible();
		const wikiLink = aboutRegion.getByRole('link', { name: 'Wikipedia' });
		await expect
			.element(wikiLink)
			.toHaveAttribute('href', 'https://en.wikipedia.org/wiki/Daylight_Hours');
		await expect.element(wikiLink).toHaveAttribute('target', '_blank');
		await expect.element(wikiLink).toHaveAttribute('rel', 'noopener noreferrer');

		const tagLink = aboutRegion.getByRole('link', { name: 'dream pop' });
		await expect.element(tagLink).toBeVisible();
		await expect.element(tagLink).toHaveAttribute('href', '/genre?name=dream%20pop');
		await expect.element(aboutRegion.getByRole('link', { name: 'shoegaze' })).toBeVisible();
	});

	it('hides cleanly when about returns no summary or tags', async () => {
		api.use({
			[aboutRoute]: { summary: null, source_url: null, tags: [] }
		});
		await renderPage();

		await vi.waitFor(() => expect(api.calls(aboutRoute).length).toBeGreaterThan(0));
		await expect.element(page.getByRole('region', { name: 'About' })).not.toBeInTheDocument();
	});

	it('suppresses duplicate plugin notes and tags already covered by about', async () => {
		api.use({
			[aboutRoute]: {
				summary: 'Wikipedia album overview.',
				source_url: 'https://en.wikipedia.org/wiki/Daylight_Hours',
				tags: ['Dream Pop']
			},
			'GET /api/v3/albums/{album_id}/plugin-details': {
				biography: 'Plugin biography that should stay hidden.',
				links: [],
				tags: ['dream pop', 'ambient']
			}
		});
		await renderPage();

		const pluginRegion = page.getByRole('region', { name: 'From plugins' });
		await expect.element(pluginRegion).toBeVisible();
		await expect.element(pluginRegion.getByText('ambient', { exact: true })).toBeVisible();
		await expect
			.element(pluginRegion.getByText('Plugin biography that should stay hidden.'))
			.not.toBeInTheDocument();
		await expect
			.element(pluginRegion.getByText('dream pop', { exact: true }))
			.not.toBeInTheDocument();
	});
});

describe('track requests, video discs, and album cards', () => {
	it('sends the displayed selected edition when requesting a missing track', async () => {
		const requestTrackRoute = 'POST /api/v3/requests/tracks' as const;
		await setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus('user-1'), {
			download_client: true,
			jellyfin: false,
			lastfm: false,
			library: true,
			listenbrainz: false,
			localfiles: false,
			navidrome: false,
			plex: false,
			youtube: false,
			youtube_api: false
		});
		api.use({
			'GET /api/v3/albums/{album_id}/tracks': {
				tracks: [
					{
						position: 1,
						disc_number: 1,
						title: 'Matched By MBID',
						length: 100_000,
						recording_id: 'rec-1'
					},
					{
						position: 2,
						disc_number: 1,
						title: 'Matched By Position',
						length: 100_000,
						recording_id: 'rec-2'
					},
					{
						position: 3,
						disc_number: 1,
						title: 'Genuinely Missing',
						length: 100_000,
						recording_id: 'rec-3'
					}
				],
				total_tracks: 3,
				total_length: 300_000,
				selected_release_mbid: 'release-20'
			},
			'GET /api/v3/library/albums/match/{mbid}': {
				items: [],
				total: 0,
				offset: 0,
				limit: 500,
				verified_track_ids: []
			},
			'GET /api/v3/downloads/tasks': {
				items: [],
				page: 1,
				page_size: 100,
				total: 0,
				has_more: false,
				retry_ladder_minutes: []
			},
			[requestTrackRoute]: {
				status: 'pending',
				task_id: 'task-1'
			}
		});
		status = (id) =>
			id === albumId
				? {
						album_id: localAlbumId,
						in_library: true,
						place: 'yours',
						track_count: 2,
						tracks: [
							{
								...localTrack(0, localAlbumId),
								id: 'a',
								recording_mbid: 'rec-1',
								track_number: 1,
								artist_id: 'artist-1',
								album_artist_id: 'artist-1',
								release_group_mbid: albumId,
								artist_mbid: null,
								album_artist_mbid: null,
								year: null,
								genre: null,
								bit_rate: null,
								sample_rate: null,
								bit_depth: null,
								channels: null,
								date_added: 1,
								current_tier: 'lossless',
								below_cutoff: false
							},
							{
								...localTrack(1, localAlbumId),
								id: 'b',
								recording_mbid: null,
								track_number: 2,
								artist_id: 'artist-1',
								album_artist_id: 'artist-1',
								release_group_mbid: albumId,
								artist_mbid: null,
								album_artist_mbid: null,
								year: null,
								genre: null,
								bit_rate: null,
								sample_rate: null,
								bit_depth: null,
								channels: null,
								date_added: 1,
								current_tier: 'lossless',
								below_cutoff: false
							}
						]
					}
				: notHeld(id);

		await renderPage();
		const requestButtons = page.getByRole('button', { name: 'Request this track' });
		await expect.element(requestButtons).toBeVisible();
		expect(requestButtons.elements()).toHaveLength(1);
		await requestButtons.click();

		await expect.poll(() => api.calls(requestTrackRoute).length).toBe(1);
		expect(api.calls(requestTrackRoute)[0]?.body).toMatchObject({
			recording_mbid: 'rec-3',
			release_group_mbid: albumId,
			release_mbid: 'release-20'
		});
	});

	it("lists a CD + DVD edition's DVD dimmed and not counted, with no Missing badge or request action", async () => {
		status = (id) =>
			id === albumId
				? { album_id: localAlbumId, in_library: true, place: 'yours', track_count: 0, tracks: [] }
				: notHeld(id);
		plan = {
			album_id: localAlbumId,
			artist_name: 'Lumen',
			title: 'Daylight Hours',
			release_group_mbid: albumId,
			release_mbid: 'release-cd-dvd',
			identity_revision: 0,
			is_current: true,
			same_album: true,
			edition: {
				title: 'Daylight Hours',
				disc_count: 2,
				track_count: 1,
				video_discs: [{ disc_number: 2, format: 'DVD-Video' }],
				formats: ['CD', 'DVD-Video']
			},
			kept_count: 0,
			missing_count: 1,
			other_version_count: 0,
			unowned_count: 1,
			duplicate_count: 0,
			extra_count: 0,
			files: [],
			tracks: [
				{
					disc_number: 1,
					position: 1,
					title: 'Opener',
					length_ms: 200_000,
					local_track_id: null,
					recording_mbid: 'rec-cd',
					release_track_mbid: 'rt-1'
				},
				{
					disc_number: 2,
					position: 1,
					title: 'Video One',
					length_ms: null,
					local_track_id: null,
					recording_mbid: 'rec-v1',
					release_track_mbid: 'rt-2'
				},
				{
					disc_number: 2,
					position: 2,
					title: 'Video Two',
					length_ms: null,
					local_track_id: null,
					recording_mbid: 'rec-v2',
					release_track_mbid: 'rt-3'
				}
			]
		};

		await renderPage();

		await expect.element(page.getByText('Disc 2 · DVD-Video · not counted')).toBeVisible();
		await expect.element(page.getByText('Video Two')).toBeVisible();
		expect(page.getByText('Missing', { exact: true }).elements()).toHaveLength(1);
		expect(page.getByRole('button', { name: 'Request this track' }).elements()).toHaveLength(1);
	});

	it('offers the album card request with no download source set up, since the request waits for one', async () => {
		const album: Album = {
			title: 'OK Computer',
			artist: 'Radiohead',
			year: 1997,
			musicbrainz_id: 'b1392450-e666-3926-a536-22c65f834433',
			in_library: false,
			requested: false
		} as Album;
		await renderWithQuery(AlbumCard, { album });

		await expect
			.element(page.getByRole('button', { name: 'Request OK Computer' }))
			.toBeInTheDocument();
	});

	it('fires MusicBrainz basic read in parallel with library status without duplicate GETs', async () => {
		const statusGate = Promise.withResolvers<Status>();
		api.use({
			'GET /api/v3/library/albums/{id}/status': () => statusGate.promise
		});
		await renderWithQuery(AlbumRoute, { data: { albumId } });

		// Basic read starts while library status is still pending.
		await vi.waitFor(() => {
			expect(api.calls('GET /api/v3/albums/{album_id}/basic')).toHaveLength(1);
		});
		expect(api.calls('GET /api/v3/library/albums/{id}/status')).toHaveLength(1);

		statusGate.resolve(notHeld(albumId));
		await expect
			.element(page.getByRole('heading', { name: 'Daylight Hours', level: 1 }))
			.toBeVisible();
		// ProviderAlbumPage hydrates from the shared TanStack cache with zero duplicate GETs.
		expect(api.calls('GET /api/v3/albums/{album_id}/basic')).toHaveLength(1);
	});

	it('skips MusicBrainz basic read for non-MBID ids and known local album UUID links', async () => {
		const nonMbidView = await renderWithQuery(AlbumRoute, { data: { albumId: localAlbumId } });
		await vi.waitFor(() => {
			expect(api.calls('GET /api/v3/library/albums/{id}/status')).toHaveLength(1);
		});
		expect(api.calls('GET /api/v3/albums/{album_id}/basic')).toHaveLength(0);
		nonMbidView.unmount();

		const localUuid = '8a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d';
		localAlbumHref(localUuid);
		const statusGate = Promise.withResolvers<Status>();
		api.use({
			'GET /api/v3/library/albums/{id}/status': () => statusGate.promise
		});
		await renderWithQuery(AlbumRoute, { data: { albumId: localUuid } });
		await vi.waitFor(() => {
			expect(
				api.calls('GET /api/v3/library/albums/{id}/status').some((c) => c.params.id === localUuid)
			).toBe(true);
		});
		expect(api.calls('GET /api/v3/albums/{album_id}/basic')).toHaveLength(0);
	});

	it('wires cover picker, cover_version, automatic-edition undo, and tech receipt on matched albums', async () => {
		const undoRoute = 'POST /api/v3/library/albums/{album_id}/undo-automatic-edition' as const;
		const matchedTrack = {
			...localTrack(0, localAlbumId),
			bit_depth: 24,
			sample_rate: 96000,
			below_cutoff: false,
			current_tier: 'lossless'
		};
		let undone = false;
		const autoEdition: RouteData<'GET /api/v3/library/albums/{album_id}/edition'> = {
			album_id: localAlbumId,
			candidates: [],
			edition_kind: 'release',
			files_by_itself: true,
			keeps_own_tags: false,
			identifying: false,
			identity_revision: 5,
			placing: null,
			reason: { code: 'SUPPORTED', message: 'Matched automatically.', action: '' },
			release_mbid: 'release-remaster',
			release_group_mbid: albumId,
			state: 'confirmed',
			undo_available: false,
			automatic_undo: {
				expected_album_revision: 2,
				expected_identity_revision: 5
			},
			writing: false,
			disputed_tracks: [],
			looks_wrong: false,
			looks_wrong_count: 0
		};

		status = () => ({
			album_id: localAlbumId,
			in_library: true,
			place: 'yours',
			track_count: 1,
			tracks: [matchedTrack]
		});
		api.use({
			'GET /api/v3/library/albums/{id}': () => ({
				...localAlbum(),
				format: 'flac',
				track_count: 1,
				cover_available: true,
				cover_version: 7,
				release_mbid: 'release-remaster'
			}),
			'GET /api/v3/library/tracks/{id}/loudness': { album_gain_db: -9.8 },
			'GET /api/v3/library/albums/{album_id}/edition': () =>
				undone ? { ...autoEdition, automatic_undo: undefined } : autoEdition,
			'GET /api/v3/library/albums/{id}/cover-candidates': {
				album_id: localAlbumId,
				active: {
					source: 'manual',
					is_manual: true,
					cover_version: 7,
					content_hash: 'manual-7',
					width: 1000,
					height: 1000,
					format: 'PNG',
					byte_size: 204_800,
					locator_label: null
				},
				embedded: [],
				folder: [],
				archive_status: 'empty',
				archive: []
			},
			'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
			[undoRoute]: () => {
				undone = true;
				return {
					local_album_id: localAlbumId,
					outcome: 'cleared_to_review',
					review_id: 'review-1'
				};
			}
		});

		// Curator sees tech receipt, cover_version v=7, and Choose cover... (without Organize or automatic undo).
		signInAs('trusted');
		const curatorView = await renderPage();
		const heroImg = page.getByAltText('Album cover for Daylight Hours by Lumen');
		await expect.element(heroImg).toHaveAttribute('src', expect.stringContaining('v=7'));
		const strip = page.getByLabelText('Audio specifications');
		await expect.element(strip).toBeVisible();
		await expect.element(strip).toHaveTextContent('FLAC');
		await expect.element(strip).toHaveTextContent('24-bit / 96 kHz');
		await expect.element(strip).toHaveTextContent('-8.2 LUFS');
		expect(api.calls('GET /api/v3/library/tracks/{id}/loudness')).toHaveLength(1);
		expect(page.getByText('MATCHED AUTOMATICALLY').elements()).toHaveLength(0);

		await page.getByLabelText('More album actions').click();
		await page.getByRole('menuitem', { name: 'Choose cover...' }).click();
		await expect.element(page.getByRole('heading', { name: 'Choose cover' })).toBeVisible();
		expect(page.getByRole('button', { name: 'Open Organize...' }).elements()).toHaveLength(0);
		curatorView.unmount();

		// Admin sees Open Organize... inside cover picker and the torn-paper automatic-edition undo strip.
		signInAs('admin');
		await renderPage();
		await expect.element(page.getByText('MATCHED AUTOMATICALLY')).toBeVisible();
		await page.getByRole('button', { name: 'Undo match' }).click();
		await vi.waitFor(() => expect(api.calls(undoRoute)).toHaveLength(1));
		expect(api.calls(undoRoute)[0].body).toEqual({
			expected_album_revision: 2,
			expected_identity_revision: 5
		});
		await page.getByLabelText('More album actions').click();
		await page.getByRole('menuitem', { name: 'Choose cover...' }).click();
		await expect.element(page.getByRole('button', { name: 'Open Organize...' })).toBeVisible();
	});
});

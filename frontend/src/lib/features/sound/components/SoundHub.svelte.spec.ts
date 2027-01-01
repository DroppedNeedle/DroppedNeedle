import { QueryClient } from '@tanstack/svelte-query';
import { tick } from 'svelte';
import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import { CURATED_SOUND_TAGS } from '$lib/features/library/state/rules/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { SoundQueryKeyFactory } from '$lib/queries/featureKeys';
import { watchAnswers } from '$lib/queries/watchAnswers';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { testGoto, testPage } from '$lib/test/page.svelte';
import { renderWithQuery } from '$lib/test/render';
import SoundHub from './SoundHub.svelte';

type StatusData = RouteData<'GET /api/v3/sound/status'>;
type MapData = RouteData<'GET /api/v3/sound/map'>;
type ClockData = RouteData<'GET /api/v3/sound/clock'>;
type TagsData = RouteData<'GET /api/v3/sound/tags'>;
type TagTracksData = RouteData<'GET /api/v3/sound/tags/tracks'>;

const READY_STATUS: StatusData = {
	enabled: true,
	paused: false,
	is_indexing: false,
	state: 'ready',
	analysed_count: 140,
	remaining_count: 0,
	total_tracks: 140,
	albums_mapped: 18,
	model_label: 'MSD MusiCNN'
};

const MAP_DATA: MapData = {
	album_ids: ['al-1', 'al-2', 'al-3', 'al-4', 'al-5'],
	xs: [10000, 22000, 34000, 46000, 56000],
	ys: [12000, 25000, 38000, 20000, 52000],
	primary_tags: [0, 9, 11, 2, 0],
	curated_masks: [1 | (1 << 9), 1 << 9, 1 << 11, 1 << 2, 1],
	artist_groups: [0, 1, 2, 1, 0],
	track_counts: [10, 8, 12, 9, 11],
	release_years: [2018, 2020, 2022, 1998, 2024],
	album_dr_scores: [11.2, 8.4, 6.1, 12.5, null],
	user_play_counts: [12, 3, 0, 5, 0],
	user_last_played_at: [1_700_000_000_000, 1_690_000_000_000, null, 1_680_000_000_000, null],
	tag_labels: [
		'Mellow',
		'Chill',
		'Ambient',
		'Sad',
		'Happy',
		'Party',
		'Dance',
		'Experimental',
		'Acoustic',
		'Instrumental',
		'Guitar',
		'Electronic'
	],
	regions: [{ label: 'Mellow', slug: 'mellow', x: 18000, y: 18000, album_count: 3 }]
};

const CLOCK_DATA: ClockData = {
	timezone: 'Europe/London',
	current_slot: 'evening',
	hourly_plays: Array.from({ length: 24 }, (_, h) => (h >= 18 && h <= 22 ? 12 : 1)),
	rested_track_count: 2,
	status: {
		state: 'ready',
		shift_summary: 'Evenings lean mellow and ambient compared to midday.'
	},
	slots: [
		{ slot: 'morning', active: false, distinct_tracks: 2, play_count: 3, top_tags: [] },
		{ slot: 'afternoon', active: false, distinct_tracks: 3, play_count: 4, top_tags: [] },
		{
			slot: 'evening',
			active: true,
			distinct_tracks: 14,
			play_count: 38,
			top_tags: ['Mellow', 'Ambient']
		},
		{ slot: 'late_night', active: false, distinct_tracks: 1, play_count: 2, top_tags: [] }
	],
	mixes: [
		{
			id: 'user-1:time:evening',
			name: 'Evening Mix',
			day: '2026-12-24',
			slot: 'evening',
			top_tags: ['Mellow', 'Ambient'],
			tracks: [
				{
					track_id: 'tr-1',
					title: 'Night Drive',
					artist_name: 'Boards of Canada',
					artist_id: 'ar-1',
					album_id: 'al-1',
					album_title: 'Geogaddi',
					art_missing: true,
					disc_number: 1,
					track_number: 1,
					duration_seconds: 240,
					format: 'flac',
					bit_rate: 980,
					sample_rate: 44100,
					channels: 2,
					kind: 'history',
					place: 'yours',
					playable: true
				}
			]
		}
	]
};

function tagsResponse(selectedRaw: string | null): TagsData {
	const selected = (selectedRaw ?? '')
		.split(',')
		.filter((s): s is (typeof CURATED_SOUND_TAGS)[number]['value'] => Boolean(s));
	return {
		selected,
		total_analysed_tracks: 140,
		matching_tracks: selected.length === 0 ? 140 : selected.length === 1 ? 28 : 9,
		tags: CURATED_SOUND_TAGS.map((item) => {
			let count = 0;
			if (item.value === 'mellow') count = selected.includes('instrumental') ? 9 : 28;
			else if (item.value === 'instrumental') count = selected.includes('mellow') ? 9 : 19;
			else if (item.value === 'ambient') count = selected.length === 0 ? 15 : 0;
			return { tag: item.value, slug: item.value, label: item.label, count };
		})
	};
}

const TAG_TRACKS: TagTracksData = {
	tags: ['mellow'],
	tracks: [
		{
			track_id: 'tr-m1',
			title: 'Slow Air',
			artist_name: 'Still Corners',
			artist_id: 'ar-2',
			album_id: 'al-2',
			album_title: 'Slow Air',
			art_missing: true,
			disc_number: 1,
			track_number: 2,
			duration_seconds: 215,
			format: 'flac',
			bit_rate: 940,
			sample_rate: 44100,
			channels: 2,
			place: 'yours',
			playable: true,
			score_pct: 92
		}
	]
};

describe('SoundHub', () => {
	beforeEach(() => {
		testPage.url = new URL('http://localhost/sound');
		testGoto.mockClear();
	});

	afterEach(() => {
		playerStore.stop();
		vi.restoreAllMocks();
	});

	it('shows the Paper Island setup card for admins and a calm note for regular users when off', async () => {
		const offStatus: StatusData = {
			enabled: false,
			paused: false,
			is_indexing: false,
			state: 'off',
			analysed_count: 0,
			remaining_count: 0,
			total_tracks: 512,
			albums_mapped: 0,
			model_label: 'MSD MusiCNN'
		};

		signInAs('admin');
		fakeApi({ 'GET /api/v3/sound/status': offStatus });
		const first = await renderWithQuery(SoundHub, {});
		await expect
			.element(page.getByRole('heading', { name: /Map your library by how it sounds/i }))
			.toBeVisible();
		await expect.element(page.getByText(/512 indexed tracks ready to analyse/i)).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Open Library settings' })).toBeVisible();
		first.unmount();

		signInAs('user');
		fakeApi({ 'GET /api/v3/sound/status': offStatus });
		await renderWithQuery(SoundHub, {});
		await expect
			.element(page.getByText('Sound analysis is turned off on this server.'))
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Open Library settings' }))
			.not.toBeInTheDocument();
	});

	it('shows full warm-up stats at 0 analysed tracks and progressive banner above live tabs once > 0', async () => {
		signInAs('user');
		fakeApi({
			'GET /api/v3/sound/status': {
				enabled: true,
				paused: false,
				is_indexing: true,
				state: 'indexing',
				analysed_count: 0,
				remaining_count: 100,
				total_tracks: 100,
				albums_mapped: 0,
				model_label: 'MSD MusiCNN'
			}
		});
		const warmUp = await renderWithQuery(SoundHub, {});
		await expect.element(page.getByText('Listening to your library')).toBeVisible();
		await expect.element(page.getByRole('progressbar', { name: 'Tracks analysed' })).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Sound Map' })).not.toBeInTheDocument();
		warmUp.unmount();

		fakeApi({
			'GET /api/v3/sound/status': {
				enabled: true,
				paused: false,
				is_indexing: true,
				state: 'indexing',
				analysed_count: 30,
				remaining_count: 70,
				total_tracks: 100,
				albums_mapped: 3,
				model_label: 'MSD MusiCNN'
			},
			'GET /api/v3/sound/map': MAP_DATA,
			'GET /api/v3/sound/tags': ({ query }) => tagsResponse(query.get('selected'))
		});
		await renderWithQuery(SoundHub, {});
		await expect.element(page.getByText(/30 of 100 analysed/i)).toBeVisible();
		await expect.element(page.getByText(/Yields to scans and playback/i)).toBeVisible();
		// Map tab below 5-album floor shows calm unlock note while Sound Tags works live.
		await expect.element(page.getByText(/at least 5 albums/i)).toBeVisible();
		await page.getByRole('link', { name: 'Sound Tags' }).click();
		await expect
			.element(
				page
					.getByRole('group', { name: 'Curated sound tags' })
					.getByRole('button', { name: /Mellow/i })
			)
			.toBeVisible();
		await expect
			.element(
				page
					.getByRole('group', { name: 'Quick tag combos' })
					.getByRole('button', { name: 'Mellow + Instrumental' })
			)
			.toBeVisible();
	});

	it('syncs all 5 tabs, LibraryViewSwitch, URL deep-links, and multi-tag selection in ready state', async () => {
		signInAs('user');
		const seenTagViews: string[] = [];
		const seenMapViews: string[] = [];

		fakeApi({
			'GET /api/v3/sound/status': READY_STATUS,
			'GET /api/v3/sound/map': ({ query }) => {
				seenMapViews.push(query.get('view') ?? 'mine');
				return MAP_DATA;
			},
			'POST /api/v3/sound/map/inspect': ({ body }) => {
				const ids = (body as { album_ids: string[] }).album_ids ?? [];
				return {
					albums: ids.map((id) => ({
						album_id: id,
						title: `Album ${id}`,
						artist_id: `ar-${id}`,
						artist_name: `Artist ${id}`,
						year: 2022,
						track_count: 10,
						analysed_count: 10,
						art_missing: true,
						place: 'yours' as const,
						playable: true,
						sample_track_id: `tr-${id}`,
						top_tags: ['mellow' as const]
					}))
				};
			},
			'POST /api/v3/sound/journey': ({ body }) => {
				const { from_track_id, to_track_id, steps } = body as {
					from_track_id: string;
					to_track_id: string;
					steps: number;
				};
				return {
					requested_steps: steps,
					avg_smoothness_pct: 70,
					max_hop_distance: 0.22,
					weakest_hop_index: 2,
					steps: [
						{
							track_id: from_track_id,
							title: 'Start Song',
							artist_name: 'Artist A',
							artist_id: 'ar-a',
							album_id: 'al-1',
							album_title: 'Album al-1',
							art_missing: true,
							disc_number: 1,
							track_number: 1,
							duration_seconds: 200,
							format: 'flac',
							place: 'yours' as const,
							playable: true,
							smoothness_pct: null
						},
						{
							track_id: 'tr-mid',
							title: 'Bridge Song',
							artist_name: 'Artist Mid',
							artist_id: 'ar-mid',
							album_id: 'al-2',
							album_title: 'Album al-2',
							art_missing: true,
							disc_number: 1,
							track_number: 2,
							duration_seconds: 210,
							format: 'flac',
							place: 'yours' as const,
							playable: true,
							smoothness_pct: 82
						},
						{
							track_id: to_track_id,
							title: 'End Song',
							artist_name: 'Artist B',
							artist_id: 'ar-b',
							album_id: 'al-5',
							album_title: 'Album al-5',
							art_missing: true,
							disc_number: 1,
							track_number: 3,
							duration_seconds: 220,
							format: 'flac',
							place: 'yours' as const,
							playable: true,
							smoothness_pct: 58
						}
					]
				};
			},
			'GET /api/v3/sound/clock': CLOCK_DATA,
			'GET /api/v3/sound/clock/drift': {
				eras: [],
				timezone: 'Europe/London'
			},
			'GET /api/v3/sound/tags': ({ query }) => {
				seenTagViews.push(query.get('view') ?? 'mine');
				return tagsResponse(query.get('selected'));
			},
			'GET /api/v3/sound/tags/tracks': TAG_TRACKS,
			'GET /api/v3/me/scrobble-preferences': {
				scrobble_to_lastfm: false,
				scrobble_to_listenbrainz: false,
				navidrome_handles_external_scrobbles: true,
				auto_request_personal_mix: false,
				now_playing_visibility: 'full',
				year_review_include_listens: false,
				timezone: 'Europe/London'
			},
			'GET /api/v3/discover': {
				generated_at: 1735000000,
				refreshing: false,
				section_states: [],
				sections: [],
				service_prompts: [],
				weekly_set_enabled: true
			}
		});

		testPage.url = new URL('http://localhost/sound?tab=tags&tag=mellow');
		await renderWithQuery(SoundHub, {});

		// Deep-link opens directly on Sound Tags with Mellow pre-selected and tracks loaded.
		const tagGrid = page.getByRole('group', { name: 'Curated sound tags' });
		const mellowBtn = tagGrid.getByRole('button', { name: /Mellow/i });
		await expect.element(mellowBtn).toHaveAttribute('aria-pressed', 'true');
		await expect.element(page.getByText('Slow Air', { exact: true })).toBeVisible();

		// Zero-match tag (Ambient when Mellow is selected) is disabled; Instrumental combines cleanly.
		await expect.element(tagGrid.getByRole('button', { name: /Ambient/i })).toBeDisabled();
		await tagGrid.getByRole('button', { name: /Instrumental/i }).click();
		expect(testPage.url.searchParams.get('tag')).toBe('mellow,instrumental');
		await expect
			.element(page.getByRole('link', { name: 'New Smart Playlist' }))
			.toHaveAttribute('href', '/playlists?sound_tag=mellow%2Cinstrumental');

		// LibraryViewSwitch toggles server scope and persists in URL.
		await page.getByRole('radio', { name: 'On the server' }).click();
		expect(testPage.url.searchParams.get('show')).toBe('server');
		await expect.poll(() => seenTagViews.includes('server')).toBe(true);

		// Switch across Listening Clock, Journeys, Alchemy Bench, and Sound Map.
		// Verify tab-specific URL params (tag=) do not leak across tabs!
		await page.getByRole('link', { name: 'Listening Clock' }).click();
		expect(testPage.url.searchParams.get('tab')).toBe('clock');
		expect(testPage.url.searchParams.get('tag')).toBeNull();
		await expect.element(page.getByText('Evening Mix')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Play for Right Now' })).toBeVisible();
		await expect.element(page.getByText(/Skip learning is resting 2/i)).toBeVisible();

		await page.getByRole('link', { name: 'Journeys' }).click();
		expect(testPage.url.searchParams.get('tab')).toBe('journey');
		await expect.element(page.getByText('Start track (A)')).toBeVisible();
		const suggestedRegion = page.getByRole('region', { name: 'Suggested sonic journeys' });
		await expect.element(suggestedRegion).toBeVisible();
		await expect
			.element(suggestedRegion.getByRole('button', { name: 'Shuffle trips' }))
			.toBeVisible();

		// Launch a suggested trip and verify sparkline ARIA group + roving tabindex keyboard navigation.
		await suggestedRegion
			.getByRole('button', { name: /Album al-/i })
			.first()
			.click();
		const sparkGroup = page.getByRole('group', { name: 'Jump to journey transition' });
		await expect.element(sparkGroup).toBeVisible();
		const hop1 = sparkGroup.getByRole('button', { name: /Jump to hop 1/i });
		const hop2 = sparkGroup.getByRole('button', { name: /Jump to hop 2/i });
		await expect.element(hop1).toHaveAttribute('tabindex', '0');
		await expect.element(hop2).toHaveAttribute('tabindex', '-1');
		await hop1.click();
		await userEvent.keyboard('{ArrowRight}');
		await expect.element(hop2).toHaveAttribute('tabindex', '0');
		await expect.element(hop1).toHaveAttribute('tabindex', '-1');

		await page.getByRole('link', { name: 'Alchemy Bench' }).click();
		expect(testPage.url.searchParams.get('tab')).toBe('bench');
		expect(testPage.url.searchParams.get('from')).toBeNull();
		await expect.element(page.getByRole('heading', { name: 'By ear' })).toBeVisible();

		await page.getByRole('link', { name: 'Sound Map' }).click();
		expect(testPage.url.searchParams.get('tab')).toBeNull();
		await expect.poll(() => seenMapViews.includes('server')).toBe(true);
		await expect.element(page.getByRole('application', { name: /2D Sound Map/i })).toBeVisible();
	});

	it('opens the map and bench tabs when the sound status is already cached', async () => {
		signInAs('user');
		fakeApi({
			'GET /api/v3/sound/status': READY_STATUS,
			'GET /api/v3/sound/map': MAP_DATA,
			'GET /api/v3/discover': {
				generated_at: 1735000000,
				refreshing: false,
				section_states: [],
				sections: [],
				service_prompts: [],
				weekly_set_enabled: true
			}
		});

		for (const url of ['http://localhost/sound', 'http://localhost/sound?tab=bench']) {
			const client = new QueryClient({
				defaultOptions: {
					queries: { retry: false, refetchOnWindowFocus: false },
					mutations: { retry: false }
				}
			});
			watchAnswers(client.getQueryCache());
			client.setQueryData(SoundQueryKeyFactory.status(authStore.user?.id), READY_STATUS);

			testPage.url = new URL(url);
			const view = await renderWithQuery(SoundHub, {}, { client });
			if (url.endsWith('bench')) {
				await expect.element(page.getByRole('heading', { name: 'By ear' })).toBeVisible();
			} else {
				await expect
					.element(page.getByRole('application', { name: /2D Sound Map/i }))
					.toBeVisible();
			}
			view.unmount();
		}
	});

	it('renders a stable retry state without looping when a tab chunk fails and recovers on retry', async () => {
		signInAs('user');
		fakeApi({
			'GET /api/v3/sound/status': READY_STATUS,
			'GET /api/v3/sound/clock': CLOCK_DATA,
			'GET /api/v3/sound/clock/drift': {
				eras: [],
				timezone: 'Europe/London'
			},
			'GET /api/v3/me/scrobble-preferences': {
				scrobble_to_lastfm: false,
				scrobble_to_listenbrainz: false,
				navidrome_handles_external_scrobbles: true,
				auto_request_personal_mix: false,
				now_playing_visibility: 'full',
				year_review_include_listens: false,
				timezone: 'Europe/London'
			}
		});

		let attempts = 0;
		const loadClock = vi.fn(() => {
			attempts += 1;
			if (attempts === 1) return Promise.reject(new Error('Chunk load failed'));
			return import('./SoundClockTab.svelte');
		});

		testPage.url = new URL('http://localhost/sound?tab=clock');
		await renderWithQuery(SoundHub, { tabLoaders: { clock: loadClock } });

		await expect.element(page.getByText("Couldn't load this tab.")).toBeVisible();
		await tick();
		await new Promise<void>((resolve) =>
			requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
		);
		expect(loadClock).toHaveBeenCalledTimes(1);

		await page.getByRole('button', { name: 'Try again' }).click();
		await expect.element(page.getByText('Evening Mix')).toBeVisible();
		expect(loadClock).toHaveBeenCalledTimes(2);
	});
});

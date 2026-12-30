import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { serverEvents } from '$lib/queries/events/dispatcher';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { playerStore } from '$lib/features/player/state/player.svelte';
import PlayerSpeakerControl from '$lib/features/player/components/PlayerSpeakerControl.svelte';
import SpeakerFeed from '$lib/features/speakers/components/SpeakerFeed.svelte';
import { speakersStore } from './speakers.svelte';

const ROOMS: RouteData<'GET /api/v3/sonos/rooms'> = {
	rooms: [
		{
			id: 'lan:RINCON_LIVING',
			transport: 'sonos_lan',
			name: 'Living Room',
			coordinator_id: 'RINCON_LIVING',
			members: [
				{
					id: 'RINCON_LIVING',
					name: 'Living Room',
					generation: 'S2',
					is_coordinator: true
				}
			],
			playing: false,
			can_group: true,
			generation: 'S2',
			max_bit_depth: 24
		},
		{
			id: 'lan:RINCON_KITCHEN',
			transport: 'sonos_lan',
			name: 'Kitchen',
			coordinator_id: 'RINCON_KITCHEN',
			members: [
				{
					id: 'RINCON_KITCHEN',
					name: 'Kitchen',
					generation: 'S1',
					is_coordinator: true
				}
			],
			playing: false,
			can_group: true,
			generation: 'S1',
			max_bit_depth: 16
		}
	],
	address_warning: null
};

const SESSION: RouteData<'POST /api/v3/sonos/play'> = {
	session_id: 'sess-ui-1',
	room_id: 'lan:RINCON_LIVING',
	room_name: 'Living Room',
	transport: 'sonos_lan',
	coordinator_id: 'RINCON_LIVING',
	member_ids: ['RINCON_LIVING'],
	max_bit_depth: 24,
	playing: true,
	current_index: 0,
	position_ms: 15000,
	volume: 45,
	muted: false,
	queue_version: 1,
	tracks: [
		{
			item_id: 'item-1',
			track_id: 'trk-1',
			title: 'Roygbiv',
			artist_name: 'Boards of Canada',
			album_id: 'alb-1',
			album_title: 'Music Has the Right to Children',
			duration_ms: 151000,
			format: 'flac',
			codec: 'flac',
			sample_rate: 44100,
			bit_depth: 16,
			channels: 2,
			bit_rate: null,
			cover_available: false,
			converted: false,
			target_rate: 44100,
			target_bits: 16
		}
	],
	skipped_count: 0
};

function setIntegrationSpeakers(enabled: boolean) {
	queryClient.setQueryData(HomeQueryKeyFactory.integrationStatus(authStore.user?.id), {
		download_client: false,
		jellyfin: false,
		lastfm: false,
		library: true,
		listenbrainz: false,
		localfiles: true,
		navidrome: false,
		plex: false,
		sound_analysis: false,
		speakers: enabled,
		youtube: false,
		youtube_api: false
	});
}

beforeEach(() => {
	signInAs('user');
});

afterEach(async () => {
	if (speakersStore.session) {
		await speakersStore.releaseControl();
	}
	speakersStore.reset();
	playerStore.stop();
	queryClient.clear();
});

describe('speakersStore and PlayerSpeakerControl', () => {
	it('makes zero /api/v3/sonos requests and hides output button when speakers integration is false', async () => {
		const api = fakeApi({
			'GET /api/v3/sonos/status': {
				local_enabled: false,
				cloud_enabled: false,
				cloud_linked: false,
				can_control_local: false,
				active_session: null
			},
			'GET /api/v3/sonos/rooms': ROOMS
		});
		setIntegrationSpeakers(false);

		await renderWithQuery(PlayerSpeakerControl, { variant: 'bar' });
		await expect
			.element(page.getByRole('button', { name: /Play on speaker/ }))
			.not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/sonos/status')).toHaveLength(0);
		expect(api.calls('GET /api/v3/sonos/rooms')).toHaveLength(0);
	});

	it('hands off local queue to Sonos via SharedQueue with remoteOutput and releases cleanly', async () => {
		const api = fakeApi({
			'GET /api/v3/sonos/status': {
				local_enabled: true,
				cloud_enabled: false,
				cloud_linked: false,
				can_control_local: true,
				active_session: null
			},
			'GET /api/v3/sonos/rooms': ROOMS,
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'POST /api/v3/sonos/play': SESSION,
			'POST /api/v3/sonos/sessions/{session_id}/stop': undefined as never
		});
		setIntegrationSpeakers(true);

		// Seed a local queue in playerStore
		playerStore.playQueue(
			[
				{
					trackSourceId: 'trk-1',
					trackName: 'Roygbiv',
					artistName: 'Boards of Canada',
					trackNumber: 1,
					albumId: 'alb-1',
					albumName: 'Music Has the Right to Children',
					coverUrl: null,
					sourceType: 'local',
					format: 'flac'
				}
			],
			0
		);

		await renderWithQuery(PlayerSpeakerControl, { variant: 'bar' });
		await page.getByRole('button', { name: 'Play on speaker' }).click();
		await expect.element(page.getByText('Living Room')).toBeInTheDocument();

		await page.getByRole('button', { name: /Living Room/ }).click();
		await expect.poll(() => api.calls('POST /api/v3/sonos/play').length).toBe(1);
		expect(playerStore.shared?.remoteOutput?.roomName).toBe('Living Room');
		expect(playerStore.shared?.remoteOutput?.maxBitDepth).toBe(24);
		expect(playerStore.volume).toBe(45);

		await speakersStore.releaseControl();
		await expect
			.poll(() => api.calls('POST /api/v3/sonos/sessions/{session_id}/stop').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/sonos/sessions/{session_id}/stop')[0]?.body).toEqual({
			release_only: true
		});
		expect(playerStore.shared).toBeNull();
	});

	it('renders 390px phone sheet without overflow, skips non-local tracks, toggles room grouping, and releases via button', async () => {
		await page.viewport(390, 844);
		const notifySpy = vi.spyOn(toastStore, 'notify');
		const groupedSession = {
			...SESSION,
			room_name: 'Living Room + 1',
			member_ids: ['RINCON_LIVING', 'RINCON_KITCHEN'],
			max_bit_depth: 16
		};
		let activeSession: RouteData<'POST /api/v3/sonos/play'> | null = null;
		const api = fakeApi({
			'GET /api/v3/sonos/status': () => ({
				local_enabled: true,
				cloud_enabled: false,
				cloud_linked: false,
				can_control_local: true,
				active_session: activeSession
			}),
			'GET /api/v3/sonos/rooms': ROOMS,
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'POST /api/v3/sonos/play': () => {
				activeSession = SESSION;
				return SESSION;
			},
			'PUT /api/v3/sonos/sessions/{session_id}/group': () => {
				activeSession = groupedSession;
				return groupedSession;
			},
			'POST /api/v3/sonos/sessions/{session_id}/stop': () => {
				activeSession = null;
				return undefined as never;
			}
		});
		setIntegrationSpeakers(true);

		// Mixed queue: 1 local + 1 YouTube track -> skips YouTube with info toast
		playerStore.playQueue(
			[
				{
					trackSourceId: 'trk-1',
					trackName: 'Roygbiv',
					artistName: 'Boards of Canada',
					trackNumber: 1,
					albumId: 'alb-1',
					albumName: 'Music Has the Right to Children',
					coverUrl: null,
					sourceType: 'local',
					format: 'flac'
				},
				{
					trackSourceId: 'yt-1',
					trackName: 'Remote Clip',
					artistName: 'Someone',
					trackNumber: 2,
					albumId: 'alb-yt',
					albumName: 'YT',
					coverUrl: null,
					sourceType: 'youtube'
				}
			],
			0
		);

		await renderWithQuery(PlayerSpeakerControl, { variant: 'sheet' });
		await page.getByRole('button', { name: /Play on speaker/ }).click();
		await expect.element(page.getByText('Living Room')).toBeInTheDocument();
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);

		await page.getByRole('button', { name: /Living Room/ }).click();
		await expect.poll(() => api.calls('POST /api/v3/sonos/play').length).toBe(1);
		expect(api.calls('POST /api/v3/sonos/play')[0]?.body).toMatchObject({
			room_id: 'lan:RINCON_LIVING',
			track_ids: ['trk-1']
		});
		expect(notifySpy).toHaveBeenCalledWith(
			expect.stringContaining('Skipped 1 non-local track'),
			'info'
		);

		// Reopen sheet, tick Kitchen under Group rooms, then click release control button
		await page.getByRole('button', { name: /Sonos · Living Room/ }).click();
		await expect.element(page.getByText('Group rooms')).toBeInTheDocument();
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);

		await page.getByLabelText('Kitchen').click();
		await expect
			.poll(() => api.calls('PUT /api/v3/sonos/sessions/{session_id}/group').length)
			.toBe(1);
		expect(api.calls('PUT /api/v3/sonos/sessions/{session_id}/group')[0]?.body).toEqual({
			member_ids: ['RINCON_LIVING', 'RINCON_KITCHEN']
		});

		await page.getByRole('button', { name: /Let Living Room \+ 1 play on by itself/ }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/sonos/sessions/{session_id}/stop').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/sonos/sessions/{session_id}/stop')[0]?.body).toEqual({
			release_only: true
		});
		notifySpy.mockRestore();
	});

	it('handles SSE sonos_changed/sonos_end and stops Sonos cleanly on non-local handoff', async () => {
		const listeners: Record<string, (data: unknown, repeated: boolean) => void> = {};
		const onSpy = vi.spyOn(serverEvents, 'on').mockImplementation((name, fn) => {
			listeners[name] = fn as (data: unknown, repeated: boolean) => void;
			return () => {
				delete listeners[name];
			};
		});
		const notifySpy = vi.spyOn(toastStore, 'notify');

		const api = fakeApi({
			'GET /api/v3/sonos/status': {
				local_enabled: true,
				cloud_enabled: false,
				cloud_linked: false,
				can_control_local: true,
				active_session: SESSION
			},
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'POST /api/v3/sonos/sessions/{session_id}/stop': undefined as never
		});

		const stopFeed = speakersStore.startFeed();
		await expect.poll(() => speakersStore.session?.session_id).toBe('sess-ui-1');
		speakersStore.attachActiveSession();
		expect(playerStore.shared?.remoteOutput?.volume).toBe(45);

		// SSE sonos_changed updates volume and paused state live
		listeners.sonos_changed?.(
			{
				session_id: 'sess-ui-1',
				room_id: 'lan:RINCON_LIVING',
				room_name: 'Living Room',
				transport: 'sonos_lan',
				playing: false,
				track_id: 'trk-1',
				track_index: 0,
				position_ms: 20000,
				volume: 70,
				muted: false,
				queue_version: 1,
				member_ids: ['RINCON_LIVING']
			},
			false
		);
		expect(speakersStore.session?.volume).toBe(70);
		expect(speakersStore.session?.playing).toBe(false);

		// Playing a non-local YouTube track stops Sonos (`release_only: false`) so audio never doubles
		playerStore.playQueue(
			[
				{
					trackSourceId: 'yt-handoff',
					trackName: 'YouTube Video',
					artistName: 'Channel',
					trackNumber: 1,
					albumId: 'alb-yt',
					albumName: 'YT',
					coverUrl: null,
					sourceType: 'youtube'
				}
			],
			0
		);
		await expect
			.poll(() => api.calls('POST /api/v3/sonos/sessions/{session_id}/stop').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/sonos/sessions/{session_id}/stop')[0]?.body).toEqual({
			release_only: false
		});
		expect(notifySpy).toHaveBeenCalledWith('Sonos plays local library tracks only.', 'info');

		// Re-seed via status and trigger SSE sonos_end(taken_over)
		await speakersStore.refreshStatus();
		await expect.poll(() => speakersStore.session?.session_id).toBe('sess-ui-1');
		listeners.sonos_end?.(
			{
				session_id: 'sess-ui-1',
				room_id: 'lan:RINCON_LIVING',
				reason: 'taken_over'
			},
			false
		);
		expect(speakersStore.session).toBeNull();
		expect(notifySpy).toHaveBeenCalledWith('Living Room was taken over by another player.', 'info');

		stopFeed();
		onSpy.mockRestore();
		notifySpy.mockRestore();
	});
	it('maps ALAC-in-M4A session tracks to format alac in the shared queue', async () => {
		const alacSession: RouteData<'POST /api/v3/sonos/play'> = {
			...SESSION,
			tracks: [
				{
					...SESSION.tracks[0],
					format: 'm4a',
					codec: 'alac',
					bit_depth: 24,
					sample_rate: 48000,
					target_rate: 48000,
					target_bits: 24
				}
			]
		};
		const api = fakeApi({
			'GET /api/v3/sonos/status': {
				local_enabled: true,
				cloud_enabled: false,
				cloud_linked: false,
				can_control_local: true,
				active_session: null
			},
			'GET /api/v3/sonos/rooms': ROOMS,
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'POST /api/v3/sonos/play': alacSession,
			'POST /api/v3/sonos/sessions/{session_id}/stop': undefined as never
		});
		setIntegrationSpeakers(true);
		playerStore.playQueue(
			[
				{
					trackSourceId: 'trk-1',
					trackName: 'Roygbiv',
					artistName: 'Boards of Canada',
					trackNumber: 1,
					albumId: 'alb-1',
					albumName: 'Music Has the Right to Children',
					coverUrl: null,
					sourceType: 'local',
					format: 'm4a'
				}
			],
			0
		);
		await renderWithQuery(PlayerSpeakerControl, { variant: 'bar' });
		await page.getByRole('button', { name: 'Play on speaker' }).click();
		await page.getByRole('button', { name: /Living Room/ }).click();
		await expect.poll(() => api.calls('POST /api/v3/sonos/play').length).toBe(1);
		expect(playerStore.queue[0]?.format).toBe('alac');
		await speakersStore.releaseControl();
	});

	it('shows LAN rooms without the Cloud link prompt when Cloud is enabled but unlinked', async () => {
		fakeApi({
			'GET /api/v3/sonos/status': {
				local_enabled: true,
				cloud_enabled: true,
				cloud_linked: false,
				can_control_local: true,
				active_session: null
			},
			'GET /api/v3/sonos/rooms': ROOMS
		});
		setIntegrationSpeakers(true);

		await renderWithQuery(PlayerSpeakerControl, { variant: 'bar' });
		await page.getByRole('button', { name: 'Play on speaker' }).click();
		await expect.element(page.getByText('Living Room')).toBeInTheDocument();
		await expect.element(page.getByText('Kitchen')).toBeInTheDocument();
		await expect
			.element(page.getByText('Connect your Sonos account to play in your rooms.'))
			.not.toBeInTheDocument();
	});

	it('hides Group rooms when the active LAN room does not allow grouping', async () => {
		const rooms: RouteData<'GET /api/v3/sonos/rooms'> = {
			rooms: [
				{ ...ROOMS.rooms[0], can_group: false },
				{
					...ROOMS.rooms[1],
					members: [
						...ROOMS.rooms[1].members,
						{
							id: 'RINCON_OFFICE',
							name: 'Office',
							generation: 'S2',
							is_coordinator: false
						}
					]
				}
			],
			address_warning: null
		};
		let activeSession: RouteData<'POST /api/v3/sonos/play'> | null = null;
		const api = fakeApi({
			'GET /api/v3/sonos/status': () => ({
				local_enabled: true,
				cloud_enabled: false,
				cloud_linked: false,
				can_control_local: true,
				active_session: activeSession
			}),
			'GET /api/v3/sonos/rooms': rooms,
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'POST /api/v3/sonos/play': () => {
				activeSession = SESSION;
				return SESSION;
			},
			'POST /api/v3/sonos/sessions/{session_id}/stop': () => {
				activeSession = null;
				return undefined as never;
			}
		});
		setIntegrationSpeakers(true);
		playerStore.playQueue(
			[
				{
					trackSourceId: 'trk-1',
					trackName: 'Roygbiv',
					artistName: 'Boards of Canada',
					trackNumber: 1,
					albumId: 'alb-1',
					albumName: 'Music Has the Right to Children',
					coverUrl: null,
					sourceType: 'local',
					format: 'flac'
				}
			],
			0
		);

		await renderWithQuery(PlayerSpeakerControl, { variant: 'sheet' });
		await page.getByRole('button', { name: /Play on speaker/ }).click();
		await page.getByRole('button', { name: /Living Room/ }).click();
		await expect.poll(() => api.calls('POST /api/v3/sonos/play').length).toBe(1);
		await page.getByRole('button', { name: /Sonos · Living Room/ }).click();
		await expect.element(page.getByLabelText('Sonos room volume')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /Let Living Room play on by itself/ }))
			.toBeVisible();
		await expect.element(page.getByText('Group rooms')).not.toBeInTheDocument();
	});

	it('prompts to link Sonos Cloud when enabled and unlinked with no LAN rooms, and badges Cloud rooms', async () => {
		const cloudRoom: RouteData<'GET /api/v3/sonos/rooms'> = {
			rooms: [
				{
					id: 'cloud:home:RINCON_TV:1',
					transport: 'sonos_cloud',
					name: 'TV',
					coordinator_id: 'RINCON_TV:1',
					members: [
						{
							id: 'RINCON_TV',
							name: 'RINCON_TV',
							generation: 'S2',
							is_coordinator: true
						}
					],
					playing: false,
					can_group: false,
					generation: 'S2',
					max_bit_depth: 24
				}
			],
			address_warning: null
		};
		let linked = false;
		fakeApi({
			'GET /api/v3/sonos/status': () => ({
				local_enabled: false,
				cloud_enabled: true,
				cloud_linked: linked,
				can_control_local: false,
				active_session: null
			}),
			'GET /api/v3/sonos/rooms': () => (linked ? cloudRoom : { rooms: [], address_warning: null })
		});
		setIntegrationSpeakers(true);

		await renderWithQuery(PlayerSpeakerControl, { variant: 'bar' });
		await page.getByRole('button', { name: 'Play on speaker' }).click();
		await expect
			.element(page.getByText('Connect your Sonos account to play in your rooms.'))
			.toBeInTheDocument();
		const connect = page.getByRole('link', { name: 'Connect Sonos' });
		await expect.element(connect).toHaveAttribute('href', '/profile#my-sonos');
		await expect.element(connect).toBeInTheDocument();

		linked = true;
		await speakersStore.refreshStatus();
		await speakersStore.refreshRooms();
		await expect.element(page.getByText('TV')).toBeInTheDocument();
		await expect.element(page.getByText('Cloud', { exact: true })).toBeInTheDocument();
	});

	it('SpeakerFeed shows Playing/Paused status, keeps status text separate from buttons, and resets dismiss for a new session', async () => {
		let activeSession: RouteData<'POST /api/v3/sonos/play'> | null = SESSION;
		fakeApi({
			'GET /api/v3/sonos/status': () => ({
				local_enabled: true,
				cloud_enabled: false,
				cloud_linked: false,
				can_control_local: true,
				active_session: activeSession
			}),
			'GET /api/v3/sonos/rooms': ROOMS,
			'POST /api/v3/sonos/sessions/{session_id}/stop': () => {
				activeSession = null;
				return undefined as never;
			}
		});
		setIntegrationSpeakers(true);
		const view = await renderWithQuery(SpeakerFeed, {});
		await expect.element(page.getByText('Playing on Living Room')).toBeInTheDocument();
		const statusEl = page.getByRole('status').element();
		expect(statusEl.textContent).toContain('Playing on Living Room');
		expect(statusEl.querySelectorAll('button').length).toBe(0);
		await expect.element(page.getByRole('button', { name: 'Control' })).toBeInTheDocument();
		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect.element(page.getByText('Playing on Living Room')).not.toBeInTheDocument();

		activeSession = {
			...SESSION,
			session_id: 'sess-ui-2',
			room_name: 'Kitchen',
			playing: false
		};
		await speakersStore.refreshStatus();
		await expect.element(page.getByText('Paused on Kitchen')).toBeInTheDocument();
		const pausedStatus = page.getByRole('status').element();
		expect(pausedStatus.textContent).toContain('Paused on Kitchen');
		expect(pausedStatus.querySelectorAll('button').length).toBe(0);
		view.unmount();
	});
});

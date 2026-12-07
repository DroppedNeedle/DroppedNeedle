import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { jamSession, type JamSong } from '$lib/features/player/state/jamSession.svelte';
import type { QueueItem } from '$lib/features/player/playback/types';
import JamBand from './JamBand.svelte';

const MINE = 'GET /api/v3/jams/mine';
const JOIN = 'POST /api/v3/jams/{jam_id}/join';
const SONGS = 'POST /api/v3/jams/{jam_id}/songs';
const APPROVE = 'POST /api/v3/jams/{jam_id}/songs/{item_id}/approve';
const CLOCK = 'GET /api/v3/jams/clock';
const CONTROL = 'POST /api/v3/jams/{jam_id}/control';

type Jam = RouteData<typeof JOIN>;

function song(itemId: number, title: string, addedBy: string, state: JamSong['state']): JamSong {
	return {
		item_id: itemId,
		track_id: `t-${itemId}`,
		title,
		artist: 'Someone',
		album: 'Something',
		duration_seconds: 180,
		added_by: addedBy,
		guest_name: null,
		state,
		album_id: 'a-1',
		artist_id: null,
		disc_number: 1,
		track_number: itemId,
		format: 'flac',
		art_missing: true
	};
}

/** Ada's Jam, as `me` sees it, with Bob in it. */
function jam(me: 'u-ada' | 'u-bob', songs: JamSong[]): Jam {
	return {
		id: 'j1',
		name: "Ada's Jam",
		host: { user_id: 'u-ada', display_name: 'Ada' },
		you_host: me === 'u-ada',
		approval: 'host_approves',
		playing_item_id: 1,
		revision: 2,
		created_at: 0,
		changed_at: 0,
		members_control: false,
		members: [{ user_id: 'u-bob', display_name: 'Bob', state: 'joined' }],
		songs: [song(1, 'First', 'u-ada', 'queued'), ...songs],
		timeline: null
	};
}

function signIn(id: 'u-ada' | 'u-bob') {
	const name = id === 'u-ada' ? 'Ada' : 'Bob';
	authStore.setUser({
		id,
		display_name: name,
		role: 'user',
		email: null,
		avatar_url: null,
		username: name.toLowerCase(),
		username_display: name.toLowerCase(),
		providers: []
	});
}

function serve(routes: FakeRoutes) {
	return fakeApi({ [MINE]: { jam: null, invites: [] }, ...routes });
}

const libraryItem: QueueItem = {
	trackSourceId: 't-2',
	trackName: 'Second',
	artistName: 'Someone',
	trackNumber: 2,
	albumId: 'a-1',
	albumName: 'Something',
	coverUrl: null,
	sourceType: 'local',
	format: 'flac'
};

describe('JamBand.svelte', () => {
	beforeEach(() => {
		localStorage.clear();
		jamSession.apply(null);
	});
	afterEach(() => {
		jamSession.apply(null);
		playerStore.stop();
		authStore.clear();
	});

	it('joins a Jam from its invite and then shows it', async () => {
		signIn('u-bob');
		const api = serve({
			[MINE]: {
				jam: null,
				invites: [{ jam_id: 'j1', name: "Ada's Jam", host_name: 'Ada' }]
			},
			[JOIN]: jam('u-bob', [])
		});
		await renderWithQuery(JamBand, {});
		await expect.element(page.getByText("invited you to Ada's Jam")).toBeVisible();
		await page.getByRole('button', { name: 'Join' }).click();

		await expect.element(page.getByText("Ada's device plays it.")).toBeVisible();
		expect(api.calls(JOIN).map((call) => call.params.jam_id)).toEqual(['j1']);
		await expect.element(page.getByRole('button', { name: 'Leave' })).toBeVisible();
	});

	it("sends a member's Add to queue to the Jam, where it waits for the host's OK", async () => {
		signIn('u-bob');
		const api = serve({ [SONGS]: jam('u-bob', [song(2, 'Second', 'u-bob', 'suggested')]) });
		const joined = jam('u-bob', []);
		jamSession.apply(joined);
		playerStore.mirrorJam(joined);
		await renderWithQuery(JamBand, {});

		playerStore.addToQueue(libraryItem);

		await expect.element(page.getByText('Waiting for the host')).toBeVisible();
		expect(api.calls(SONGS).map((call) => call.body)).toEqual([
			{ track_ids: ['t-2'], next: false }
		]);
		await expect.element(page.getByRole('button', { name: 'Take Second out' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Let Second in' }))
			.not.toBeInTheDocument();
		expect(playerStore.queue.map((item) => item.trackName)).toEqual(['First']);
	});

	it("lets the host let a member's waiting song in", async () => {
		signIn('u-ada');
		const waiting = jam('u-ada', [song(2, 'Second', 'u-bob', 'suggested')]);
		const api = serve({ [APPROVE]: jam('u-ada', [song(2, 'Second', 'u-bob', 'queued')]) });
		jamSession.apply(waiting);
		await renderWithQuery(JamBand, {});
		await expect.element(page.getByText('Waiting for your OK')).toBeVisible();
		await expect.element(page.getByText('· Someone · Bob')).toBeVisible();

		await page.getByRole('button', { name: 'Let Second in' }).click();

		await expect.element(page.getByText('Waiting for your OK')).not.toBeInTheDocument();
		expect(api.calls(APPROVE).map((call) => call.params.item_id)).toEqual(['2']);
	});

	it("sends a member's skip to the host's device only while the host lets members steer", async () => {
		signIn('u-bob');
		const api = serve({ [CONTROL]: () => undefined });
		const held = jam('u-bob', []);
		jamSession.apply(held);
		playerStore.mirrorJam(held);
		await renderWithQuery(JamBand, {});

		playerStore.nextTrack();
		expect(api.calls(CONTROL)).toHaveLength(0);

		jamSession.apply({ ...held, members_control: true });
		playerStore.nextTrack();
		playerStore.seekTo(42);

		await expect
			.poll(() => api.calls(CONTROL).map((call) => call.body))
			.toEqual([
				{ action: 'next', position_ms: null },
				{ action: 'seek', position_ms: 42_000 }
			]);
	});

	it("listens along when a member presses play, after lining up with the server's clock", async () => {
		signIn('u-bob');
		const ahead = 2_000;
		const api = serve({ [CLOCK]: () => ({ now_ms: Date.now() + ahead }) });
		const joined = jam('u-bob', []);
		jamSession.apply(joined);
		playerStore.mirrorJam(joined);
		await renderWithQuery(JamBand, {});
		await expect.element(page.getByRole('checkbox', { name: 'Listen along' })).not.toBeChecked();

		playerStore.play();

		await expect.element(page.getByRole('checkbox', { name: 'Listen along' })).toBeChecked();
		expect(api.calls(CLOCK)).toHaveLength(5);
		expect(Math.abs(jamSession.offsetMs - ahead)).toBeLessThan(500);
	});
});

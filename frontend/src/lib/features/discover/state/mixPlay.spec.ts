import { describe, expect, it, vi } from 'vitest';
import type { QueueItem } from '$lib/features/player/playback/types';
import { fakeApi } from '$lib/test/api';
import type { DailyMix, MixTrack } from '../queries/types';
import { mixQueue, playMix } from './mixPlay';

const { player } = vi.hoisted(() => ({
	player: {
		queue: [] as QueueItem[],
		currentIndex: 0,
		shared: null as object | null,
		playQueue: (items: QueueItem[]) => void (player.queue = items),
		patchQueueItemByPlaylistTrackId: vi.fn()
	}
}));
vi.mock('$lib/features/player/state/player.svelte', () => ({ playerStore: player }));

function track(title: string, kind: MixTrack['kind']): MixTrack {
	const library = kind !== 'new';
	return {
		kind,
		title,
		artist_name: `By ${title}`,
		local_track_id: library ? `t-${title}` : undefined,
		recording_mbid: library ? undefined : `rec-${title}`,
		album: {
			title: `Album ${title}`,
			musicbrainz_id: `rg-${title}`,
			in_library: library,
			requested: false
		}
	};
}

const MIX: DailyMix = {
	id: 'u1:0',
	name: 'A and more',
	artists: [],
	day: '2026-11-28',
	yours: 2,
	new: 1,
	tracks: [track('One', 'artist'), track('Fresh', 'new'), track('Heard', 'sound')]
};

describe('mixQueue', () => {
	it('queues every track in the stored order, a new one through YouTube', () => {
		const queue = mixQueue(MIX, true);
		expect(queue.map((item) => [item.trackName, item.sourceType])).toEqual([
			['One', 'local'],
			['Fresh', 'youtube'],
			['Heard', 'local']
		]);
		expect(queue[1].recordingIds).toEqual({ youtube: 'rec-Fresh' });
		expect(queue[1].trackSourceId).toBe('');
		expect(queue.every((item) => item.playedFrom?.kind === 'mix')).toBe(true);
	});

	it('leaves a new track out while YouTube is not set up', () => {
		expect(mixQueue(MIX, false).map((item) => item.trackName)).toEqual(['One', 'Heard']);
	});

	it("covers a library track on an unlinked album with the album's own art", () => {
		const unlinked = track('Own', 'artist');
		unlinked.album = { ...unlinked.album, musicbrainz_id: undefined, local_id: 'al-own' };
		const [item] = mixQueue({ ...MIX, tracks: [unlinked] }, false);
		expect(item.coverUrl).toMatch(/\/api\/v3\/covers\/album\/al-own\?size=250$/);
	});
});

describe('playMix', () => {
	it('goes on finding videos for a mix that comes back from behind a shared queue', async () => {
		vi.useFakeTimers();
		fakeApi({ 'GET /api/v3/discover/queue/youtube-track-search': { video_id: 'v-1' } });
		await playMix(MIX, true);
		const mix = player.queue;

		[player.queue, player.shared] = [[], {}];
		await vi.advanceTimersByTimeAsync(10_000);
		expect(player.patchQueueItemByPlaylistTrackId).not.toHaveBeenCalled();

		[player.queue, player.shared] = [mix, null];
		await vi.advanceTimersByTimeAsync(2000);
		expect(player.patchQueueItemByPlaylistTrackId).toHaveBeenCalledWith('mix:u1:0:1', {
			trackSourceId: 'v-1'
		});
		vi.useRealTimers();
	});
});

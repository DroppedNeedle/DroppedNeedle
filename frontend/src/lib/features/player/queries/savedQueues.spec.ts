import { describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import type { components } from '$lib/api/v3/openapi';
import { readSavedQueue } from './savedQueues';

type Entry = components['schemas']['QueueEntry'];

function item(index: number, id: string): Entry {
	return {
		index,
		saved_id: id,
		track: {
			id,
			title: 'A song',
			artist: 'An artist',
			album: 'An album',
			album_id: 'album',
			format: 'flac',
			disc_number: 1,
			track_number: 1,
			cover_available: false
		}
	};
}

describe('restoring a saved queue', () => {
	it('keeps repeated occurrences and shuffle order across pages when the playhead file is gone', async () => {
		const page = {
			cursor: 2,
			offset: 0,
			position_ms: 6000,
			revision: 5,
			shuffled: true,
			repeat: 'all' as const,
			total: 4
		};
		const api = fakeApi({
			'GET /api/v3/playback/queues/{queue_id}/entries': ({ query }) =>
				query.get('offset') === '2'
					? { ...page, offset: 2, next: null, entries: [item(3, 'other'), item(0, 'duplicate')] }
					: {
							...page,
							next: 2,
							entries: [item(1, 'duplicate'), { index: 2, saved_id: 'missing', track: null }]
						}
		});
		const result = await readSavedQueue(
			{ id: 'saved-queue', name: 'Evening', revision: 5, track_count: 4 },
			'listener',
			new AbortController().signal
		);
		expect(api.calls().map(({ query }) => query.get('offset'))).toEqual(['0', '2']);
		expect(result.missing).toBe(1);
		expect(result.repeat).toBe('queue');
		expect(result.session.nowPlaying.trackSourceId).toBe('other');
		expect(result.session.currentIndex).toBe(2);
		expect(result.session.queue.map((item) => item.trackSourceId)).toEqual([
			'duplicate',
			'duplicate',
			'other'
		]);
		expect(result.session.shuffleOrder).toEqual([1, 2, 0]);
		expect(result.session.progress).toBe(0);

		// If nothing follows the missing song, use the last playable occurrence.
		api.use({
			'GET /api/v3/playback/queues/{queue_id}/entries': {
				...page,
				total: 3,
				next: null,
				entries: [item(0, 'first'), item(1, 'last'), { index: 2, saved_id: 'missing', track: null }]
			}
		});
		const tail = await readSavedQueue(
			{ id: 'saved-queue', name: 'Evening', revision: 5, track_count: 3 },
			'listener',
			new AbortController().signal
		);
		expect(tail.session.nowPlaying.trackSourceId).toBe('last');
		expect(tail.session.progress).toBe(0);
	});
});

import { describe, expect, it } from 'vitest';
import { followsOnAlbum } from './albumOrder';
import type { QueueItem } from './types';

const at = (
	albumId: string,
	trackNumber: number,
	discNumber?: number,
	extra: Partial<QueueItem> = {}
) => ({ albumId, trackNumber, discNumber, ...extra }) as QueueItem;

describe('followsOnAlbum', () => {
	it.each([
		['the next track', at('a', 3), at('a', 4), true],
		['a track further on', at('a', 3), at('a', 5), false],
		['the first track of the next disc', at('a', 12, 1), at('a', 1, 2), true],
		['a disc missing as disc 1', at('a', 3), at('a', 4, 1), true],
		['unknown track numbers', at('a', 0), at('a', 0), true],
		[
			'untagged contiguous album playback',
			at('a', 0, undefined, { trackSourceId: 't-1', playedFrom: { kind: 'album', id: 'a' } }),
			at('a', 0, undefined, { trackSourceId: 't-2', playedFrom: { kind: 'album', id: 'a' } }),
			true
		],
		[
			'repeat-one identical trackSourceId with unknown track numbers',
			at('a', 0, undefined, { trackSourceId: 't-1' }),
			at('a', 0, undefined, { trackSourceId: 't-1' }),
			false
		],
		[
			'repeat-one identical trackSourceId with known track numbers',
			at('a', 1, 1, { trackSourceId: 't-1' }),
			at('a', 1, 1, { trackSourceId: 't-1' }),
			false
		],
		[
			'mixed radio queue with unknown track numbers',
			at('a', 0, undefined, {
				trackSourceId: 't-1',
				playedFrom: { kind: 'radio' },
				playlistTrackId: 'radio:a|1'
			}),
			at('a', 0, undefined, {
				trackSourceId: 't-2',
				playedFrom: { kind: 'radio' },
				playlistTrackId: 'radio:a|2'
			}),
			false
		],
		[
			'mixed crate or mix queue with unknown track numbers',
			at('a', 0, undefined, { trackSourceId: 't-1', playedFrom: { kind: 'library' } }),
			at('a', 0, undefined, { trackSourceId: 't-2', playedFrom: { kind: 'mix', id: 'm1' } }),
			false
		],
		[
			'queue dj item with unknown track number',
			at('a', 0, undefined, { trackSourceId: 't-1', playedFrom: { kind: 'album', id: 'a' } }),
			at('a', 0, undefined, { trackSourceId: 't-2', djMode: 'bridge' }),
			false
		],
		['another album', at('a', 3), at('b', 4), false],
		['no album', at('', 3), at('', 4), false]
	])('%s', (_, previous, next, expected) => {
		expect(followsOnAlbum(previous, next)).toBe(expected);
	});
});

import { describe, expect, it } from 'vitest';
import { buildAlbumTechReceipt } from './albumTechReceipt';

describe('buildAlbumTechReceipt', () => {
	it('formats lossless format, bit depth, sample rate, and measured album LUFS', () => {
		expect(
			buildAlbumTechReceipt(
				{ format: 'flac', bit_rate: 980, track_count: 2, dr_score: 11.2 },
				[
					{ format: 'flac', bit_depth: 24, sample_rate: 96000, bit_rate: 980 },
					{ format: 'flac', bit_depth: 24, sample_rate: 96000, bit_rate: 960 }
				],
				{ album_gain_db: -9.8, track_gain_db: -9.4 }
			)
		).toEqual(['FLAC', '24-bit / 96 kHz', '-8.2 LUFS', 'DR11']);
	});

	it('omits loudness when unmeasured and handles lossy bitrate cleanly', () => {
		expect(
			buildAlbumTechReceipt(
				{ format: 'mp3', bit_rate: 320, track_count: 1 },
				[{ format: 'mp3', bit_depth: null, sample_rate: 44100, bit_rate: 320 }],
				{}
			)
		).toEqual(['MP3', '320 kbps', '44.1 kHz']);
	});

	it('returns empty when the album has no files or no probed technical metadata', () => {
		expect(
			buildAlbumTechReceipt({ format: 'flac', bit_rate: null, track_count: 0 }, [], {})
		).toEqual([]);
		expect(
			buildAlbumTechReceipt(
				{ format: null, bit_rate: null, track_count: 1 },
				[{ format: '', bit_depth: null, sample_rate: null, bit_rate: null }],
				{}
			)
		).toEqual([]);
	});
});

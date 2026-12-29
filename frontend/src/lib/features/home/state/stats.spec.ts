import { describe, expect, it } from 'vitest';
import type { components } from '$lib/api/v3/openapi';
import { needsLayoutStatMetrics, statFigure } from './stats';

const BASE_STATS: components['schemas']['StatsView'] = {
	check_count: 0,
	favorite_albums: 4,
	favorite_artists: 3,
	favorite_tracks: 12,
	format_breakdown: { flac: 400, mp3: 110 },
	guess_count: 0,
	last_scan_at: null,
	local_only_count: 0,
	looks_wrong_count: 0,
	lossless_tracks: 400,
	not_found_count: 0,
	review_count: 0,
	total_albums: 42,
	total_artists: 18,
	total_tracks: 510,
	total_size_bytes: 1_073_741_824,
	your_plays: 99
};

describe('Home stat ticket metrics', () => {
	it('renders "-" instead of fabricated zeros when supplementary stat-metrics are absent', () => {
		expect(needsLayoutStatMetrics(['albums', 'tracks'])).toBe(false);
		expect(needsLayoutStatMetrics(['albums', 'verified_lossless'])).toBe(true);

		expect(statFigure(BASE_STATS, 'verified_lossless', null).figure).toBe('-');
		expect(statFigure(BASE_STATS, 'mean_dr', null).figure).toBe('-');
		expect(statFigure(BASE_STATS, 'sound_analysed', null).figure).toBe('-');
		expect(statFigure(BASE_STATS, 'audio_health_issues', null).figure).toBe('-');
	});

	it('formats supplementary sound and mastering metrics once loaded', () => {
		const extra = {
			verified_lossless: 380,
			mean_dr: 11.4,
			sound_analysed: 495,
			audio_health_issues: 1
		};

		expect(statFigure(BASE_STATS, 'verified_lossless', extra).figure).toBe('380');
		expect(statFigure(BASE_STATS, 'mean_dr', extra).figure).toBe('DR11.4');
		expect(statFigure(BASE_STATS, 'sound_analysed', extra).figure).toBe('495');
		expect(statFigure(BASE_STATS, 'audio_health_issues', extra)).toMatchObject({
			figure: '1',
			label: 'Audio health issue'
		});
	});
});

// The figures a stat ticket may print, read from library stats and the
// supplementary sound/mastering stat-metrics endpoint when needed.
import type { components } from '$lib/api/v3/openapi';
import { formatBytes } from '$lib/utils/formatting';

export type StatMetric = components['schemas']['StatMetric'];
type Stats = components['schemas']['StatsView'];
export type LayoutStatMetrics = components['schemas']['LayoutStatMetricsResponse'];

export interface StatFigure {
	/** The figure as printed: "2,092", "512.3 GB", "DR11.4". */
	figure: string;
	/** The word under or beside it. */
	label: string;
	/** A ticket's second line: where the figure is counted. */
	line: string;
}

const SOUND_AND_MASTERING_METRICS = new Set<StatMetric>([
	'verified_lossless',
	'mean_dr',
	'sound_analysed',
	'audio_health_issues'
]);

export function needsLayoutStatMetrics(metrics: readonly StatMetric[]): boolean {
	return metrics.some((m) => SOUND_AND_MASTERING_METRICS.has(m));
}

/** Every figure a ticket may hold, in the order the builder lists them. */
export const STAT_METRICS: readonly { metric: StatMetric; label: string }[] = [
	{ metric: 'albums', label: 'Albums' },
	{ metric: 'artists', label: 'Artists' },
	{ metric: 'tracks', label: 'Tracks' },
	{ metric: 'library_size', label: 'Library size' },
	{ metric: 'lossless_tracks', label: 'Lossless tracks' },
	{ metric: 'your_plays', label: 'Your plays' },
	{ metric: 'verified_lossless', label: 'Verified lossless' },
	{ metric: 'mean_dr', label: 'Mean DR' },
	{ metric: 'sound_analysed', label: 'Sound analysed' },
	{ metric: 'audio_health_issues', label: 'Audio health issues' }
];

const count = (n: number, one: string, many: string, line = 'In your library'): StatFigure => ({
	figure: n.toLocaleString(),
	label: n === 1 ? one : many,
	line
});

const optionalCount = (
	n: number | null | undefined,
	one: string,
	many: string,
	line: string
): StatFigure =>
	n != null
		? count(n, one, many, line)
		: {
				figure: '-',
				label: many,
				line
			};

export function statFigure(
	stats: Stats,
	metric: StatMetric,
	extra?: LayoutStatMetrics | null
): StatFigure {
	switch (metric) {
		case 'albums':
			return count(stats.total_albums, 'Album', 'Albums');
		case 'artists':
			return count(stats.total_artists, 'Artist', 'Artists');
		case 'tracks':
			return count(stats.total_tracks, 'Track', 'Tracks');
		case 'library_size':
			return {
				figure: formatBytes(stats.total_size_bytes),
				label: 'Library size',
				line: 'On disk'
			};
		case 'lossless_tracks':
			return count(stats.lossless_tracks, 'Lossless track', 'Lossless tracks');
		case 'your_plays':
			return count(stats.your_plays, 'Play by you', 'Plays by you', 'All time');
		case 'verified_lossless':
			return optionalCount(
				extra?.verified_lossless,
				'Verified lossless',
				'Verified lossless',
				'Audio check clean'
			);
		case 'mean_dr':
			return {
				figure: extra?.mean_dr != null ? `DR${extra.mean_dr.toFixed(1)}` : '-',
				label: 'Mean DR',
				line: 'Dynamic range'
			};
		case 'sound_analysed':
			return optionalCount(
				extra?.sound_analysed,
				'Sound analysed',
				'Sound analysed',
				'Audio embeddings'
			);
		case 'audio_health_issues':
			return optionalCount(
				extra?.audio_health_issues,
				'Audio health issue',
				'Audio health issues',
				'Needs review'
			);
	}
}

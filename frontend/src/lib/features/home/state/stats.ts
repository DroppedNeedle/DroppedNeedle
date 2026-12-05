// The figures a stat ticket may print, each read from the one library stats
// answer Your Music already reads.
import type { components } from '$lib/api/v3/openapi';
import { formatBytes } from '$lib/utils/formatting';

export type StatMetric = components['schemas']['StatMetric'];
type Stats = components['schemas']['StatsView'];

export interface StatFigure {
	/** The figure as printed: "2,092", "512.3 GB". */
	figure: string;
	/** The word under or beside it. */
	label: string;
	/** A ticket's second line: where the figure is counted. */
	line: string;
}

/** Every figure a ticket may hold, in the order the builder lists them. */
export const STAT_METRICS: readonly { metric: StatMetric; label: string }[] = [
	{ metric: 'albums', label: 'Albums' },
	{ metric: 'artists', label: 'Artists' },
	{ metric: 'tracks', label: 'Tracks' },
	{ metric: 'library_size', label: 'Library size' },
	{ metric: 'lossless_tracks', label: 'Lossless tracks' },
	{ metric: 'your_plays', label: 'Your plays' }
];

const count = (n: number, one: string, many: string, line = 'In your library'): StatFigure => ({
	figure: n.toLocaleString(),
	label: n === 1 ? one : many,
	line
});

export function statFigure(stats: Stats, metric: StatMetric): StatFigure {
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
	}
}

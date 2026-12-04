export type TrackPopularityFlames = 'off' | 'standouts' | 'all';

export type TrackPopularityTier = 'album_standout' | 'widely_played';

export type TrackPopularityTiers = Partial<Record<string, TrackPopularityTier>>;

/** One recording's ListenBrainz counts: plays and distinct listeners. */
export interface RecordingCounts {
	listens: number;
	listeners: number;
}

const MAX_STANDOUTS = 3;
/** A standout needs this many listeners, so one listener's repeats never make one. */
const STANDOUT_MIN_LISTENERS = 10;
/** A widely played track has at least this many listeners... */
export const WIDELY_PLAYED_MIN_LISTENERS = 10_000;
/** ...and this many times the album's middle track. */
const WIDELY_PLAYED_OVER_MEDIAN = 2;
/** The middle track means something only with this many tracks counted. */
const MEDIAN_MIN_TRACKS = 3;

function median(values: number[]): number {
	const sorted = [...values].sort((a, b) => a - b);
	const middle = Math.floor(sorted.length / 2);
	return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
}

/**
 * Which recordings on a tracklist get a flame. Standouts are the album's most
 * played: up to three, one for every four tracks, none on a single. Widely
 * played tracks have far more listeners than the album's middle track, so a
 * famous album where every track is known shows only its standouts.
 */
export function popularityTiers(
	recordingIds: string[],
	counts: Partial<Record<string, RecordingCounts>>,
	mode: TrackPopularityFlames
): TrackPopularityTiers {
	const tiers: TrackPopularityTiers = {};
	if (mode === 'off') return tiers;
	const known = recordingIds.flatMap((id) => {
		const found = counts[id];
		return found ? [{ id, ...found }] : [];
	});
	const limit =
		recordingIds.length > 1 ? Math.min(MAX_STANDOUTS, Math.ceil(recordingIds.length / 4)) : 0;
	known
		.filter((track) => track.listens > 0 && track.listeners >= STANDOUT_MIN_LISTENERS)
		.sort((a, b) => b.listens - a.listens || b.listeners - a.listeners || a.id.localeCompare(b.id))
		.slice(0, limit)
		.forEach((track) => (tiers[track.id] = 'album_standout'));
	if (mode === 'standouts') return tiers;
	const listeners = known.map((track) => track.listeners).filter((count) => count > 0);
	if (listeners.length < MEDIAN_MIN_TRACKS) return tiers;
	const bar = Math.max(WIDELY_PLAYED_MIN_LISTENERS, WIDELY_PLAYED_OVER_MEDIAN * median(listeners));
	for (const track of known) {
		if (track.listeners >= bar) tiers[track.id] = 'widely_played';
	}
	return tiers;
}

export const TIER_LABELS: Record<TrackPopularityTier, string> = {
	widely_played: 'Widely played',
	album_standout: 'Album standout'
};

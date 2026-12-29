/**
 * "Even out volume": the level one song plays at, from the ReplayGain 2.0
 * numbers the server gives (measured, else the file's tags). Pure; the
 * player sets the result on the song's deck before it plays.
 */
import type { TrackLoudness } from '../queries/loudness';
import { followsOnAlbum } from './albumOrder';
import type { QueueItem } from './types';

// ReplayGain aims at -18 LUFS; this aims at -14, so a typical loud master
// plays a few dB quieter rather than most songs a lot louder.
const TARGET_ABOVE_REFERENCE_DB = 4;
const LOWEST_DB = -24;
const HIGHEST_DB = 12;
// The stored peak is a sample peak; the true peak can sit about 1 dB above it.
const CEILING_DBFS = -1;

export type ReplayGainMode = 'album' | 'track' | 'none';
export type ReplayGainSource = 'measured' | 'tags' | 'none';

export interface LevelDecision {
	/** Linear gain multiplier applied to the deck. */
	readonly factor: number;
	/** Which ReplayGain pair was used. */
	readonly mode: ReplayGainMode;
	/** Net gain applied in dB (after clamping and peak limiting). */
	readonly appliedDb: number;
	/** True when the peak ceiling reduced the requested boost. */
	readonly peakLimited: boolean;
	/** Origin of the loudness numbers (`measured` server scan vs file `tags`). */
	readonly source: ReplayGainSource;
}

const UNITY_DECISION: LevelDecision = {
	factor: 1,
	mode: 'none',
	appliedDb: 0,
	peakLimited: false,
	source: 'none'
};

function resolveSource(loudness: TrackLoudness): ReplayGainSource {
	if (loudness.loudness_source === 'measured' || loudness.loudness_source === 'tags') {
		return loudness.loudness_source;
	}
	if (loudness.sound_start_ms != null) return 'measured';
	return 'tags';
}

/**
 * Whether `item` plays in its album's order: it follows the song played
 * before it, or the next song follows it. Judged once, when its level is set.
 */
export function inAlbumOrder(
	previous: QueueItem | null | undefined,
	item: QueueItem,
	next: QueueItem | null | undefined
): boolean {
	return (
		(previous != null && followsOnAlbum(previous, item)) ||
		(next != null && followsOnAlbum(item, next))
	);
}

/**
 * Full ReplayGain levelling decision for a track: linear gain factor, chosen
 * album/track mode, applied dB, peak-limiter state, and measurement source.
 */
export function levelDecision(loudness: TrackLoudness | null, albumMode: boolean): LevelDecision {
	if (!loudness) return UNITY_DECISION;
	const track = {
		mode: 'track' as const,
		gain: loudness.track_gain_db,
		peak: loudness.track_peak
	};
	const album = {
		mode: 'album' as const,
		gain: loudness.album_gain_db,
		peak: loudness.album_peak
	};
	const [first, second] = albumMode ? [album, track] : [track, album];
	const pair = first.gain != null ? first : second.gain != null ? second : null;
	if (!pair || pair.gain == null) return UNITY_DECISION;

	const requested = Math.min(
		HIGHEST_DB,
		Math.max(LOWEST_DB, pair.gain + TARGET_ABOVE_REFERENCE_DB)
	);
	const peak = pair.peak ?? 0;
	const sampleCeiling = peak > 0 ? CEILING_DBFS - 20 * Math.log10(peak) : 0;
	const truePeakCeiling =
		loudness.true_peak_dbtp != null && Number.isFinite(loudness.true_peak_dbtp)
			? CEILING_DBFS - loudness.true_peak_dbtp
			: Infinity;
	// Enforce both sample-peak and measured ITU-R BS.1770-4 true-peak ceiling
	// so ReplayGain never drives inter-sample digital clipping.
	const ceiling = Math.min(sampleCeiling, truePeakCeiling);
	const appliedDb = Math.min(requested, ceiling);
	const peakLimited = appliedDb < requested;

	return {
		factor: 10 ** (appliedDb / 20),
		mode: pair.mode,
		appliedDb,
		peakLimited,
		source: resolveSource(loudness)
	};
}

/**
 * The linear gain a song plays at: its album numbers in album order, else
 * its track numbers, each falling back to the other, 4 dB above the
 * ReplayGain reference, held to -24..+12 dB and never past -1 dBFS at its
 * peak. With no peak known it is never raised. With no gain known, 1.
 */
export function levelFactor(loudness: TrackLoudness | null, albumMode: boolean): number {
	return levelDecision(loudness, albumMode).factor;
}

/** `levelFactor` for a queue item: only the library's own songs are levelled. */
export function levelFor(
	item: QueueItem,
	loudness: TrackLoudness | null,
	albumMode: boolean
): number {
	return item.sourceType === 'local' ? levelFactor(loudness, albumMode) : 1;
}

/** `levelDecision` for a queue item: only the library's own songs are levelled. */
export function levelDecisionFor(
	item: QueueItem,
	loudness: TrackLoudness | null,
	albumMode: boolean
): LevelDecision {
	return item.sourceType === 'local' ? levelDecision(loudness, albumMode) : UNITY_DECISION;
}

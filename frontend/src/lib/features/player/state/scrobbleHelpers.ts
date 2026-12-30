const SCROBBLE_PERCENT_THRESHOLD = 0.5;
export const SCROBBLE_TIME_THRESHOLD_MS = 240_000;
const NOW_PLAYING_DEBOUNCE_MS = 3000;
const SEEK_TOLERANCE_S = 3;
export const MIN_TRACK_DURATION_MS = 30_000;
const LOOP_RESET_TOLERANCE_S = 3;

export function makeTrackKey(artistName: string, trackName: string): string {
	return `${artistName.toLowerCase()}::${trackName.toLowerCase()}`;
}

export function shouldAccumulate(deltaS: number, wallElapsedS?: number): boolean {
	if (deltaS <= 0) return false;
	if (wallElapsedS === undefined || !Number.isFinite(wallElapsedS) || wallElapsedS < 0) {
		return deltaS < SEEK_TOLERANCE_S;
	}
	return Math.abs(deltaS - wallElapsedS) <= SEEK_TOLERANCE_S;
}

/**
 * Milliseconds of listening to credit for one progress advance, clamped to
 * wall-clock elapsed time (+ 1 s clock slack) and the track's remaining length.
 */
export function accumulateStepMs(
	deltaS: number,
	wallElapsedS: number,
	accumulatedMs: number,
	durationMs: number
): number {
	if (!shouldAccumulate(deltaS, wallElapsedS)) return 0;
	const safeWallS = Number.isFinite(wallElapsedS) && wallElapsedS >= 0 ? wallElapsedS : 0;
	const advanceMs = Math.min(deltaS, safeWallS + 1) * 1000;
	if (durationMs > 0) {
		return Math.min(advanceMs, Math.max(0, durationMs - accumulatedMs));
	}
	return advanceMs;
}

export function isLoopReset(
	prevProgressS: number,
	currentProgressS: number,
	durationMs: number
): boolean {
	if (durationMs <= 0 || prevProgressS <= 0) return false;
	const durationS = durationMs / 1000;
	return (
		prevProgressS >= durationS - LOOP_RESET_TOLERANCE_S && currentProgressS < LOOP_RESET_TOLERANCE_S
	);
}

export function shouldSendNowPlaying(accumulatedMs: number, alreadySent: boolean): boolean {
	return !alreadySent && accumulatedMs >= NOW_PLAYING_DEBOUNCE_MS;
}

function getScrobbleThreshold(durationMs: number): number {
	const halfDuration = durationMs * SCROBBLE_PERCENT_THRESHOLD;
	return Math.min(halfDuration, SCROBBLE_TIME_THRESHOLD_MS);
}

export function shouldScrobble(
	accumulatedMs: number,
	durationMs: number,
	alreadyScrobbled: boolean
): boolean {
	if (alreadyScrobbled) return false;
	if (durationMs < MIN_TRACK_DURATION_MS) return false;
	return accumulatedMs >= getScrobbleThreshold(durationMs);
}

const MAX_SCROBBLE_RETRIES = 3;
const SCROBBLE_RETRY_BASE_MS = 5_000;

/** The pause before retrying a failed submit, or null once the play has used its retries. */
export function scrobbleRetryDelayMs(failures: number): number | null {
	if (failures > MAX_SCROBBLE_RETRIES) return null;
	return SCROBBLE_RETRY_BASE_MS * 2 ** (failures - 1);
}

export function formatServiceTooltip(
	scrobbleStatus: string,
	serviceDetail: Record<string, { queued: boolean }> | null
): string {
	if (scrobbleStatus === 'tracking') return 'Tracking';
	if (!serviceDetail || Object.keys(serviceDetail).length === 0) {
		return scrobbleStatus === 'scrobbled' ? 'Scrobbled' : 'Scrobble failed';
	}
	const queued = Object.entries(serviceDetail)
		.filter(([, v]) => v.queued)
		.map(([k]) => (k === 'lastfm' ? 'Last.fm' : k === 'listenbrainz' ? 'ListenBrainz' : k));
	const failed = Object.entries(serviceDetail)
		.filter(([, v]) => !v.queued)
		.map(([k]) => (k === 'lastfm' ? 'Last.fm' : k === 'listenbrainz' ? 'ListenBrainz' : k));
	const parts: string[] = [];
	if (queued.length) parts.push(`Scrobbling to ${queued.join(', ')}`);
	if (failed.length) parts.push(`Failed: ${failed.join(', ')}`);
	return parts.join(' · ') || 'Scrobbled';
}

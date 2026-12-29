import type { components } from '$lib/api/v3/openapi';

type Schemas = components['schemas'];

export type AlbumIntegrityStatus = Schemas['AlbumIntegrityStatus'];
export type FlacMd5Status = Schemas['FlacMd5Status'];
export type TranscodeVerdict = Schemas['TranscodeVerdict'];

export interface HealthBadge {
	readonly label: string;
	readonly tone: 'success' | 'warning' | 'info' | 'error';
}

export interface TrackHealthFields {
	readonly flac_md5_status?: FlacMd5Status | null;
	readonly transcode_verdict?: TranscodeVerdict | null;
	readonly bit_depth_padded?: boolean | null;
}

/** Formats a measured Pleasurize/TT DR14 score as `DR11`, or null when absent. */
export function formatDrBadge(drScore: number | null | undefined): string | null {
	return drScore != null && Number.isFinite(drScore) ? `DR${Math.round(drScore)}` : null;
}

/**
 * Controlled Chaos semantic tone for DR badges:
 * - DR11+ -> teal (`success`)
 * - DR7-10 -> neutral (`neutral`)
 * - DR0-6 -> amber (`warning`)
 * Never acid (`action`).
 */
export function drBadgeTone(drScore: number | null | undefined): 'success' | 'neutral' | 'warning' {
	if (drScore == null || !Number.isFinite(drScore)) return 'neutral';
	const rounded = Math.round(drScore);
	if (rounded >= 11) return 'success';
	if (rounded <= 6) return 'warning';
	return 'neutral';
}

/** Compact album-level mastering integrity chip (null on unmeasured or lossy-only albums). */
export function albumIntegrityChip(
	status: AlbumIntegrityStatus | null | undefined
): HealthBadge | null {
	switch (status) {
		case 'verified':
			return { label: 'Verified', tone: 'success' };
		case 'suspect':
			return { label: 'Suspect transcode', tone: 'warning' };
		case 'padded':
			return { label: 'Padded 24-bit', tone: 'info' };
		case 'corrupt':
			return { label: 'Corrupt', tone: 'error' };
		default:
			return null;
	}
}

/** Compact anomaly chip for inline album track rows (stays null on healthy/unmeasured tracks). */
export function trackAnomalyChip(track: TrackHealthFields | null | undefined): HealthBadge | null {
	if (!track) return null;
	if (track.flac_md5_status === 'fail') return { label: 'Corrupt MD5', tone: 'error' };
	if (track.transcode_verdict === 'suspect') return { label: 'Suspect', tone: 'warning' };
	if (track.bit_depth_padded === true) return { label: 'Padded 24-bit', tone: 'info' };
	return null;
}

/** Full per-track health chip (anomalies first, else `Verified` when v3-checked clean). */
export function trackHealthChip(track: TrackHealthFields | null | undefined): HealthBadge | null {
	const anomaly = trackAnomalyChip(track);
	if (anomaly) return anomaly;
	if (!track) return null;
	if (track.flac_md5_status === 'pass' || track.transcode_verdict === 'clean') {
		return { label: 'Verified', tone: 'success' };
	}
	return null;
}

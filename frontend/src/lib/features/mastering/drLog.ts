import { formatDurationSec, formatSampleRate } from '$lib/utils/formatting';

export type DrSemanticTone = 'success' | 'neutral' | 'warning';

/**
 * Controlled Chaos semantic tone for Pleasurize/TT DR14 values:
 * - DR11+ -> teal (`success`)
 * - DR7-10 -> neutral (`neutral`)
 * - DR0-6 -> amber (`warning`)
 * Never acid (`action`).
 */
export function drSemanticTone(drScore: number | null | undefined): DrSemanticTone {
	if (drScore == null || !Number.isFinite(drScore)) return 'neutral';
	const rounded = Math.round(drScore);
	if (rounded >= 11) return 'success';
	if (rounded <= 6) return 'warning';
	return 'neutral';
}

/** Short plain-English dynamic range descriptor. */
export function drDescriptor(drScore: number | null | undefined): string {
	if (drScore == null || !Number.isFinite(drScore)) return 'Unmeasured';
	const rounded = Math.round(drScore);
	if (rounded >= 14) return 'Very dynamic';
	if (rounded >= 11) return 'Dynamic';
	if (rounded >= 8) return 'Moderate';
	if (rounded >= 7) return 'Compressed';
	return 'Heavily compressed';
}

/** Formats an album DR range (`DR11` or `DR9-DR13`) when min/max/mean exist. */
export function formatDrRange(
	drMean: number | null | undefined,
	drMin?: number | null,
	drMax?: number | null
): string | null {
	const hasMin = drMin != null && Number.isFinite(drMin);
	const hasMax = drMax != null && Number.isFinite(drMax);
	if (hasMin && hasMax) {
		const lo = Math.round(drMin);
		const hi = Math.round(drMax);
		if (lo !== hi) return `DR${lo}-DR${hi}`;
		return `DR${lo}`;
	}
	if (drMean != null && Number.isFinite(drMean)) {
		return `DR${Math.round(drMean)}`;
	}
	return null;
}

export interface DrLogTrack {
	readonly disc_number: number;
	readonly track_number: number;
	readonly title: string;
	readonly duration_seconds?: number | null;
	readonly dr_score?: number | null;
	readonly true_peak_dbtp?: number | null;
	readonly lra_lu?: number | null;
	readonly plr_db?: number | null;
	readonly format?: string | null;
	readonly bit_depth?: number | null;
	readonly sample_rate?: number | null;
}

export interface DrLogAlbum {
	readonly title: string;
	readonly artist_name: string;
	readonly year?: number | null;
	readonly dr_score?: number | null;
	readonly dr_min?: number | null;
	readonly dr_max?: number | null;
}

function padRight(value: string, width: number): string {
	return value.length >= width ? value : value + ' '.repeat(width - value.length);
}

function padLeft(value: string, width: number): string {
	return value.length >= width ? value : ' '.repeat(width - value.length) + value;
}

/**
 * Generates a standard foobar2000 / DR Database style plain-text DR log for
 * clipboard export (`Copy DR.txt`). Uses hyphens only and real measured figures.
 */
export function buildDrLogText(album: DrLogAlbum, tracks: readonly DrLogTrack[]): string {
	const sorted = [...tracks].sort(
		(a, b) => a.disc_number - b.disc_number || a.track_number - b.track_number
	);
	const measured = sorted.filter((t) => t.dr_score != null && Number.isFinite(t.dr_score));
	const officialDr =
		album.dr_score != null && Number.isFinite(album.dr_score)
			? Math.round(album.dr_score)
			: measured.length > 0
				? Math.round(measured.reduce((sum, t) => sum + (t.dr_score ?? 0), 0) / measured.length)
				: null;

	const firstWithSpec = sorted.find((t) => t.sample_rate || t.bit_depth || t.format);
	const specParts: string[] = [];
	if (firstWithSpec?.format) specParts.push(firstWithSpec.format.toUpperCase());
	if (firstWithSpec?.bit_depth) specParts.push(`${firstWithSpec.bit_depth}-bit`);
	if (firstWithSpec?.sample_rate) {
		const rate = formatSampleRate(firstWithSpec.sample_rate);
		if (rate) specParts.push(rate);
	}

	const headerLines = [
		'DroppedNeedle Dynamic Range Log (TT DR14 / ITU-R BS.1770-4)',
		'--------------------------------------------------------------------------------',
		`Artist:   ${album.artist_name}`,
		`Album:    ${album.title}${album.year ? ` (${album.year})` : ''}`,
		...(specParts.length > 0 ? [`Format:   ${specParts.join(' / ')}`] : []),
		'--------------------------------------------------------------------------------',
		'',
		`${padRight('DR', 6)} ${padRight('True Peak', 11)} ${padRight('PLR', 9)} ${padRight('LRA', 8)} ${padRight('Duration', 9)} Track`,
		'--------------------------------------------------------------------------------'
	];

	const multiDisc = new Set(sorted.map((t) => t.disc_number)).size > 1;
	const rowLines = sorted.map((track) => {
		const drCol =
			track.dr_score != null && Number.isFinite(track.dr_score)
				? `DR${Math.round(track.dr_score)}`
				: 'DR--';
		const tpCol =
			track.true_peak_dbtp != null && Number.isFinite(track.true_peak_dbtp)
				? `${track.true_peak_dbtp >= 0 ? '+' : ''}${track.true_peak_dbtp.toFixed(2)} dB`
				: '--';
		const plrCol =
			track.plr_db != null && Number.isFinite(track.plr_db)
				? `${track.plr_db.toFixed(1)} dB`
				: '--';
		const lraCol =
			track.lra_lu != null && Number.isFinite(track.lra_lu)
				? `${track.lra_lu.toFixed(1)} LU`
				: '--';
		const durCol = formatDurationSec(track.duration_seconds ?? null, '--:--');
		const num = multiDisc
			? `${track.disc_number}-${String(track.track_number).padStart(2, '0')}`
			: String(track.track_number).padStart(2, '0');
		return `${padRight(drCol, 6)} ${padLeft(tpCol, 10)}  ${padLeft(plrCol, 8)}  ${padLeft(lraCol, 7)}  ${padLeft(durCol, 8)}  ${num} - ${track.title}`;
	});

	const minDr =
		album.dr_min != null && Number.isFinite(album.dr_min)
			? Math.round(album.dr_min)
			: measured.length > 0
				? Math.round(Math.min(...measured.map((t) => t.dr_score!)))
				: null;
	const maxDr =
		album.dr_max != null && Number.isFinite(album.dr_max)
			? Math.round(album.dr_max)
			: measured.length > 0
				? Math.round(Math.max(...measured.map((t) => t.dr_score!)))
				: null;

	const footerLines = [
		'--------------------------------------------------------------------------------',
		`Number of tracks:  ${sorted.length} (${measured.length} measured)`,
		`Official DR value: ${officialDr != null ? `DR${officialDr}` : 'Unmeasured'}${
			minDr != null && maxDr != null && minDr !== maxDr ? ` (range DR${minDr}-DR${maxDr})` : ''
		}`,
		'================================================================================'
	];

	return [...headerLines, ...rowLines, ...footerLines].join('\n');
}

import type { AlbumDetailView, TrackView } from '$lib/features/library/queries/types';
import { formatDrRange } from '$lib/features/mastering/drLog';
import type { TrackLoudness } from '$lib/features/player/queries/loudness';
import { formatSampleRate } from '$lib/utils/formatting';
import { isLosslessCodec } from '$lib/utils/losslessCodecs';

// DroppedNeedle computes ReplayGain against the -18.0 LUFS reference (`gain = -18 - lufs`).
const LOUDNESS_REFERENCE_LUFS = -18;

function formatKhzNumber(hz: number): string {
	const khz = hz / 1000;
	return Number.isInteger(khz) ? String(khz) : khz.toFixed(1);
}

/**
 * Quiet mono technical receipt segments for a local album header, built strictly
 * from probed file metadata and measured loudness. Missing fields are omitted;
 * returns an empty array when no files or technical metadata exist.
 */
export function buildAlbumTechReceipt(
	album:
		| (Pick<AlbumDetailView, 'format' | 'bit_rate' | 'track_count'> & {
				dr_score?: number | null;
				dr_min?: number | null;
				dr_max?: number | null;
		  })
		| null
		| undefined,
	tracks: readonly (Pick<TrackView, 'format' | 'bit_depth' | 'sample_rate' | 'bit_rate'> & {
		plr_db?: number | null;
	})[],
	loudness:
		| Pick<
				TrackLoudness,
				| 'album_gain_db'
				| 'track_gain_db'
				| 'album_dr_score'
				| 'album_dr_min'
				| 'album_dr_max'
				| 'dr_score'
				| 'plr_db'
		  >
		| null
		| undefined
): string[] {
	if (!album || album.track_count <= 0) return [];

	const parts: string[] = [];

	const rawFormat = album.format?.trim().toLowerCase() ?? '';
	const trackFormats = [
		...new Set(
			tracks.map((t) => t.format?.trim().toLowerCase()).filter((f): f is string => Boolean(f))
		)
	];
	const effectiveFormat =
		rawFormat ||
		(trackFormats.length === 1 ? trackFormats[0] : trackFormats.length > 1 ? 'mixed' : '');

	if (effectiveFormat) {
		parts.push(effectiveFormat === 'mixed' ? 'Mixed formats' : effectiveFormat.toUpperCase());
	}

	const bitDepths = [
		...new Set(
			tracks
				.map((t) => t.bit_depth)
				.filter((d): d is number => d != null && Number.isFinite(d) && d > 0)
		)
	].sort((a, b) => a - b);

	const sampleRates = [
		...new Set(
			tracks
				.map((t) => t.sample_rate)
				.filter((sr): sr is number => sr != null && Number.isFinite(sr) && sr > 0)
		)
	].sort((a, b) => a - b);

	const lossless = isLosslessCodec(effectiveFormat) || bitDepths.length > 0;

	const depthLabel =
		bitDepths.length === 1
			? `${bitDepths[0]}-bit`
			: bitDepths.length > 1
				? `${bitDepths[0]}-${bitDepths.at(-1)}-bit`
				: '';

	const rateLabel =
		sampleRates.length === 1
			? formatSampleRate(sampleRates[0])
			: sampleRates.length > 1
				? `${formatKhzNumber(sampleRates[0])}-${formatSampleRate(sampleRates.at(-1))}`
				: '';

	if (lossless) {
		if (depthLabel && rateLabel) parts.push(`${depthLabel} / ${rateLabel}`);
		else if (depthLabel) parts.push(depthLabel);
		else if (rateLabel) parts.push(rateLabel);
	} else {
		const albumKbps =
			album.bit_rate != null && Number.isFinite(album.bit_rate) && album.bit_rate > 0
				? Math.round(album.bit_rate)
				: null;
		const trackBitrates = [
			...new Set(
				tracks
					.map((t) => t.bit_rate)
					.filter((b): b is number => b != null && Number.isFinite(b) && b > 0 && b <= 10_000)
					.map((b) => Math.round(b))
			)
		];
		const kbps = albumKbps ?? (trackBitrates.length === 1 ? trackBitrates[0] : null);
		if (kbps) parts.push(`${kbps} kbps`);
		if (rateLabel) parts.push(rateLabel);
	}

	const gainDb =
		loudness?.album_gain_db != null && Number.isFinite(loudness.album_gain_db)
			? loudness.album_gain_db
			: tracks.length === 1 &&
				  loudness?.track_gain_db != null &&
				  Number.isFinite(loudness.track_gain_db)
				? loudness.track_gain_db
				: null;

	if (gainDb != null) {
		const rawLufs = LOUDNESS_REFERENCE_LUFS - gainDb;
		const lufs = Math.abs(rawLufs) < 0.05 ? 0 : rawLufs;
		parts.push(`${lufs.toFixed(1)} LUFS`);
	}

	const drMean =
		album.dr_score != null && Number.isFinite(album.dr_score)
			? album.dr_score
			: loudness?.album_dr_score != null && Number.isFinite(loudness.album_dr_score)
				? loudness.album_dr_score
				: tracks.length === 1 && loudness?.dr_score != null && Number.isFinite(loudness.dr_score)
					? loudness.dr_score
					: null;
	const drMin = album.dr_min ?? loudness?.album_dr_min ?? null;
	const drMax = album.dr_max ?? loudness?.album_dr_max ?? null;
	const drText = formatDrRange(drMean, drMin, drMax);
	if (drText) {
		parts.push(drText);
	}

	const trackPlrs = tracks
		.map((t) => t.plr_db)
		.filter((v): v is number => v != null && Number.isFinite(v));
	const plrVal =
		trackPlrs.length > 0
			? trackPlrs.reduce((sum, v) => sum + v, 0) / trackPlrs.length
			: tracks.length === 1 && loudness?.plr_db != null && Number.isFinite(loudness.plr_db)
				? loudness.plr_db
				: null;
	if (plrVal != null) {
		parts.push(`PLR ${plrVal.toFixed(1)} dB`);
	}

	return parts;
}

// Presentation helpers for the Audio Health tab: issue badges and facts,
// dismissal records, live replacement stages, bulk breakdowns and toast copy.
import type {
	AudioHealthAlbumGroup,
	AudioHealthCategory,
	AudioHealthDismissalCategory,
	AudioHealthGroupBy,
	AudioHealthItem,
	AudioHealthReplaceResponse,
	AudioHealthReplaceStage,
	AudioHealthResponse
} from '../queries/AudioHealthQueries.svelte';

export const MAX_STORED_DISMISSALS = 50;
export const MAX_BULK_REPLACE = 100;
export const NO_SOURCE_TITLE =
	'No download source is configured. Turn one on in Settings, Sources.';

const DISMISSAL_CATS = new Set<AudioHealthDismissalCategory>([
	'suspect_transcode',
	'padded_bit_depth',
	'upsampled_hires',
	'playback_failed'
]);

export interface DismissedRecord {
	readonly key: string;
	readonly label: string;
	readonly track_id?: string;
	readonly album_id?: string;
	readonly category: AudioHealthDismissalCategory;
}

export interface ReplaceDialogAlbumRow {
	readonly albumId: string;
	readonly albumTitle: string;
	readonly artistName: string;
	readonly trackCount: number;
}

export interface ReplaceDialogSkipped {
	readonly unmatchedAlbum: number;
	readonly missingEdition: number;
	readonly unplacedTrack: number;
	readonly alreadyActive: number;
}

export interface CategoryFilter {
	readonly id: AudioHealthCategory;
	readonly label: string;
	readonly count: number;
	readonly tone: 'default' | 'error' | 'warning' | 'info';
	readonly informational?: boolean;
}

export interface ReceiptCell {
	figure: string;
	label: string;
	total?: boolean;
}

export const GROUP_OPTIONS: { value: AudioHealthGroupBy; label: string }[] = [
	{ value: 'track', label: 'Tracks' },
	{ value: 'album', label: 'Group by album' }
];

export function countWord(n: number, one: string, many: string): string {
	return `${n.toLocaleString()} ${n === 1 ? one : many}`;
}

export function buildCategoryFilters(
	counts: AudioHealthResponse['counts'],
	totalFindings: number,
	upsampledCount: number
): CategoryFilter[] {
	return [
		{ id: 'all', label: 'All findings', count: totalFindings, tone: 'default' },
		{ id: 'corrupt_md5', label: 'Corrupt MD5', count: counts.corrupt_md5, tone: 'error' },
		{
			id: 'unmeasurable',
			label: 'Truncated / unreadable',
			count: counts.unmeasurable,
			tone: 'error'
		},
		{
			id: 'playback_failed',
			label: 'Playback failures (30d)',
			count: counts.playback_failed,
			tone: 'warning'
		},
		{
			id: 'suspect_transcode',
			label: 'Suspect transcodes',
			count: counts.suspect_transcode,
			tone: 'warning'
		},
		{
			id: 'padded_bit_depth',
			label: 'Padded 24-bit',
			count: counts.padded_bit_depth,
			tone: 'info'
		},
		{
			id: 'upsampled_hires',
			label: 'Upsampled hi-res (info)',
			count: upsampledCount,
			tone: 'info',
			informational: true
		}
	];
}

export function buildReceiptCells(
	attentionCount: number,
	totalFindings: number,
	cleanChecksCount: number,
	upsampledCount: number,
	activeQueuedCount: number
): ReceiptCell[] {
	const list: ReceiptCell[] = [
		{ figure: attentionCount.toLocaleString(), label: 'Needs attention', total: true },
		{ figure: totalFindings.toLocaleString(), label: 'Active findings' }
	];
	if (cleanChecksCount > 0) {
		list.push({ figure: `${cleanChecksCount} / 5`, label: 'Clean checks' });
	}
	if (upsampledCount > 0) {
		list.push({
			figure: upsampledCount.toLocaleString(),
			label: 'Upsampled hi-res (info)'
		});
	}
	if (activeQueuedCount > 0) {
		list.push({
			figure: activeQueuedCount.toLocaleString(),
			label: 'Queued replacements'
		});
	}
	return list;
}

export function dedupeTracks(tracks: readonly AudioHealthItem[]): AudioHealthItem[] {
	const seen = new Set<string>();
	const unique: AudioHealthItem[] = [];
	for (const item of tracks) {
		if (seen.has(item.track_id)) continue;
		seen.add(item.track_id);
		unique.push(item);
	}
	return unique;
}

export function isDismissableCategory(
	cat: AudioHealthCategory
): cat is AudioHealthDismissalCategory {
	return (
		cat === 'suspect_transcode' ||
		cat === 'padded_bit_depth' ||
		cat === 'upsampled_hires' ||
		cat === 'playback_failed'
	);
}

export function parseDismissedRecords(raw: string | null): DismissedRecord[] {
	if (!raw) return [];
	try {
		const parsed = JSON.parse(raw) as unknown;
		if (!Array.isArray(parsed)) return [];
		const out: DismissedRecord[] = [];
		for (const entry of parsed) {
			if (typeof entry !== 'object' || entry === null) continue;
			const rec = entry as Record<string, unknown>;
			if (
				typeof rec.key !== 'string' ||
				typeof rec.label !== 'string' ||
				typeof rec.category !== 'string' ||
				!DISMISSAL_CATS.has(rec.category as AudioHealthDismissalCategory)
			) {
				continue;
			}
			out.push({
				key: rec.key,
				label: rec.label,
				track_id: typeof rec.track_id === 'string' ? rec.track_id : undefined,
				album_id: typeof rec.album_id === 'string' ? rec.album_id : undefined,
				category: rec.category as AudioHealthDismissalCategory
			});
		}
		return out.slice(0, MAX_STORED_DISMISSALS);
	} catch {
		return [];
	}
}

export function issueBadge(
	category: AudioHealthCategory,
	unmeasurableReason?: AudioHealthItem['unmeasurable_reason']
): { label: string; tone: 'error' | 'warning' | 'info' | 'neutral' } {
	switch (category) {
		case 'corrupt_md5':
			return { label: 'Corrupt MD5', tone: 'error' };
		case 'unmeasurable':
			return {
				label: unmeasurableReason === 'truncated' ? 'Truncated' : 'Unreadable',
				tone: 'error'
			};
		case 'playback_failed':
			return { label: 'Playback failed', tone: 'warning' };
		case 'suspect_transcode':
			return { label: 'Suspect transcode', tone: 'warning' };
		case 'padded_bit_depth':
			return { label: 'Padded 24-bit', tone: 'info' };
		case 'upsampled_hires':
			return { label: 'Upsampled hi-res', tone: 'info' };
		default:
			return { label: 'Issue', tone: 'neutral' };
	}
}

export function issueFact(item: AudioHealthItem): string {
	switch (item.category) {
		case 'corrupt_md5':
			return 'STREAMINFO MD5 mismatch (possible bitrot or damaged frame)';
		case 'unmeasurable': {
			switch (item.unmeasurable_reason) {
				case 'truncated':
					return 'Truncated stream (ended before expected frame count)';
				case 'out_of_time':
					return 'Analysis timed out before finishing';
				case 'reshaped':
					return 'File format or channel layout changed mid-stream';
				default:
					return 'Undecodable audio stream';
			}
		}
		case 'playback_failed': {
			const n = item.playback_fail_count ?? 1;
			return `Failed ${n} ${n === 1 ? 'time' : 'times'} during playback in the last 30 days`;
		}
		case 'suspect_transcode': {
			const parts: string[] = [];
			if (item.spectral_cutoff_hz != null) {
				parts.push(`${(item.spectral_cutoff_hz / 1000).toFixed(1)} kHz cliff`);
			} else {
				parts.push('Sharp high-frequency cutoff');
			}
			if (item.transcode_confidence != null) {
				parts.push(`${Math.round(item.transcode_confidence * 100)}% confidence`);
			}
			return parts.join(' · ');
		}
		case 'padded_bit_depth': {
			const eff = item.effective_bit_depth ?? 16;
			const container = item.bit_depth ?? 24;
			const fmt = item.file_format ? ` ${item.file_format.toUpperCase()}` : '';
			return `${eff}-bit audio zero-padded in ${container}-bit${fmt}`;
		}
		case 'upsampled_hires': {
			const rateKhz = item.sample_rate ? `${(item.sample_rate / 1000).toFixed(1)} kHz` : 'hi-res';
			const cut = item.spectral_cutoff_hz
				? `band-limited near ${(item.spectral_cutoff_hz / 1000).toFixed(1)} kHz`
				: 'no energy above CD band';
			return `Informational: ${rateKhz} file ${cut}`;
		}
		default:
			return item.relative_path;
	}
}

export function albumGroupFact(group: AudioHealthAlbumGroup): string {
	const parts = [`${group.track_count} ${group.track_count === 1 ? 'track' : 'tracks'}`];
	if (group.median_cutoff_hz != null) {
		parts.push(`median ${(group.median_cutoff_hz / 1000).toFixed(1)} kHz cliff`);
	}
	if (group.median_confidence != null) {
		parts.push(`${Math.round(group.median_confidence * 100)}% confidence`);
	}
	return parts.join(' · ');
}

export function stageLabel(stage: AudioHealthReplaceStage): string {
	switch (stage) {
		case 'queued':
			return 'Queued';
		case 'searching':
			return 'Searching';
		case 'awaiting_review':
			return 'Needs review';
		case 'downloading':
			return 'Downloading';
		case 'importing':
			return 'Importing';
	}
}

export function stageTone(
	stage: AudioHealthReplaceStage
): 'neutral' | 'info' | 'warning' | 'success' {
	switch (stage) {
		case 'queued':
			return 'neutral';
		case 'searching':
			return 'info';
		case 'awaiting_review':
			return 'warning';
		case 'downloading':
			return 'info';
		case 'importing':
			return 'info';
	}
}

export function selectionStatusText(count: number, albumCount: number): string {
	if (count === 0) return 'None selected';
	const albums = `${albumCount} ${albumCount === 1 ? 'album' : 'albums'}`;
	if (count >= MAX_BULK_REPLACE) return `${MAX_BULK_REPLACE} / ${MAX_BULK_REPLACE} max · ${albums}`;
	return `${count} ${count === 1 ? 'track' : 'tracks'} · ${albums}`;
}

export function buildAlbumBreakdown(
	ids: readonly string[],
	tracks: readonly AudioHealthItem[]
): ReplaceDialogAlbumRow[] {
	const wanted = new Set(ids);
	const byAlbum = new Map<string, ReplaceDialogAlbumRow>();
	for (const item of tracks) {
		if (!wanted.has(item.track_id)) continue;
		const row = byAlbum.get(item.album_id);
		if (row) {
			byAlbum.set(item.album_id, { ...row, trackCount: row.trackCount + 1 });
		} else {
			byAlbum.set(item.album_id, {
				albumId: item.album_id,
				albumTitle: item.album_title,
				artistName: item.artist_name,
				trackCount: 1
			});
		}
	}
	return [...byAlbum.values()].sort(
		(a, b) => a.artistName.localeCompare(b.artistName) || a.albumTitle.localeCompare(b.albumTitle)
	);
}

export function skippedForGroup(
	group: AudioHealthAlbumGroup,
	selected: readonly string[],
	isActive: (item: AudioHealthItem) => boolean
): ReplaceDialogSkipped {
	const wanted = new Set(selected);
	let unmatchedAlbum = 0;
	let missingEdition = 0;
	let unplacedTrack = 0;
	let alreadyActive = 0;
	for (const track of group.tracks) {
		if (wanted.has(track.track_id)) continue;
		if (isActive(track)) {
			alreadyActive += 1;
			continue;
		}
		if (track.replaceable) continue;
		switch (track.replace_block_reason) {
			case 'unmatched_album':
				unmatchedAlbum += 1;
				break;
			case 'missing_edition':
				missingEdition += 1;
				break;
			default:
				unplacedTrack += 1;
				break;
		}
	}
	return { unmatchedAlbum, missingEdition, unplacedTrack, alreadyActive };
}

export function skippedDetailText(skipped: AudioHealthReplaceResponse['skipped']): string {
	const parts: string[] = [];
	if (skipped.unmatched_album > 0) {
		parts.push(countWord(skipped.unmatched_album, 'unmatched album', 'unmatched albums'));
	}
	if (skipped.missing_edition > 0) {
		parts.push(countWord(skipped.missing_edition, 'missing edition', 'missing editions'));
	}
	if (skipped.unplaced_track > 0) {
		parts.push(countWord(skipped.unplaced_track, 'unplaced track', 'unplaced tracks'));
	}
	if (skipped.already_active > 0) {
		parts.push(countWord(skipped.already_active, 'already active', 'already active'));
	}
	if (skipped.not_found > 0) {
		parts.push(countWord(skipped.not_found, 'not found', 'not found'));
	}
	return parts.join(', ');
}

export function replaceToastMessage(
	res: AudioHealthReplaceResponse,
	singleTitle?: string
): { message: string; type: 'success' | 'info' } {
	const startedTracks = res.started.reduce((sum, started) => sum + started.track_ids.length, 0);
	const startedAlbums = res.started.length;
	const skipped = res.skipped;
	const skippedTotal =
		skipped.unmatched_album +
		skipped.missing_edition +
		skipped.unplaced_track +
		skipped.already_active +
		skipped.not_found;
	let message: string;
	if (startedAlbums === 0) {
		const detail = skippedDetailText(skipped);
		if (skipped.already_active > 0) {
			message = detail
				? `Already queued for replacement: ${detail}.`
				: 'Already queued for replacement.';
		} else if (skippedTotal > 0) {
			message = `No replacements started (${skippedTotal} skipped): ${detail}.`;
		} else {
			message = 'No replacements started.';
		}
	} else if (singleTitle && startedTracks === 1) {
		message = `Started replacement search for "${singleTitle}".`;
	} else {
		message = `Queued ${countWord(startedAlbums, 'album search', 'album searches')} covering ${countWord(startedTracks, 'track', 'tracks')}.`;
	}
	if (startedAlbums > 0 && skippedTotal > 0) {
		message += ` Skipped ${skippedTotal}: ${skippedDetailText(skipped)}.`;
	}
	return { message, type: startedAlbums > 0 ? 'success' : 'info' };
}

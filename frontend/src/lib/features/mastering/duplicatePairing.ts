import type { ComparatorPair } from './MasteringComparatorModal.svelte';

export interface DuplicateTrackCandidate {
	readonly id: string;
	readonly title: string;
	readonly artist_name: string;
	readonly album_title: string;
	readonly disc_number: number;
	readonly track_number: number;
	readonly recording_mbid?: string | null;
	readonly format?: string | null;
	readonly bit_depth?: number | null;
	readonly sample_rate?: number | null;
	readonly bit_rate?: number | null;
	readonly dr_score?: number | null;
	readonly lra_lu?: number | null;
	readonly true_peak_dbtp?: number | null;
	readonly plr_db?: number | null;
}

export interface DuplicatePairGroup {
	readonly id: string;
	readonly kind: 'albums' | 'recordings';
}

export interface DuplicatePairCopyLabel {
	readonly title: string;
	readonly formats: readonly string[];
}

function normalizeTitle(title: string): string {
	return title
		.toLowerCase()
		.replace(/\([^)]*\)|\[[^\]]*\]/g, ' ')
		.replace(/[^a-z0-9]+/g, ' ')
		.trim();
}

function toSide(track: DuplicateTrackCandidate, label: string) {
	return {
		label,
		title: track.title,
		subtitle: `${track.artist_name} · ${track.album_title}`,
		source: { kind: 'track' as const, trackId: track.id },
		format: track.format,
		bitDepth: track.bit_depth,
		sampleRate: track.sample_rate,
		bitRate: track.bit_rate,
		drScore: track.dr_score,
		lraLu: track.lra_lu,
		truePeakDbtp: track.true_peak_dbtp,
		plrDb: track.plr_db
	};
}

/**
 * Pairs tracks between two duplicate copies for the A/B Mastering Comparator.
 *
 * - For `recordings` duplicate groups (e.g. Studio Album vs Greatest Hits),
 *   extracts `targetMbid = group.id.replace(/^recording:/, '')` and pairs
 *   STRICTLY tracks matching `recording_mbid === targetMbid` (or exact
 *   normalized title match if one side lacks an MBID) - NEVER blind disc/track
 *   numbers across different albums!
 * - For `albums` duplicate groups (two editions of the same album), matches by
 *   `recording_mbid`, then normalized title, then `(disc_number, track_number)`.
 */
export function pairDuplicateTracks(
	group: DuplicatePairGroup,
	copyA: DuplicatePairCopyLabel,
	copyB: DuplicatePairCopyLabel,
	tracksA: readonly DuplicateTrackCandidate[],
	tracksB: readonly DuplicateTrackCandidate[]
): ComparatorPair[] {
	const labelA = `${copyA.title} (${copyA.formats.join('/').toUpperCase() || 'Copy A'})`;
	const labelB = `${copyB.title} (${copyB.formats.join('/').toUpperCase() || 'Copy B'})`;
	const pairs: ComparatorPair[] = [];

	if (group.kind === 'recordings') {
		const targetMbid = group.id.replace(/^recording:/, '').trim();
		let matchA = targetMbid ? (tracksA.find((t) => t.recording_mbid === targetMbid) ?? null) : null;
		let matchB = targetMbid ? (tracksB.find((t) => t.recording_mbid === targetMbid) ?? null) : null;

		if (matchA && !matchB) {
			const normA = normalizeTitle(matchA.title);
			if (normA) matchB = tracksB.find((b) => normalizeTitle(b.title) === normA) ?? null;
		} else if (!matchA && matchB) {
			const normB = normalizeTitle(matchB.title);
			if (normB) matchA = tracksA.find((a) => normalizeTitle(a.title) === normB) ?? null;
		} else if (!matchA && !matchB) {
			for (const a of tracksA) {
				const normA = normalizeTitle(a.title);
				if (!normA) continue;
				const b = tracksB.find((cand) => normalizeTitle(cand.title) === normA);
				if (b) {
					matchA = a;
					matchB = b;
					break;
				}
			}
		}

		if (matchA && matchB) {
			pairs.push({
				id: `${matchA.id}:${matchB.id}`,
				label: matchA.title,
				sideA: toSide(matchA, labelA),
				sideB: toSide(matchB, labelB)
			});
		}
		return pairs;
	}

	const usedB = new Set<string>();
	for (const tA of tracksA) {
		let tB: DuplicateTrackCandidate | null = null;
		if (tA.recording_mbid) {
			tB = tracksB.find((b) => !usedB.has(b.id) && b.recording_mbid === tA.recording_mbid) ?? null;
		}
		if (!tB) {
			const normA = normalizeTitle(tA.title);
			if (normA) {
				tB = tracksB.find((b) => !usedB.has(b.id) && normalizeTitle(b.title) === normA) ?? null;
			}
		}
		if (!tB) {
			tB =
				tracksB.find(
					(b) =>
						!usedB.has(b.id) &&
						b.disc_number === tA.disc_number &&
						b.track_number === tA.track_number
				) ?? null;
		}
		if (!tB) continue;
		usedB.add(tB.id);
		pairs.push({
			id: `${tA.id}:${tB.id}`,
			label: `${tA.track_number}. ${tA.title}`,
			sideA: toSide(tA, labelA),
			sideB: toSide(tB, labelB)
		});
	}

	return pairs;
}

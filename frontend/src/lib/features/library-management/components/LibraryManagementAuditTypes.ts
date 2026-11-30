import type { LibraryManagementPlanItem } from '$lib/features/library-management/queries/types';
import type { ManagementAuditChangeKind } from './LibraryManagementDisplay';

export type ManagementAuditTone = 'success' | 'warning' | 'error' | 'neutral';

export interface ManagementAuditEntry {
	ordinal: number;
	bundleOrdinal: number;
	trackLabel: string;
	title: string;
	artist: string | null;
	albumTitle: string | null;
	albumArtist: string | null;
	albumId: string | null;
	artistId: string | null;
	albumMbid: string | null;
	albumArtworkVersion: number | null;
	format: string;
	status: string;
	statusTone: ManagementAuditTone;
	reason: string | null;
	reasonCode: string | null;
	changes: ManagementAuditChangeKind[];
	exceptional: boolean;
	sourceRoot: string;
	sourcePath: string | null;
	destinationRoot: string;
	destinationPath: string | null;
	artworkUrl: string | null;
}

export interface ManagementAuditDossier {
	bundleOrdinal: number;
	title: string;
	artist: string;
	artworkUrl: string | null;
	albumId: string | null;
	artistId: string | null;
	albumMbid: string | null;
	albumArtworkVersion: number | null;
	entries: ManagementAuditEntry[];
}

function firstDesiredFieldString(item: LibraryManagementPlanItem, name: string): string | null {
	const fields =
		item.desired_document && typeof item.desired_document === 'object'
			? (item.desired_document as { fields?: unknown }).fields
			: null;
	if (!Array.isArray(fields)) return null;
	for (const entry of fields) {
		if (!entry || typeof entry !== 'object') continue;
		const record = entry as { name?: unknown; value?: unknown };
		if (record.name !== name) continue;
		if (typeof record.value === 'string' && record.value.length > 0) return record.value;
		if (Array.isArray(record.value)) {
			const first = record.value.find(
				(candidate): candidate is string => typeof candidate === 'string' && candidate.length > 0
			);
			return first ?? null;
		}
		return null;
	}
	return null;
}

export function managementPlanArtistId(item: LibraryManagementPlanItem): string | null {
	return (
		(item.local_artist_id && item.local_artist_id.length > 0 ? item.local_artist_id : null) ??
		firstDesiredFieldString(item, 'musicbrainz_album_artist_id') ??
		firstDesiredFieldString(item, 'musicbrainz_artist_id')
	);
}

export function groupManagementAuditEntries(
	entries: ManagementAuditEntry[]
): ManagementAuditDossier[] {
	const groups = new Map<number, ManagementAuditEntry[]>();
	for (const entry of entries) {
		const existing = groups.get(entry.bundleOrdinal);
		if (existing) existing.push(entry);
		else groups.set(entry.bundleOrdinal, [entry]);
	}
	return Array.from(groups.entries())
		.sort(([left], [right]) => left - right)
		.map(([bundleOrdinal, group]) => ({
			bundleOrdinal,
			title: group.find((entry) => entry.albumTitle)?.albumTitle ?? `Release ${bundleOrdinal + 1}`,
			artist: group.find((entry) => entry.albumArtist)?.albumArtist ?? 'Unknown artist',
			artworkUrl: group.find((entry) => entry.artworkUrl)?.artworkUrl ?? null,
			albumId: group.find((entry) => entry.albumId)?.albumId ?? null,
			artistId: group.find((entry) => entry.artistId)?.artistId ?? null,
			albumMbid: group.find((entry) => entry.albumMbid)?.albumMbid ?? null,
			albumArtworkVersion:
				group.find((entry) => entry.albumArtworkVersion !== null)?.albumArtworkVersion ?? null,
			entries: group.sort((left, right) => left.ordinal - right.ordinal)
		}));
}

import type {
	LibraryManagementPlanAlbum,
	LibraryManagementPlanItem
} from '$lib/features/library-management/queries/types';
import {
	albumWarnings,
	formatTagFieldLabel,
	isRecord,
	isTagLayoutOnlyChange,
	managementAudioFormat,
	managementReasonLabel,
	managementSidecars
} from './LibraryManagementDisplay';

export type TagPillKind = 'clear' | 'add' | 'set';

export interface TagPill {
	label: string;
	kind: TagPillKind;
}

export interface AlbumTagMutationSummary {
	name: string;
	label: string;
	kind: TagPillKind;
	trackCount: number;
}

export interface ItemArtworkSummary {
	hasEmbed: boolean;
	hasExternal: boolean;
	replacesCover: boolean;
	label: string;
}

export interface SidecarMoveSummary {
	source: string;
	destination: string | null;
}

export interface AlbumDiffSummary {
	sourceFolder: string;
	destFolder: string;
	folderChanged: boolean;
	renames: number;
	tagMutations: number;
	tagLayouts: number;
	embeddedArtCount: number;
	hasExternalArt: boolean;
	replacesCover: boolean;
	lyricsFiles: number;
	generatedLyricsPaths: string[];
	sidecarMoves: SidecarMoveSummary[];
	sidecarFiles: number;
	warnings: string[];
	ops: string;
	hasAnyFileChange: boolean;
}

export type AlbumBlockerKind =
	'edition' | 'external_edit' | 'collision' | 'tags' | 'folder_case' | 'other';

export interface AlbumBlockerInfo {
	item: LibraryManagementPlanItem | null;
	code: string | null;
	message: string | null;
	actionHint: string | null;
	kind: AlbumBlockerKind;
}

export function folderOf(path: string | null | undefined): string {
	if (!path) return '';
	const idx = path.lastIndexOf('/');
	return idx >= 0 ? path.slice(0, idx + 1) : '';
}

export function basenameOf(path: string | null | undefined): string {
	if (!path) return '';
	const idx = path.lastIndexOf('/');
	return idx >= 0 ? path.slice(idx + 1) : path;
}

export function albumFormats(album: LibraryManagementPlanAlbum): string {
	const list: string[] = [];
	for (const item of album.items) {
		const fmt = managementAudioFormat(item)?.toUpperCase();
		if (fmt && fmt !== 'UNKNOWN' && !list.includes(fmt)) list.push(fmt);
	}
	return list.join('/');
}

export function itemArtworkSummary(
	item: LibraryManagementPlanItem,
	albumHasCover: boolean
): ItemArtworkSummary {
	const choices = item.artwork_choices ?? [];
	const hasEmbed =
		choices.some((choice) => choice.output_kind === 'embedded_art') ||
		Boolean(item.diff?.artwork_changed);
	const generated = Array.isArray(item.diff?.generated)
		? (item.diff.generated as Array<{ kind?: string }>)
		: [];
	const removedGenerated = Array.isArray(item.diff?.removed_generated)
		? (item.diff.removed_generated as Array<{ kind?: string }>)
		: [];
	const hasExternal =
		choices.some((choice) => choice.output_kind === 'external_art') ||
		generated.some((entry) => entry.kind === 'artwork');
	const replacesCover =
		removedGenerated.some((entry) => entry.kind === 'artwork') || (hasExternal && albumHasCover);

	let label = albumHasCover ? 'Keep existing' : '-';
	if (replacesCover) label = hasEmbed ? 'Embed + replace' : 'Replace';
	else if (hasEmbed && hasExternal) label = 'Embed + cover';
	else if (hasEmbed) label = 'Embed';
	else if (hasExternal) label = 'Cover';

	return { hasEmbed, hasExternal, replacesCover, label };
}

function classifyMutation(entry: Record<string, unknown>): {
	name: string;
	label: string;
	kind: TagPillKind;
} {
	const name =
		typeof entry.name === 'string' && entry.name.length > 0
			? entry.name
			: typeof entry.field_name === 'string' && entry.field_name.length > 0
				? entry.field_name
				: 'tag';
	const op = typeof entry.operation === 'string' ? entry.operation : 'set';
	const kind: TagPillKind =
		op === 'clear' || op === 'remove'
			? 'clear'
			: op === 'add' || entry.before === null || entry.before === undefined
				? 'add'
				: 'set';
	return { name, label: formatTagFieldLabel(name), kind };
}

export function itemTagPills(item: LibraryManagementPlanItem, max = 4): TagPill[] {
	const raw = item.diff?.field_mutations;
	if (!Array.isArray(raw)) return [];
	return raw
		.filter(isRecord)
		.slice(0, max)
		.map((entry) => {
			const { label, kind } = classifyMutation(entry);
			return { label, kind };
		});
}

export function albumTagMutationSummary(
	album: LibraryManagementPlanAlbum
): AlbumTagMutationSummary[] {
	const byKey = new Map<string, AlbumTagMutationSummary>();
	for (const item of album.items) {
		const raw = item.diff?.field_mutations;
		if (!Array.isArray(raw)) continue;
		const seenInTrack = new Set<string>();
		for (const entry of raw) {
			if (!isRecord(entry)) continue;
			const { name, label, kind } = classifyMutation(entry);
			const key = `${kind}:${name}`;
			if (seenInTrack.has(key)) continue;
			seenInTrack.add(key);
			const existing = byKey.get(key);
			if (existing) {
				existing.trackCount += 1;
			} else {
				byKey.set(key, { name, label, kind, trackCount: 1 });
			}
		}
	}
	return [...byKey.values()];
}

export function albumDiffSummary(
	album: LibraryManagementPlanAlbum,
	hiddenWarnings: string[] = []
): AlbumDiffSummary {
	const firstItem = album.items[0] ?? null;
	const sourceFolder = folderOf(firstItem?.source_relative_path);
	const destFolder = folderOf(firstItem?.destination_relative_path);
	const folderChanged = Boolean(destFolder && destFolder !== sourceFolder);

	let renames = 0;
	let tagMutations = 0;
	let tagLayouts = 0;
	let lyricsFiles = 0;
	let sidecarFiles = 0;
	let embeddedArtCount = 0;
	let hasExternalArt = false;
	let replacesCover = false;
	const generatedLyricsSet = new Set<string>();
	const sidecarSeen = new Set<string>();
	const sidecarMoves: SidecarMoveSummary[] = [];

	for (const item of album.items) {
		if (item.diff?.path_changed) renames += 1;
		const muts = Array.isArray(item.diff?.field_mutations) ? item.diff.field_mutations.length : 0;
		tagMutations += muts;
		if (isTagLayoutOnlyChange(item)) tagLayouts += 1;

		const generated = Array.isArray(item.diff?.generated) ? item.diff.generated : [];
		const removedGenerated = Array.isArray(item.diff?.removed_generated)
			? item.diff.removed_generated
			: [];
		const hasLyrics = [...generated, ...removedGenerated].some(
			(file) => isRecord(file) && file.kind === 'lyrics'
		);
		if (hasLyrics) {
			lyricsFiles += 1;
			for (const file of generated) {
				if (
					isRecord(file) &&
					file.kind === 'lyrics' &&
					typeof file.destination_relative_path === 'string' &&
					file.destination_relative_path
				) {
					generatedLyricsSet.add(file.destination_relative_path);
				}
			}
		}

		const sidecars = managementSidecars(item);
		sidecarFiles += sidecars.length;
		for (const sidecar of sidecars) {
			const source =
				typeof sidecar.source_relative_path === 'string' ? sidecar.source_relative_path : '';
			const destination =
				typeof sidecar.destination_relative_path === 'string'
					? sidecar.destination_relative_path
					: null;
			const key = `${source}->${destination ?? ''}`;
			if ((source || destination) && !sidecarSeen.has(key)) {
				sidecarSeen.add(key);
				sidecarMoves.push({ source: source || 'Sidecar', destination });
			}
		}

		const art = itemArtworkSummary(item, album.has_cover);
		if (art.hasEmbed) embeddedArtCount += 1;
		if (art.hasExternal) hasExternalArt = true;
		if (art.replacesCover) replacesCover = true;
	}

	const warnings = albumWarnings(album.items).filter(
		(warning) => !hiddenWarnings.includes(warning)
	);
	const ops: string[] = [];
	if (folderChanged) ops.push('MOVE');
	if (renames > 0) ops.push(`RENAME ${renames}`);
	if (tagMutations > 0) ops.push(`TAGS ${tagMutations}`);
	if (tagLayouts > 0) ops.push(`TAG LAYOUT ${tagLayouts}`);
	if (embeddedArtCount > 0) ops.push(`ART ${embeddedArtCount}`);
	else if (hasExternalArt && !replacesCover) ops.push('COVER');
	if (lyricsFiles > 0) ops.push(`LYRICS ${lyricsFiles}`);
	if (sidecarFiles > 0) ops.push(`SIDECARS ${sidecarFiles}`);

	const hasAnyFileChange =
		folderChanged ||
		renames > 0 ||
		tagMutations > 0 ||
		tagLayouts > 0 ||
		embeddedArtCount > 0 ||
		hasExternalArt ||
		replacesCover ||
		lyricsFiles > 0 ||
		sidecarFiles > 0;

	return {
		sourceFolder,
		destFolder,
		folderChanged,
		renames,
		tagMutations,
		tagLayouts,
		embeddedArtCount,
		hasExternalArt,
		replacesCover,
		lyricsFiles,
		generatedLyricsPaths: [...generatedLyricsSet],
		sidecarMoves,
		sidecarFiles,
		warnings,
		ops:
			ops.join(' · ') || (album.bucket === 'organized' && !replacesCover ? 'NO FILE CHANGES' : ''),
		hasAnyFileChange
	};
}

export function albumBlockerInfo(album: LibraryManagementPlanAlbum): AlbumBlockerInfo {
	const item =
		album.items.find(
			(entry) =>
				(entry.eligibility === 'blocked' || entry.eligibility === 'stale') &&
				entry.reason_code &&
				entry.reason_code !== 'BUNDLE_BLOCKED'
		) ??
		album.items.find((entry) => entry.eligibility === 'blocked' || entry.eligibility === 'stale') ??
		album.items.find((entry) =>
			Boolean(entry.reason_code && entry.reason_code !== 'BUNDLE_BLOCKED')
		) ??
		album.items.find((entry) => Boolean(entry.reason_code)) ??
		null;

	const code = item?.reason_code ?? null;
	const reasonObj = isRecord(item?.reason) ? item.reason : null;
	const message =
		(typeof reasonObj?.message === 'string' && reasonObj.message.length > 0
			? reasonObj.message
			: null) ?? (code ? managementReasonLabel(code) : null);
	const actionHint =
		typeof reasonObj?.action === 'string' && reasonObj.action.length > 0 ? reasonObj.action : null;

	let kind: AlbumBlockerKind = 'other';
	if (code) {
		if (code === 'FOLDER_CASE_COLLISION') {
			kind = 'folder_case';
		} else if (
			code === 'TAKEN_OVER' ||
			code === 'CHANGED_OUTSIDE' ||
			code === 'FILES_CHANGED_OUTSIDE' ||
			code.includes('EXTERNAL_EDIT') ||
			code.includes('TAKEOVER') ||
			code.includes('TAKEN_OVER') ||
			code.includes('CHANGED_OUTSIDE') ||
			code.includes('MODIFIED_OUTSIDE')
		) {
			kind = 'external_edit';
		} else if (code.includes('COLLISION') || code.includes('OCCUPIED')) {
			kind = 'collision';
		} else if (code.includes('TAG') || code.includes('FORMAT') || code.includes('MALFORMED')) {
			kind = 'tags';
		} else if (
			code === 'TRACK_NOT_MAPPED' ||
			code.includes('IDENTITY') ||
			code.includes('EDITION') ||
			code.includes('UNCONFIRMED') ||
			code.includes('UNMATCHED') ||
			code.includes('RELEASE') ||
			code.includes('TRACK_MAP') ||
			code.includes('NOT_MAPPED')
		) {
			kind = 'edition';
		}
	}

	return { item, code, message, actionHint, kind };
}

export function itemHasChange(item: LibraryManagementPlanItem): boolean {
	if (item.diff?.path_changed) return true;
	if (Array.isArray(item.diff?.field_mutations) && item.diff.field_mutations.length > 0) {
		return true;
	}
	if (isTagLayoutOnlyChange(item)) return true;
	if (item.diff?.artwork_changed) return true;
	if (Array.isArray(item.artwork_choices) && item.artwork_choices.length > 0) return true;
	if (managementSidecars(item).length > 0) return true;
	if (Array.isArray(item.diff?.generated) && item.diff.generated.length > 0) return true;
	return item.eligibility === 'blocked' || item.eligibility === 'stale';
}

export function firstChangedTrack(
	album: LibraryManagementPlanAlbum
): LibraryManagementPlanItem | null {
	return album.items.find(itemHasChange) ?? album.items[0] ?? null;
}

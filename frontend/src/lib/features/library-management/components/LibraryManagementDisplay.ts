import type {
	LibraryManagementPlanItem,
	LibraryManagementProfile,
	LibraryManagementPreviewDetailResponse,
	LibraryManagementRootOverrides,
	ManagementListScope,
	ManagementSummary
} from '$lib/features/library-management/queries/types';

export interface ManagementFieldDiff {
	name: string;
	operation: string;
	before: unknown;
	after: unknown;
	representationLoss: string | null;
}

export interface ManagementScrubbedRawTag {
	key: string;
	valueKind: string;
	values: string[];
	valueCount: number;
	truncated: boolean;
	sha256: string | null;
}

export type ManagementAuditChangeKind = 'tags' | 'artwork' | 'path' | 'sidecars';

export function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function stringOrNull(value: unknown): string | null {
	return typeof value === 'string' && value.length > 0 ? value : null;
}

function numberOrNull(value: unknown): number | null {
	return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

export function managementFieldDiffs(item: LibraryManagementPlanItem): ManagementFieldDiff[] {
	const raw = item.diff.field_mutations;
	if (!Array.isArray(raw)) return [];
	return raw.flatMap((value) => {
		if (!isRecord(value) || typeof value.name !== 'string' || typeof value.operation !== 'string') {
			return [];
		}
		return [
			{
				name: value.name,
				operation: value.operation,
				before: value.before,
				after: value.after,
				representationLoss: stringOrNull(value.representation_loss)
			}
		];
	});
}

export function managementCustomTagDiffs(item: LibraryManagementPlanItem): ManagementFieldDiff[] {
	const raw = item.diff.custom_tag_mutations;
	if (!Array.isArray(raw)) return [];
	return raw.flatMap((value) => {
		if (!isRecord(value) || typeof value.name !== 'string' || typeof value.operation !== 'string') {
			return [];
		}
		return [
			{
				name: `Custom: ${value.name}`,
				operation: value.operation,
				before: value.before,
				after: value.after,
				representationLoss: null
			}
		];
	});
}

export function managementScrubbedRawTags(
	item: LibraryManagementPlanItem
): ManagementScrubbedRawTag[] {
	const raw = item.diff.scrubbed_raw_tags;
	if (!Array.isArray(raw)) return [];
	return raw.flatMap((value) => {
		if (!isRecord(value) || typeof value.key !== 'string') return [];
		return [
			{
				key: value.key,
				valueKind: stringOrNull(value.value_kind) ?? 'text',
				values: managementStringList(value.values),
				valueCount: numberOrNull(value.value_count) ?? 0,
				truncated: value.truncated === true,
				sha256: stringOrNull(value.sha256)
			}
		];
	});
}

export const TAG_LAYOUT_ONLY_NOTE =
	'Only how the tags are stored changes. Every value stays the same.';

/**
 * A tag rewrite that changes no value: Repair tags fixing a damaged tag, or
 * Restore originals putting the old tag header back. The server also sends
 * `tags_changed` for a new embedded cover, which is not one.
 */
export function isTagLayoutOnlyChange(item: LibraryManagementPlanItem): boolean {
	return (
		item.diff?.tags_changed === true &&
		item.diff.artwork_changed !== true &&
		managementFieldDiffs(item).length === 0
	);
}

export function managementStringList(value: unknown): string[] {
	return Array.isArray(value)
		? value.filter((item): item is string => typeof item === 'string')
		: [];
}

function desiredFieldValue(item: LibraryManagementPlanItem, name: string): unknown {
	const fields = isRecord(item.desired_document) ? item.desired_document.fields : null;
	if (!Array.isArray(fields)) return null;
	for (const value of fields) {
		if (isRecord(value) && value.name === name) return value.value;
	}
	return null;
}

export function managementDesiredField(
	item: LibraryManagementPlanItem,
	name: string
): string | null {
	const value = desiredFieldValue(item, name);
	return value === null || value === undefined || value === ''
		? null
		: formatManagementValue(value);
}

export function managementPlanTitle(item: LibraryManagementPlanItem): string {
	return (
		managementDesiredField(item, 'title') ??
		stringOrNull(item.capability.catalog_track_title) ??
		item.destination_relative_path?.split('/').at(-1) ??
		item.source_relative_path?.split('/').at(-1) ??
		`Item ${item.ordinal + 1}`
	);
}

export function managementPlanAlbum(item: LibraryManagementPlanItem): string | null {
	return managementDesiredField(item, 'album') ?? stringOrNull(item.capability.catalog_album_title);
}

export function managementPlanTrackLabel(item: LibraryManagementPlanItem): string {
	const catalogTrackNumber = numberOrNull(item.capability.catalog_track_number);
	const catalogDiscNumber = numberOrNull(item.capability.catalog_disc_number);
	const trackNumber =
		managementDesiredField(item, 'track_number') ??
		(catalogTrackNumber !== null && catalogTrackNumber > 0 ? String(catalogTrackNumber) : null);
	const discNumber =
		managementDesiredField(item, 'disc_number') ??
		(catalogDiscNumber !== null && catalogDiscNumber > 0 ? String(catalogDiscNumber) : null);
	if (!trackNumber) return String(item.ordinal + 1);
	return discNumber && discNumber !== '1' ? `${discNumber}.${trackNumber}` : trackNumber;
}

export function managementPlanChanges(
	item: LibraryManagementPlanItem
): ManagementAuditChangeKind[] {
	const diff = isRecord(item.diff) ? item.diff : {};
	const changes: ManagementAuditChangeKind[] = [];
	if (
		diff.tags_changed === true ||
		(Array.isArray(diff.field_mutations) &&
			diff.field_mutations.some(
				(value) =>
					isRecord(value) &&
					typeof value.operation === 'string' &&
					['set', 'clear', 'merge'].includes(value.operation)
			)) ||
		(Array.isArray(diff.custom_tag_mutations) &&
			diff.custom_tag_mutations.some(
				(value) =>
					isRecord(value) &&
					typeof value.operation === 'string' &&
					['set', 'append', 'delete'].includes(value.operation)
			))
	) {
		changes.push('tags');
	}
	if (
		diff.artwork_changed === true ||
		(Array.isArray(item.artwork_choices) && item.artwork_choices.length)
	) {
		changes.push('artwork');
	}
	if (
		diff.path_changed === true ||
		(Boolean(item.destination_relative_path) &&
			(item.destination_relative_path !== item.source_relative_path ||
				item.destination_root_id !== item.source_root_id))
	) {
		changes.push('path');
	}
	if (Array.isArray(diff.sidecars) && diff.sidecars.length > 0) changes.push('sidecars');
	return changes;
}

export function managementAudioFormat(item: LibraryManagementPlanItem): string {
	return stringOrNull(item.capability.audio_format) ?? 'unknown';
}

export function managementSidecars(
	item: LibraryManagementPlanItem
): Array<Record<string, unknown>> {
	const value = item.diff.sidecars;
	return Array.isArray(value) ? value.filter(isRecord) : [];
}

export function formatManagementValue(value: unknown): string {
	if (value === null || value === undefined || value === '') return 'Empty';
	if (Array.isArray(value))
		return value.length ? value.map(formatManagementValue).join(' · ') : 'Empty';
	if (typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean') {
		return String(value);
	}
	if (isRecord(value)) {
		return Object.entries(value)
			.map(([key, item]) => `${titleManagementValue(key)}: ${formatManagementValue(item)}`)
			.join(' · ');
	}
	return 'Unavailable';
}

export function titleManagementValue(value: string): string {
	return value.replaceAll('_', ' ').replace(/\b\w/g, (letter) => letter.toUpperCase());
}

/**
 * Human copy for every stable management reason code. Wording stays neutral
 * about loss: warnings-only rows reuse these labels while the inspector's
 * Warnings section carries the detail.
 */
export const MANAGEMENT_REASON_LABELS: Record<string, string> = {
	MANAGEMENT_DISABLED: 'File organization is turned off',
	SCAN_HELD_BACK: 'Held back after a scan found files gone',
	UNCONFIRMED_MATCH: 'Edition is a best guess nobody confirmed',
	UNMATCHED_ALBUM: 'Album is not matched to MusicBrainz',
	CHOSEN_EDITION_FITS_NO_FILE: 'Chosen edition does not fit these files',
	CHOSEN_EDITION_NOT_LISTED: 'Chosen edition no longer on MusicBrainz',
	CATALOG_CHANGED: 'Library changed while saving',
	WRITE_FAILED: 'Files could not be written',
	TAG_VERIFY_MISMATCH: 'Tag write verification failed',
	INTERRUPTED: 'Server stopped before this album finished',
	NOT_SCHEDULED: 'Not part of the apply',
	ALBUM_CHANGED: 'Album changed after this preview was planned',
	SIDECAR_UNREADABLE: 'Album sidecar files could not be read',
	IDENTITY_NOT_ACCEPTED: 'Identity needs review before organizing',
	RELEASE_NOT_SELECTED: 'Exact MusicBrainz edition not chosen',
	TRACK_NOT_MAPPED: 'Exact edition selected; track map missing',
	METADATA_UNAVAILABLE: 'Required metadata unavailable',
	OPTIONAL_ENRICHMENT_DEFERRED: 'Optional enrichment deferred',
	FORMAT_UNSUPPORTED: 'File format cannot be organized',
	FIELD_UNSUPPORTED_BY_FORMAT: 'Some fields cannot be stored in this format',
	FILE_UNREADABLE: 'File metadata could not be read',
	FILE_CHANGED: 'File changed after this preview was planned',
	PROFILE_CHANGED: 'Rule set changed after this preview was planned',
	POLICY_CHANGED: 'Library policy changed after this preview was planned',
	OVERRIDE_CHANGED: 'Root override changed after this preview was planned',
	ROOT_UNAVAILABLE: 'Source root unavailable',
	LOCAL_METADATA: 'Folder keeps its own tags',
	ROOT_READ_ONLY: 'Destination root is read-only',
	OUT_OF_ROOT: 'File sits outside the configured roots',
	SYMLINK_UNSUPPORTED: 'Symbolic links cannot be organized',
	PATH_COLLISION_IDENTICAL: 'Identical file already at the destination',
	PATH_COLLISION_DIFFERENT: 'Different file already at the destination',
	FOLDER_CASE_COLLISION: 'Folder name differs only in letter case',
	POSITION_COLLISION: 'Two files claim the same release position',
	SIDECAR_COLLISION: 'Sidecar file already at the destination',
	PATH_TOO_LONG: 'Planned path exceeds the configured length limit',
	SCRIPT_VALIDATION_FAILED: 'Rule set script could not safely process this file',
	INSUFFICIENT_SPACE: 'Not enough temporary disk space',
	BASELINE_UNAVAILABLE: 'Original baseline unavailable',
	BASELINE_SNAPSHOT_MISSING: 'Before-state snapshot missing',
	BASELINE_SNAPSHOT_CORRUPT: 'Before-state snapshot unreadable',
	UNDO_EXPIRED: 'Undo snapshot expired',
	RECOVERY_NEEDS_ATTENTION: 'Recovery needs attention before retrying',
	BUNDLE_BLOCKED: 'Another file in this release blocks the bundle',
	BUNDLE_TOO_LARGE: 'Release bundle exceeds the file limit',
	RECYCLE_UNAVAILABLE: 'Recycle bin unavailable for the displaced file',
	DUPLICATE_CHANGED: 'Duplicate changed after this preview was planned',
	EXTERNAL_REFRESH_NOT_CONFIGURED: 'Media server not set up for rescans',
	EXTERNAL_REFRESH_AUTH_FAILED: 'Media server refused the sign-in',
	EXTERNAL_REFRESH_NOT_FOUND: 'Media server has no rescan at this address',
	EXTERNAL_REFRESH_UNREACHABLE: 'Media server unreachable',
	EXTERNAL_REFRESH_FAILED: 'Media server rescan failed',
	EXTERNAL_REFRESH_INTERRUPTED: 'Media server rescan interrupted',
	TAKEN_OVER: 'Left unmanaged: files were changed outside DroppedNeedle',
	FILES_CHANGED_OUTSIDE: 'Nothing written: files were changed outside DroppedNeedle',
	CHANGED_OUTSIDE: 'Not written: changed outside DroppedNeedle since it last wrote them',
	EDITION_REMAP_PENDING: 'Still matching to the chosen edition'
};

export function managementReasonLabel(value: string): string {
	return MANAGEMENT_REASON_LABELS[value] ?? titleManagementValue(value);
}

export function firstDeferredSource(item: LibraryManagementPlanItem): string | null {
	const sources = item.diff.deferred_sources;
	return Array.isArray(sources) && typeof sources[0] === 'string' ? sources[0] : null;
}

/** A reason label; deferred enrichment says the file still applies, and from where. */
export function qualifiedManagementReasonLabel(
	code: string,
	deferredSource: string | null = null
): string {
	if (code !== 'OPTIONAL_ENRICHMENT_DEFERRED') return managementReasonLabel(code);
	const base = 'Optional enrichment deferred · still applicable with warnings';
	return deferredSource ? `${base} (${deferredSource})` : base;
}

/**
 * Files per list tab, from a preview's summary: the files that are written
 * and change something, the rest, and all of them.
 */
export function managementScopeCounts(
	summary: ManagementSummary | null | undefined
): Record<ManagementListScope, number> {
	if (!summary) return { changing: 0, not_changing: 0, all: 0 };
	const changing = Math.max(
		0,
		summary.eligible_count + summary.warning_count - (summary.no_change_count ?? 0)
	);
	return {
		changing,
		not_changing: Math.max(0, summary.item_count - changing),
		all: summary.item_count
	};
}

export function managementQuantity(value: number, singular: string, plural = `${singular}s`) {
	return `${value.toLocaleString()} ${value === 1 ? singular : plural}`;
}

const CHANGE_COUNT_FIELDS = [
	['path', 'path_change_count', 'path'],
	['tag', 'tag_change_count', 'tag update'],
	['artwork', 'artwork_change_count', 'artwork update'],
	['lyrics', 'lyrics_files_count', 'lyrics file'],
	['sidecar', 'sidecar_change_count', 'sidecar']
] as const;

/** A preview's kinds of change that touch at least one file, in reading order ("3 paths"). */
export function managementChangeCounts(
	summary: ManagementSummary | null | undefined
): Array<{ kind: (typeof CHANGE_COUNT_FIELDS)[number][0]; label: string }> {
	if (!summary) return [];
	return CHANGE_COUNT_FIELDS.flatMap(([kind, field, noun]) =>
		summary[field] > 0 ? [{ kind, label: managementQuantity(summary[field], noun) }] : []
	);
}

const TAG_FIELD_LABELS: Record<string, string> = {
	acoustid_fingerprint: 'AcoustID fingerprint',
	acoustid_id: 'AcoustID',
	album_artist: 'Album artist',
	track_number: 'Track number',
	disc_number: 'Disc number',
	total_tracks: 'Total tracks',
	total_discs: 'Total discs',
	original_date: 'Original date',
	catalog_number: 'Catalog number'
};

export function formatTagFieldLabel(field: string): string {
	const mapped = TAG_FIELD_LABELS[field];
	if (mapped) return mapped;
	const cleaned = field.replaceAll('_', ' ').trim();
	if (!cleaned) return 'Tag';
	return (cleaned.charAt(0).toUpperCase() + cleaned.slice(1))
		.replace(/\bMusicbrainz\b/gi, 'MusicBrainz')
		.replace(/\bAcoustid\b/gi, 'AcoustID')
		.replace(/\bIsrc\b/gi, 'ISRC')
		.replace(/\bId\b/g, 'ID');
}

export function isOpaqueTagField(field: string, values: string[]): boolean {
	if (
		field === 'acoustid_fingerprint' ||
		field === 'acoustid_id' ||
		field.startsWith('musicbrainz_')
	) {
		return true;
	}
	return values.some((value) => value.length > 48 && !value.includes(' '));
}

export function opaqueTagAction(before: string[], after: string[]): string {
	if (before.length === 0) return 'added';
	if (after.length === 0) return 'removed';
	return 'updated';
}

export function managementStaleBannerDetail(preview: LibraryManagementPreviewDetailResponse) {
	const labels = preview.stale_reasons
		.map((code) => qualifiedManagementReasonLabel(code))
		.join(' · ');
	// Persisted query-cache entries from before these keys existed lack them.
	const staleInputCount = preview.stale_input_count ?? 0;
	if (!preview.stale_reasons.includes('FILE_CHANGED') || staleInputCount <= 0) return labels;
	// The server already caps the sample at five paths.
	const samples = (preview.stale_sample_relative_paths ?? []).slice(0, 5);
	const shown = samples.join(', ');
	const remaining = staleInputCount - samples.length;
	const sampleText = shown
		? `${shown}${remaining > 0 ? ` (+${remaining.toLocaleString()} more)` : ''}`
		: '';
	const fileText = managementQuantity(staleInputCount, 'file');
	return `${labels}. ${fileText} changed since planning${sampleText ? `: ${sampleText}` : ''}. Generate a fresh preview.`;
}

/** The kinds of file change a rule set's switches allow, in reading order. */
export function profileChangeKinds(
	profile: LibraryManagementProfile | null | undefined,
	plan?: ManagementSummary | null
): string[] {
	if (!profile) return [];
	const paths = !plan || plan.path_change_count > 0;
	const tags = !plan || plan.tag_change_count > 0;
	const artwork = !plan || plan.artwork_change_count > 0;
	const lyricsFiles = !plan || plan.lyrics_files_count > 0;
	const kinds: string[] = [];
	if (paths && profile.organization.move_enabled) kinds.push('moves');
	if (paths && profile.organization.rename_enabled) kinds.push('renames');
	if (
		tags &&
		(profile.metadata.enabled ||
			profile.genres.enabled ||
			(profile.enrichment.lyrics.enabled && profile.enrichment.lyrics.write_plain) ||
			profile.enrichment.replaygain.enabled)
	) {
		kinds.push('tags');
	}
	if (artwork && (profile.artwork.embedded_enabled || profile.artwork.external_enabled)) {
		kinds.push('cover art');
	}
	if (lyricsFiles && profile.enrichment.lyrics.enabled && profile.enrichment.lyrics.write_synced) {
		kinds.push('lyrics files');
	}
	return kinds;
}

/**
 * The kinds of change a folder's run makes: its rule set with the folder's own
 * overrides laid on top, as the server pins a run that follows each folder's rules.
 */
export function effectiveChangeKinds(
	profile: LibraryManagementProfile | null | undefined,
	overrides: LibraryManagementRootOverrides | null | undefined
): string[] {
	if (!profile || !overrides) return profileChangeKinds(profile);
	return profileChangeKinds({
		...profile,
		organization: {
			...profile.organization,
			move_enabled: overrides.move_enabled ?? profile.organization.move_enabled,
			rename_enabled: overrides.rename_enabled ?? profile.organization.rename_enabled
		},
		metadata: {
			...profile.metadata,
			enabled: overrides.metadata_enabled ?? profile.metadata.enabled
		},
		genres: { ...profile.genres, enabled: overrides.genres_enabled ?? profile.genres.enabled },
		artwork: {
			...profile.artwork,
			embedded_enabled: overrides.embedded_artwork_enabled ?? profile.artwork.embedded_enabled,
			external_enabled: overrides.external_artwork_enabled ?? profile.artwork.external_enabled
		}
	});
}

/** Every kind of change any of several rule sets allows, in reading order. */
export function unionChangeKinds(lists: string[][]): string[] {
	return ['moves', 'renames', 'tags', 'cover art', 'lyrics files'].filter((kind) =>
		lists.some((kinds) => kinds.includes(kind))
	);
}

/** "Moves, renames, tags, and cover art." or null when there is nothing to list. */
export function changeKindsSentence(kinds: string[]): string | null {
	if (kinds.length === 0) return null;
	const list =
		kinds.length === 1
			? kinds[0]
			: kinds.length === 2
				? `${kinds[0]} and ${kinds[1]}`
				: `${kinds.slice(0, -1).join(', ')}, and ${kinds[kinds.length - 1]}`;
	return `${list.charAt(0).toUpperCase()}${list.slice(1)}.`;
}

/** A day and short month kept on one line ("3\u00a0Mar"), the one form undo dates use. */
export function shortDate(epochMs: number): string {
	return new Date(epochMs)
		.toLocaleDateString(undefined, { day: 'numeric', month: 'short' })
		.replace(/\s/g, '\u00a0');
}

/** The last day an undo is offered, kept on one line ("3\u00a0Mar"). */
export function undoUntilDate(retentionDays: number, now = Date.now()): string {
	return shortDate(now + retentionDays * 86_400_000);
}

/** Each distinct warning on an album's files, once. */
export function albumWarnings(items: LibraryManagementPlanItem[]): string[] {
	const seen = new Set<string>();
	for (const item of items) {
		for (const warning of managementStringList(item.capability?.warnings)) seen.add(warning);
	}
	return [...seen];
}

/** Warnings every album in a list of two or more carries, said once above the list. */
export function sharedWarnings(perAlbum: string[][]): string[] {
	if (perAlbum.length < 2) return [];
	const [first, ...rest] = perAlbum;
	return first.filter((warning) => rest.every((list) => list.includes(warning)));
}

// What an apply of a cache-only preview looks up again, by the source a plan lists as deferred.
const LOOKED_UP_ON_APPLY: ReadonlyArray<readonly [source: string, noun: string]> = [
	['listenbrainz', 'genres'],
	['lrclib', 'lyrics'],
	['cover', 'covers']
];

/**
 * The one line a cache-only preview says about what it did not look up: the genres, lyrics and
 * covers it found uncached are looked up when it is applied. `null` when it deferred none of them.
 */
export function lookedUpOnApplySentence(
	deferredSources: Record<string, number> | null | undefined
): string | null {
	const nouns = LOOKED_UP_ON_APPLY.filter(([source]) => (deferredSources?.[source] ?? 0) > 0).map(
		([, noun]) => noun
	);
	if (nouns.length === 0) return null;
	const list =
		nouns.length === 1 ? nouns[0] : `${nouns.slice(0, -1).join(', ')} and ${nouns.at(-1)}`;
	return `${list.charAt(0).toUpperCase()}${list.slice(1)} not cached yet are looked up when you organize.`;
}

/** A file a plan writes beside an album's tracks. */
export interface ManagementGeneratedFile {
	kind: string;
	path: string;
}

export function managementGeneratedFiles(
	item: LibraryManagementPlanItem
): ManagementGeneratedFile[] {
	const raw = item.diff.generated;
	if (!Array.isArray(raw)) return [];
	return raw.flatMap((entry) => {
		if (!isRecord(entry) || typeof entry.destination_relative_path !== 'string') return [];
		const kind = typeof entry.kind === 'string' ? entry.kind : 'file';
		return [{ kind, path: entry.destination_relative_path }];
	});
}

export function managementSidecarLine(sidecar: Record<string, unknown>): string {
	const src = sidecar.source_relative_path;
	const dst = sidecar.destination_relative_path;
	if (typeof src === 'string' && typeof dst === 'string') {
		return `${src} -> ${dst}`;
	}
	return formatManagementValue(sidecar);
}

export function managementArtworkLine(choice: Record<string, unknown>): string {
	const kind =
		typeof choice.output_kind === 'string' ? titleManagementValue(choice.output_kind) : 'Artwork';
	const imageType =
		typeof choice.image_type === 'string' ? titleManagementValue(choice.image_type) : null;
	const dims =
		typeof choice.width === 'number' && typeof choice.height === 'number'
			? `${choice.width.toLocaleString()} x ${choice.height.toLocaleString()} px`
			: null;
	const destination =
		typeof choice.destination_relative_path === 'string' ? choice.destination_relative_path : null;
	return [[kind, imageType].filter(Boolean).join(' · '), dims, destination]
		.filter(Boolean)
		.join(' · ');
}

export function compactManagementValue(value: unknown): { display: string; full: string } {
	const full = formatManagementValue(value);
	if (full.length <= 72) return { display: full, full };
	return {
		display: `${full.slice(0, 44)}... (${full.length.toLocaleString()} chars)`,
		full
	};
}

export function managementPathChanged(item: LibraryManagementPlanItem): boolean {
	return Boolean(
		item.destination_relative_path &&
		(item.destination_relative_path !== item.source_relative_path ||
			item.destination_root_id !== item.source_root_id)
	);
}

export function managementTagChanges(item: LibraryManagementPlanItem) {
	return [...managementFieldDiffs(item), ...managementCustomTagDiffs(item)].filter(
		(diff) => diff.operation !== 'unchanged' && diff.operation !== 'preserve'
	);
}

export function managementDetailSummary(item: LibraryManagementPlanItem): string {
	const parts: string[] = [];
	const tagCount = managementTagChanges(item).length + managementScrubbedRawTags(item).length;
	if (tagCount > 0) parts.push(managementQuantity(tagCount, 'tag'));
	if (item.artwork_choices.length > 0) parts.push('artwork');
	const sidecarCount = managementSidecars(item).length + managementGeneratedFiles(item).length;
	if (sidecarCount > 0) parts.push(managementQuantity(sidecarCount, 'sidecar'));
	return parts.length ? `Details (${parts.join(', ')})` : 'Details';
}

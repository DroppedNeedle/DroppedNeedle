import type {
	DuplicateCollisionKind,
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

export interface ManagementCollision {
	classification: string;
	requestKind: DuplicateCollisionKind | null;
	existingRootId: string | null;
	existingRelativePath: string | null;
	existingLocalTrackId: string | null;
}

export interface ManagementRestorationArtwork {
	imageType: string;
	mimeType: string | null;
	description: string;
	width: number | null;
	height: number | null;
	byteSize: number;
	sha256: string;
}

export interface ManagementRestoration {
	scope: string;
	nativeTags: {
		changed: boolean;
		currentPrimaryEntries: number;
		restoredPrimaryEntries: number;
		currentAuxiliaryEntries: number;
		restoredAuxiliaryEntries: number;
		currentEncodedPrimary: boolean;
		restoredEncodedPrimary: boolean;
		currentFingerprint: string | null;
		restoredFingerprint: string | null;
		changedRawKeys: string[];
	};
	artwork: {
		changed: boolean;
		current: ManagementRestorationArtwork[];
		restored: ManagementRestorationArtwork[];
	};
	fileAttributes: {
		changed: boolean;
		currentMtimeNs: string | null;
		restoredMtimeNs: string | null;
		currentPermissionBits: number | null;
		restoredPermissionBits: number | null;
	};
}

export interface ManagementLyricsProjection {
	status: 'available' | 'not_found' | 'deferred' | 'mismatch';
	providerId: number | null;
	providerRevision: string | null;
	reason: string | null;
	plainAvailable: boolean;
	syncedAvailable: boolean;
	plainSelected: boolean;
	syncedSelected: boolean;
	syncedSupported: boolean;
	preserveExisting: boolean;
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

const MANAGEMENT_ARTWORK_PREVIEW_MIME_TYPES = new Set([
	'image/gif',
	'image/jpeg',
	'image/png',
	'image/webp'
]);

export function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function stringOrNull(value: unknown): string | null {
	return typeof value === 'string' && value.length > 0 ? value : null;
}

function numberOrNull(value: unknown): number | null {
	return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function restorationArtwork(value: unknown): ManagementRestorationArtwork[] {
	if (!Array.isArray(value)) return [];
	return value.flatMap((item) => {
		if (!isRecord(item) || typeof item.sha256 !== 'string') return [];
		return [
			{
				imageType: stringOrNull(item.image_type) ?? 'other',
				mimeType: stringOrNull(item.mime_type),
				description: stringOrNull(item.description) ?? '',
				width: numberOrNull(item.width),
				height: numberOrNull(item.height),
				byteSize: numberOrNull(item.byte_size) ?? 0,
				sha256: item.sha256
			}
		];
	});
}

export function managementRestoration(
	item: LibraryManagementPlanItem
): ManagementRestoration | null {
	const value = item.diff.restoration;
	if (!isRecord(value) || typeof value.scope !== 'string') return null;
	const nativeTags = isRecord(value.native_tags) ? value.native_tags : {};
	const artwork = isRecord(value.artwork) ? value.artwork : {};
	const fileAttributes = isRecord(value.file_attributes) ? value.file_attributes : {};
	return {
		scope: value.scope,
		nativeTags: {
			changed: nativeTags.changed === true,
			currentPrimaryEntries: numberOrNull(nativeTags.current_primary_entries) ?? 0,
			restoredPrimaryEntries: numberOrNull(nativeTags.restored_primary_entries) ?? 0,
			currentAuxiliaryEntries: numberOrNull(nativeTags.current_auxiliary_entries) ?? 0,
			restoredAuxiliaryEntries: numberOrNull(nativeTags.restored_auxiliary_entries) ?? 0,
			currentEncodedPrimary: nativeTags.current_encoded_primary === true,
			restoredEncodedPrimary: nativeTags.restored_encoded_primary === true,
			currentFingerprint: stringOrNull(nativeTags.current_fingerprint),
			restoredFingerprint: stringOrNull(nativeTags.restored_fingerprint),
			changedRawKeys: managementStringList(nativeTags.changed_raw_keys)
		},
		artwork: {
			changed: artwork.changed === true,
			current: restorationArtwork(artwork.current),
			restored: restorationArtwork(artwork.restored)
		},
		fileAttributes: {
			changed: fileAttributes.changed === true,
			currentMtimeNs: stringOrNull(fileAttributes.current_mtime_ns),
			restoredMtimeNs: stringOrNull(fileAttributes.restored_mtime_ns),
			currentPermissionBits: numberOrNull(fileAttributes.current_permission_bits),
			restoredPermissionBits: numberOrNull(fileAttributes.restored_permission_bits)
		}
	};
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

export function managementLyricsProjection(
	item: LibraryManagementPlanItem
): ManagementLyricsProjection | null {
	const diff = isRecord(item.diff) ? item.diff : {};
	const value = diff.lyrics_projection;
	if (!isRecord(value)) return null;
	const status = stringOrNull(value.status);
	if (!status || !['available', 'not_found', 'deferred', 'mismatch'].includes(status)) {
		return null;
	}
	return {
		status: status as ManagementLyricsProjection['status'],
		providerId: numberOrNull(value.provider_id),
		providerRevision: stringOrNull(value.provider_revision),
		reason: stringOrNull(value.reason),
		plainAvailable: value.plain_available === true,
		syncedAvailable: value.synced_available === true,
		plainSelected: value.plain_selected === true,
		syncedSelected: value.synced_selected === true,
		syncedSupported: value.synced_supported !== false,
		preserveExisting: value.preserve_existing === true
	};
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

export function managementPlanArtist(item: LibraryManagementPlanItem): string | null {
	return (
		managementDesiredField(item, 'artist') ?? stringOrNull(item.capability.catalog_artist_name)
	);
}

export function managementPlanAlbumArtist(item: LibraryManagementPlanItem): string | null {
	return (
		managementDesiredField(item, 'album_artist') ??
		stringOrNull(item.capability.catalog_album_artist_name) ??
		managementPlanArtist(item)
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

export function managementPlanIsExceptional(item: LibraryManagementPlanItem): boolean {
	const capability = isRecord(item.capability) ? item.capability : {};
	return Boolean(
		item.eligibility !== 'eligible' ||
		item.reason_code ||
		managementStringList(capability.warnings).length ||
		managementStringList(capability.blockers).length ||
		managementStringList(capability.representation_losses).length ||
		(Array.isArray(item.collisions) && item.collisions.length)
	);
}

export function managementArtworkPreviewHash(choice: Record<string, unknown>): string | null {
	const sha256 = stringOrNull(choice.blob_sha256);
	const mimeType = stringOrNull(choice.mime_type);
	if (!sha256?.match(/^[0-9a-f]{64}$/)) return null;
	return mimeType === null || MANAGEMENT_ARTWORK_PREVIEW_MIME_TYPES.has(mimeType) ? sha256 : null;
}

export function managementAudioFormat(item: LibraryManagementPlanItem): string {
	return stringOrNull(item.capability.audio_format) ?? 'unknown';
}

export function managementAlbumArtworkVersion(item: LibraryManagementPlanItem): number | null {
	return numberOrNull(item.capability.album_artwork_version);
}

export function managementAdapter(item: LibraryManagementPlanItem): string | null {
	return stringOrNull(item.capability.adapter);
}

export function managementSidecars(
	item: LibraryManagementPlanItem
): Array<Record<string, unknown>> {
	const value = item.diff.sidecars;
	return Array.isArray(value) ? value.filter(isRecord) : [];
}

function collisionRequestKind(classification: string): DuplicateCollisionKind | null {
	const exact: DuplicateCollisionKind[] = [
		'same_path_same_content',
		'same_path_different_content',
		'same_release_position_different_content',
		'normalized_path_collision',
		'sidecar_collision',
		'destination_created_after_preview'
	];
	if (exact.includes(classification as DuplicateCollisionKind)) {
		return classification as DuplicateCollisionKind;
	}
	if (classification === 'normalized_catalog_path_collision') return 'normalized_path_collision';
	if (classification === 'sidecar_path_collision') return 'sidecar_collision';
	return null;
}

export function managementCollisions(item: LibraryManagementPlanItem): ManagementCollision[] {
	return item.collisions.flatMap((value) => {
		if (!isRecord(value) || typeof value.classification !== 'string') return [];
		return [
			{
				classification: value.classification,
				requestKind: collisionRequestKind(value.classification),
				existingRootId:
					stringOrNull(value.existing_root_id) ??
					stringOrNull(value.destination_root_id) ??
					item.destination_root_id ??
					null,
				existingRelativePath:
					stringOrNull(value.existing_relative_path) ??
					stringOrNull(value.destination_relative_path) ??
					item.destination_relative_path ??
					null,
				existingLocalTrackId:
					stringOrNull(value.existing_local_track_id) ?? stringOrNull(value.catalog_track_id)
			}
		];
	});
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

export function managementPreviewHeading(mode: string): string {
	return mode === 'preview' ? 'Organization preview' : `${titleManagementValue(mode)} preview`;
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
		summary.eligible_count + summary.warning_count - summary.no_change_count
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

export function formatManagementBytes(value: number): string {
	if (value < 1024) return `${value} B`;
	if (value < 1024 ** 2) return `${(value / 1024).toFixed(1)} KiB`;
	if (value < 1024 ** 3) return `${(value / 1024 ** 2).toFixed(1)} MiB`;
	return `${(value / 1024 ** 3).toFixed(1)} GiB`;
}

/** A server time in seconds; no time means the preview never expires. */
export function formatManagementDate(value: number | null | undefined): string {
	return value ? new Date(value * 1000).toLocaleString() : 'No expiry';
}

export function managementRootLabel(
	roots: ReadonlyArray<{ id: string; label: string }>,
	value: string | null | undefined
): string {
	return roots.find((root) => root.id === value)?.label ?? (value ? 'Unavailable root' : 'No root');
}

export function managementDisplayPath(
	roots: ReadonlyArray<{ id: string; label: string }>,
	root: string | null,
	relative: string | null
): string {
	return `${managementRootLabel(roots, root)} · ${relative ?? 'No path'}`;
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

/**
 * What the preview says about its metadata sources. A dead preview (stale,
 * expired, not ready, finished or empty) claims nothing.
 */
export function managementProviderStatus(
	preview: LibraryManagementPreviewDetailResponse | null
): string {
	if (
		!preview ||
		preview.stale ||
		preview.expired ||
		preview.state !== 'ready' ||
		preview.terminal_code ||
		preview.summary.item_count === 0
	)
		return 'Provider status unavailable';
	if (preview.summary.reasons.METADATA_UNAVAILABLE) return 'Required metadata unavailable';
	const deferred = Object.entries(preview.summary.deferred_sources ?? {}).sort(
		(left, right) => right[1] - left[1]
	)[0];
	if (deferred) return `Deferred: ${deferred[0]} ×${deferred[1].toLocaleString()}`;
	if (preview.summary.reasons.OPTIONAL_ENRICHMENT_DEFERRED)
		return qualifiedManagementReasonLabel('OPTIONAL_ENRICHMENT_DEFERRED');
	return 'Required metadata pinned';
}

export interface ManagementApplyCopy {
	barTitle: string;
	barDetail: string;
	button: string;
	title: string;
	detail: string;
	confirmButton: string;
}

/** The apply bar and confirmation copy for each kind of preview. */
export function managementApplyCopy(
	preview: LibraryManagementPreviewDetailResponse | null
): ManagementApplyCopy {
	const eligible = preview?.summary.eligible_count ?? 0;
	const warnings = preview?.summary.warning_count ?? 0;
	const count = eligible + warnings;
	const files = `${count} ${count === 1 ? 'file' : 'files'}`;
	switch (preview?.mode) {
		case 'undo':
			return {
				barTitle: 'Undo changes only after confirmation',
				barDetail: 'Files changed again later, blocked rows, and expired snapshots are excluded.',
				button: `Undo this operation for ${files}`,
				title: 'Undo this operation from this exact preview?',
				detail: `DroppedNeedle will restore this operation's before-state for ${files}. Later edits are preserved and this does not restore the broader original baseline.`,
				confirmButton: 'Undo operation'
			};
		case 'baseline_restore':
			return {
				barTitle: 'Baseline restore changes files only after confirmation',
				barDetail:
					'Restored files leave file organization and can be managed again only through a new preview.',
				button: `Restore original state for ${files}`,
				title: 'Restore these original baselines?',
				detail: `DroppedNeedle will restore ${files} to their earliest saved state from before it first managed them. This is broader than Undo and leaves those files unmanaged.`,
				confirmButton: 'Restore original state'
			};
		case 'duplicate_resolution':
			return {
				barTitle: 'Collision resolution changes files only after confirmation',
				barDetail:
					'Only the explicitly selected resolution is included; no duplicate is deleted automatically.',
				button: `Apply collision resolution for ${files}`,
				title: 'Apply this exact collision resolution?',
				detail: `DroppedNeedle will carry out the explicitly previewed collision resolution for ${files}. No destination is overwritten and no duplicate is deleted automatically.`,
				confirmButton: 'Apply collision resolution'
			};
		default:
			return {
				barTitle: 'Applying is the first write action',
				barDetail: 'Blocked, stale, and no-change rows are excluded.',
				button: `Write tags and organize ${files}`,
				title: 'Apply this exact preview?',
				detail: `DroppedNeedle will write tags and organize ${eligible} eligible files plus ${warnings} files with warnings. No destination is overwritten automatically.`,
				confirmButton: 'Apply exact preview'
			};
	}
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
	const kinds: string[] = [];
	if (paths && profile.organization.move_enabled) kinds.push('moves');
	if (paths && profile.organization.rename_enabled) kinds.push('renames');
	if (
		tags &&
		(profile.metadata.enabled ||
			profile.genres.enabled ||
			profile.enrichment.lyrics.enabled ||
			profile.enrichment.replaygain.enabled)
	) {
		kinds.push('tags');
	}
	if (artwork && (profile.artwork.embedded_enabled || profile.artwork.external_enabled)) {
		kinds.push('cover art');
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
	return ['moves', 'renames', 'tags', 'cover art'].filter((kind) =>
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

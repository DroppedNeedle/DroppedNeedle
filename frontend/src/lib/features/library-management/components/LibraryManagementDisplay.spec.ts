import { describe, expect, it } from 'vitest';

import { baseSettings } from '$lib/test/libraryManagementTestFixtures';
import type { ManagementSummary } from '$lib/features/library-management/queries/types';
import {
	MANAGEMENT_REASON_LABELS,
	changeKindsSentence,
	lookedUpOnApplySentence,
	managementReasonLabel,
	profileChangeKinds,
	titleManagementValue
} from './LibraryManagementDisplay';

const ALL_STABLE_CODES = [
	'MANAGEMENT_DISABLED',
	'SCAN_HELD_BACK',
	'LOCAL_METADATA',
	'IDENTITY_NOT_ACCEPTED',
	'RELEASE_NOT_SELECTED',
	'TRACK_NOT_MAPPED',
	'METADATA_UNAVAILABLE',
	'OPTIONAL_ENRICHMENT_DEFERRED',
	'FORMAT_UNSUPPORTED',
	'FIELD_UNSUPPORTED_BY_FORMAT',
	'FILE_UNREADABLE',
	'FILE_CHANGED',
	'PROFILE_CHANGED',
	'POLICY_CHANGED',
	'OVERRIDE_CHANGED',
	'ROOT_UNAVAILABLE',
	'ROOT_READ_ONLY',
	'OUT_OF_ROOT',
	'SYMLINK_UNSUPPORTED',
	'PATH_COLLISION_IDENTICAL',
	'PATH_COLLISION_DIFFERENT',
	'FOLDER_CASE_COLLISION',
	'POSITION_COLLISION',
	'SIDECAR_COLLISION',
	'PATH_TOO_LONG',
	'SCRIPT_VALIDATION_FAILED',
	'INSUFFICIENT_SPACE',
	'BASELINE_UNAVAILABLE',
	'BASELINE_SNAPSHOT_MISSING',
	'BASELINE_SNAPSHOT_CORRUPT',
	'UNDO_EXPIRED',
	'RECOVERY_NEEDS_ATTENTION',
	'BUNDLE_BLOCKED',
	'BUNDLE_TOO_LARGE',
	'RECYCLE_UNAVAILABLE',
	'DUPLICATE_CHANGED',
	'EXTERNAL_REFRESH_NOT_CONFIGURED',
	'EXTERNAL_REFRESH_AUTH_FAILED',
	'EXTERNAL_REFRESH_NOT_FOUND',
	'EXTERNAL_REFRESH_UNREACHABLE',
	'EXTERNAL_REFRESH_FAILED',
	'EXTERNAL_REFRESH_INTERRUPTED',
	'ALBUM_CHANGED',
	'CATALOG_CHANGED',
	'CHOSEN_EDITION_FITS_NO_FILE',
	'CHOSEN_EDITION_NOT_LISTED',
	'INTERRUPTED',
	'NOT_SCHEDULED',
	'SIDECAR_UNREADABLE',
	'UNCONFIRMED_MATCH',
	'UNMATCHED_ALBUM',
	'WRITE_FAILED',
	'TAG_VERIFY_MISMATCH',
	'TAKEN_OVER',
	'FILES_CHANGED_OUTSIDE',
	'CHANGED_OUTSIDE',
	'EDITION_REMAP_PENDING'
];

describe('managementReasonLabel', () => {
	it('gives every stable reason code human copy, with no loss claim and a fallback for new codes', () => {
		expect(Object.keys(MANAGEMENT_REASON_LABELS).sort()).toEqual([...ALL_STABLE_CODES].sort());
		for (const code of ALL_STABLE_CODES) {
			const label = managementReasonLabel(code);
			expect(label.length, code).toBeGreaterThan(0);
			expect(label).not.toBe(code);
			expect(label).not.toContain('_');
		}

		// The warnings-only field code claims no loss.
		const field = managementReasonLabel('FIELD_UNSUPPORTED_BY_FORMAT');
		expect(field).toBe('Some fields cannot be stored in this format');
		expect(field.toLowerCase()).not.toContain('loss');
		expect(field.toLowerCase()).not.toContain('lost');

		expect(managementReasonLabel('SOME_FUTURE_CODE')).toBe(
			titleManagementValue('SOME_FUTURE_CODE')
		);
	});
});

describe('lookedUpOnApplySentence', () => {
	it('names the genres, lyrics and covers a cache-only plan deferred, in one sentence', () => {
		expect(lookedUpOnApplySentence({ listenbrainz: 4, lrclib: 2, cover: 1 })).toBe(
			'Genres, lyrics and covers not cached yet are looked up when you organize.'
		);
		expect(lookedUpOnApplySentence({ lrclib: 3 })).toBe(
			'Lyrics not cached yet are looked up when you organize.'
		);
		expect(lookedUpOnApplySentence({ cover: 1, listenbrainz: 2 })).toBe(
			'Genres and covers not cached yet are looked up when you organize.'
		);
	});

	it('says nothing about sources an apply does not look up, or when nothing was deferred', () => {
		expect(lookedUpOnApplySentence({ musicbrainz: 5, acoustid: 2, replaygain: 1 })).toBeNull();
		expect(lookedUpOnApplySentence({ lrclib: 0 })).toBeNull();
		expect(lookedUpOnApplySentence({})).toBeNull();
		expect(lookedUpOnApplySentence(undefined)).toBeNull();
	});
});

describe('profileChangeKinds', () => {
	it('reports lyrics files for synced-lyrics-only plans and omits them when none are planned', () => {
		const template = baseSettings().profiles[0];
		const lyricsOnlyProfile = {
			...template,
			organization: { ...template.organization, move_enabled: false, rename_enabled: false },
			metadata: { ...template.metadata, enabled: false },
			genres: { ...template.genres, enabled: false },
			artwork: { ...template.artwork, embedded_enabled: false, external_enabled: false },
			enrichment: {
				lyrics: {
					...template.enrichment.lyrics,
					enabled: true,
					write_plain: false,
					write_synced: true
				},
				replaygain: { ...template.enrichment.replaygain, enabled: false }
			}
		};
		const baseSummary: ManagementSummary = {
			item_count: 2,
			eligible_count: 2,
			warning_count: 0,
			blocked_count: 0,
			no_change_count: 0,
			stale_count: 0,
			tag_change_count: 0,
			artwork_change_count: 0,
			path_change_count: 0,
			sidecar_change_count: 0,
			lyrics_files_count: 2,
			bundle_count: 1,
			ready_bundle_count: 1,
			needs_call_bundle_count: 0,
			organized_bundle_count: 0,
			deferred_bundle_count: 0,
			deferred_no_change_bundle_count: 0,
			estimated_temporary_bytes: 0,
			expanded_track_count: 2,
			organized_album_count: 0,
			organized_file_count: 0,
			deferred_sources: {},
			formats: { flac: 2 },
			reasons: {},
			roots: { 'root-music': 2 },
			metadata_snapshot_ids: []
		};

		const kinds = profileChangeKinds(lyricsOnlyProfile, baseSummary);
		expect(kinds).toEqual(['lyrics files']);
		expect(changeKindsSentence(kinds)).toBe('Lyrics files.');
		expect(
			profileChangeKinds(lyricsOnlyProfile, { ...baseSummary, lyrics_files_count: 0 })
		).toEqual([]);
	});
});

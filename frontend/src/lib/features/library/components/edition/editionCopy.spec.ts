import { describe, expect, it } from 'vitest';

import type { components } from '$lib/api/v3/openapi';
import {
	MATCH_MAKES_IT_YOURS,
	MATCH_WRITTEN,
	filesPlacedSentence,
	fitLine,
	formatsLabel,
	freeTrackLabel,
	plateCopy,
	summarySentence
} from './editionCopy';

type EditionStatus = components['schemas']['EditionStatusView'];
type EditionPlan = components['schemas']['EditionPlanView'];

function status(overrides: Partial<EditionStatus> = {}): EditionStatus {
	return {
		album_id: 'album-1',
		candidates: [],
		edition_kind: 'release',
		files_by_itself: true,
		keeps_own_tags: false,
		identifying: false,
		identity_revision: 3,
		placing: null,
		reason: { code: 'SUPPORTED', message: 'Fits.', action: '' },
		release_group_mbid: 'group-1',
		release_mbid: 'release-1',
		state: 'chosen',
		undo_available: false,
		writing: false,
		...overrides
	} as EditionStatus;
}

function plan(counts: {
	files: number;
	kept: number;
	tracks?: number;
	trackCount?: number;
	missing?: number;
	versions?: number;
	extra?: number;
	duplicate?: number;
	disambiguation?: string | null;
	formats?: string[];
}): EditionPlan {
	const tracks = counts.tracks ?? counts.files;
	return {
		album_id: 'album-1',
		artist_name: 'The Lanterns',
		duplicate_count: counts.duplicate ?? 0,
		edition: {
			title: 'Night Shift',
			disambiguation:
				counts.disambiguation === undefined ? '5th anniversary remaster' : counts.disambiguation,
			date: '2024-03-01',
			country: 'XW',
			formats: counts.formats ?? ['Digital Media'],
			disc_count: 1,
			video_discs: [] as EditionPlan['edition']['video_discs'],
			track_count: counts.trackCount ?? tracks
		},
		extra_count: counts.extra ?? 0,
		files: Array.from({ length: counts.files }, (_, i) => ({
			disc_number: 1,
			track_number: i + 1,
			fate: 'keep',
			local_track_id: `file-${i}`,
			title: `Song ${i}`
		})),
		is_current: true,
		kept_count: counts.kept,
		missing_count: counts.missing ?? 0,
		other_version_count: counts.versions ?? 0,
		unowned_count: Math.max(0, (counts.missing ?? 0) - (counts.versions ?? 0)),
		release_group_mbid: 'group-1',
		release_mbid: 'release-1',
		same_album: true,
		title: 'Night Shift',
		tracks: Array.from({ length: tracks }, (_, i) => ({
			disc_number: 1,
			position: i + 1,
			recording_mbid: `rec-${i}`,
			release_track_mbid: `track-${i}`,
			title: `Song ${i}`
		}))
	} as EditionPlan;
}

const NONE = { edition_kind: 'none' as const, release_mbid: null, release_group_mbid: null };
const GROUP_ONLY = { edition_kind: 'group_only' as const, release_mbid: null };

describe('editionCopy', () => {
	it.each([
		[
			'chosen with version mismatch',
			status(),
			plan({ files: 4, kept: 3, tracks: 4, missing: 1, versions: 1 }),
			4,
			{
				line1: '5th anniversary remaster',
				line2: 'Released 2024 · Worldwide · Digital Media · 3 of 4 tracks',
				chip: { label: 'Your choice', kind: 'yours' },
				warnings: ['1 in another version'],
				label:
					'Edition: 5th anniversary remaster. Released 2024 · Worldwide · Digital Media · 3 of 4 tracks · 1 in another version. Change edition',
				disc: { tone: 'warning' }
			}
		],
		[
			'audio track count excludes video disc tracks',
			status(),
			plan({ files: 1, kept: 1, tracks: 30, trackCount: 15, missing: 14 }),
			1,
			{
				line2: 'Released 2024 · Worldwide · Digital Media · 1 of 15 tracks',
				warnings: ['14 missing']
			}
		],
		[
			'confirmed format fallback when disambiguation is absent',
			status({ state: 'confirmed' }),
			plan({ files: 2, kept: 2, disambiguation: null, formats: ['CD', 'CD'] }),
			2,
			{
				line1: 'CD edition',
				line2: 'Released 2024 · Worldwide · 2×CD · 2 of 2 tracks',
				chip: { label: 'Picked by DroppedNeedle', kind: 'picked' },
				disc: { tone: 'accent' }
			}
		],
		[
			'carried edition reports Picked by DroppedNeedle',
			status({ reason: { code: 'CARRIED_EDITION_FOUND', message: 'Found.', action: '' } }),
			null,
			4,
			{ chip: { label: 'Picked by DroppedNeedle', kind: 'picked' } }
		],
		[
			'unconfirmed guess reports warning tone',
			status({ state: 'unconfirmed' }),
			plan({ files: 4, kept: 4 }),
			4,
			{ chip: { label: 'Best guess', kind: 'guess' }, disc: { tone: 'warning' } }
		],
		[
			'custom edition keeps files as they are',
			status({ edition_kind: 'custom', release_mbid: null }),
			null,
			7,
			{ line1: 'Your own track list', line2: 'Kept as your files are · 7 tracks' }
		],
		[
			'placing files initially',
			status({ placing: { attempts: 0 } }),
			null,
			4,
			{ line2: 'Matching your files to it...' }
		],
		[
			'waiting for MusicBrainz while placing',
			status({ placing: { attempts: 2 } }),
			null,
			4,
			{ line2: 'Waiting for MusicBrainz', disc: { tone: 'busy', spinning: true } }
		],
		[
			'writing tags and file names',
			status({ writing: true }),
			null,
			4,
			{ line2: 'Writing tags and file names...' }
		],
		[
			'unidentified album offers Choose action',
			status({ ...NONE, state: 'unidentified' }),
			null,
			4,
			{ line1: 'No edition yet', line2: "DroppedNeedle hasn't matched it yet", action: 'Choose' }
		],
		[
			'folder keeps tags reason',
			status({
				...NONE,
				state: 'unidentified',
				reason: { code: 'FOLDER_KEEPS_TAGS', message: '', action: '' }
			}),
			null,
			4,
			{ line2: 'This folder keeps its own tags' }
		],
		[
			'unmatched album',
			status({ ...NONE, state: 'unmatched' }),
			null,
			4,
			{ line2: 'Nothing on MusicBrainz fits it yet' }
		],
		[
			'group-only confirmed vs chosen',
			status({ ...GROUP_ONLY, state: 'confirmed' }),
			null,
			4,
			{ line1: 'Edition not chosen yet', line2: 'Files kept as they are' }
		],
		[
			'group-only chosen left unmanaged',
			status({ ...GROUP_ONLY, state: 'chosen' }),
			null,
			4,
			{ line1: 'No edition yet', line2: 'Left unmanaged' }
		]
	])('plateCopy: %s', (_name, s, p, count, expected) => {
		expect(plateCopy(s, p, count)).toMatchObject(expected);
	});

	it('formats fit, summary, placement, free-track, and folded format sentences', () => {
		expect([fitLine(4, 4), fitLine(3, 4), fitLine(0, 4), fitLine(1, 1)]).toEqual([
			'Fits all 4 of your files',
			'Fits 3 of your 4 files',
			'Fits none of your files',
			'Fits your 1 file'
		]);
		expect(summarySentence(plan({ files: 4, kept: 4 }))).toBe(
			'All 4 of your files fit this edition.'
		);
		expect(summarySentence(plan({ files: 4, kept: 3, tracks: 4, missing: 1, versions: 1 }))).toBe(
			'3 of your 4 files fit this edition. 1 of your files is another version of a track on it.'
		);
		expect(
			summarySentence(plan({ files: 6, kept: 2, tracks: 5, missing: 3, extra: 2, duplicate: 2 }))
		).toBe(
			"2 of your 6 files fit this edition. 3 of its tracks are missing. 2 of your files aren't on it. 2 are second copies."
		);
		expect(summarySentence(plan({ files: 3, kept: 2, extra: 1, duplicate: 1 }))).toBe(
			"2 of your 3 files fit this edition. 1 of your files isn't on it. 1 is a second copy."
		);
		expect(summarySentence(plan({ files: 3, kept: 0 }))).toBe(
			'None of your files fit this edition, so it is probably a different album.'
		);
		expect(filesPlacedSentence(3, 1)).toBe(
			"3 of your files sit on its tracks. 1 file isn't on it and keeps its own tags."
		);
		expect(filesPlacedSentence(1, 2)).toBe(
			"1 of your files sits on its tracks. 2 files aren't on it and keep their own tags."
		);
		expect(
			freeTrackLabel({ disc_number: 1, position: 3, title: 'Lantern Light', length_ms: 245_000 })
		).toBe('1.3 Lantern Light (4:05)');
		expect(freeTrackLabel({ disc_number: 2, position: 1, title: 'Coda', length_ms: null })).toBe(
			'2.1 Coda'
		);
		expect(formatsLabel(['CD', 'CD', 'DVD'])).toBe('2×CD + DVD');
		expect(formatsLabel([])).toBe('');
		expect(MATCH_MAKES_IT_YOURS).toBe('Matching a file makes this edition your choice.');
		expect(MATCH_WRITTEN).toBe('Tags written. Undo that in History first.');
	});
});

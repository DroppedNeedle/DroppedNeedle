import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';

import HeldEntryCard from './HeldEntryCard.svelte';

function file(id: number): HeldFile {
	return {
		id,
		original_name: `Odds/0${id} Glory Box.flac`,
		release_mbid: null,
		release_track_mbid: null,
		recording_mbid: null,
		disc_number: 1,
		track_number: id,
		track_title: null,
		file_format: 'flac',
		duration_seconds: 180,
		expected_duration_seconds: null,
		evidence_title: null,
		evidence_artist: null,
		evidence_score: null,
		reason: 'no_album_match',
		reason_text: 'No album matched these files.',
		reason_action: 'Pick the album with Match, or discard them.',
		reason_kind: 'hold',
		reason_detail: null,
		source: 'import_folder',
		source_task_id: null,
		created_at: 1,
		actions: []
	};
}

const leftover: HeldEntry = {
	id: 8,
	user_id: null,
	user_name: null,
	origin: 'import_folder',
	state: 'held',
	release_group_mbid: null,
	recording_mbid: null,
	drop_item_id: 4,
	artist_name: null,
	album_title: null,
	created_at: 1,
	expires_at: null,
	files: [file(1), file(2)]
};

beforeEach(() => {
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'Admin',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'admin',
			username_display: 'Admin'
		})
	);
});

describe('a leftover of the import folder', () => {
	it('stays until someone decides, and Discard says it deletes from the import folder', async () => {
		const api = fakeApi({
			'POST /api/v3/held/{entry_id}/discard': {
				imported: 0,
				already_owned: 0,
				discarded: 2,
				still_held: 0,
				message: null
			}
		});
		await renderWithQuery(HeldEntryCard, { entry: leftover });

		await expect
			.element(page.getByText('2 files · FLAC · Import folder', { exact: false }))
			.toBeVisible();
		await expect.element(page.getByText('Stays until you decide')).toBeVisible();

		await page.getByRole('button', { name: 'Discard all' }).click();
		const dialog = page.getByRole('dialog');
		await expect.element(dialog.getByText('Discard 2 files?')).toBeVisible();
		await expect
			.element(
				dialog.getByText(
					'They are deleted from the import folder. Nothing in your library changes.'
				)
			)
			.toBeVisible();
		await dialog.getByRole('button', { name: 'Discard' }).click();
		await expect.poll(() => api.calls('POST /api/v3/held/{entry_id}/discard').length).toBe(1);
	});
});

describe('held file evidence copy', () => {
	function heldEntry(overrides: Partial<HeldFile>): HeldEntry {
		return {
			id: 12,
			user_id: 'admin-1',
			user_name: 'Admin',
			origin: 'download',
			state: 'held',
			release_group_mbid: 'rg-1',
			recording_mbid: null,
			drop_item_id: null,
			artist_name: 'The Jimi Hendrix Experience',
			album_title: 'Electric Ladyland',
			created_at: 1,
			expires_at: null,
			files: [
				{
					...file(6),
					track_title: 'All Along the Watchtower',
					source: 'deezer',
					...overrides
				}
			]
		};
	}

	it('labels file tags as Tagged instead of AcoustID heard on a weak match', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: heldEntry({
				reason: 'weak_match',
				reason_text: 'The files do not match the album closely enough to import them safely.',
				reason_action: 'Review the held files.',
				evidence_title: 'All Along the Watchtower',
				evidence_artist: 'Jimi Hendrix',
				evidence_score: null
			})
		});

		await expect
			.element(
				page.getByText('Tagged “All Along the Watchtower” by Jimi Hendrix.', { exact: false })
			)
			.toBeVisible();
		await expect
			.element(page.getByText('AcoustID heard', { exact: false }))
			.not.toBeInTheDocument();
	});

	it('only says AcoustID heard for fingerprint holds with an AcoustID score', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: heldEntry({
				reason: 'fingerprint_mismatch',
				reason_text:
					'The audio sounds like a different recording than the track it is named after.',
				evidence_title: 'Voodoo Child',
				evidence_artist: 'Jimi Hendrix',
				evidence_score: 0.94
			})
		});

		await expect
			.element(
				page.getByText('AcoustID heard “Voodoo Child” by Jimi Hendrix (94%).', { exact: false })
			)
			.toBeVisible();
	});

	it('labels tags as Tagged on a fingerprint hold that has no AcoustID score', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: heldEntry({
				reason: 'fingerprint_mismatch',
				reason_text:
					'The audio sounds like a different recording than the track it is named after.',
				evidence_title: 'All Along the Watchtower',
				evidence_artist: 'Jimi Hendrix',
				evidence_score: null
			})
		});

		await expect
			.element(
				page.getByText('Tagged “All Along the Watchtower” by Jimi Hendrix.', { exact: false })
			)
			.toBeVisible();
		await expect
			.element(page.getByText('AcoustID heard', { exact: false }))
			.not.toBeInTheDocument();
	});

	it('shows the sanitized tag-writer cause beside the reason copy for tags_unsupported', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: heldEntry({
				reason: 'tags_unsupported',
				reason_kind: 'library',
				reason_text:
					"The files' tags use a feature DroppedNeedle cannot keep safely, so they were left untouched.",
				reason_action:
					"Re-tag or strip the files' tags (or turn off tag writing on import in Library settings), then retry the import.",
				reason_detail:
					'no byte inventory possible: frame COMM carries format or reserved flags this wrapper cannot preserve.'
			})
		});

		await expect
			.element(
				page.getByText(
					"The files' tags use a feature DroppedNeedle cannot keep safely, so they were left untouched. no byte inventory possible: frame COMM carries format or reserved flags this wrapper cannot preserve.",
					{ exact: true }
				)
			)
			.toBeVisible();
		await expect
			.element(
				page.getByText(
					"Re-tag or strip the files' tags (or turn off tag writing on import in Library settings), then retry the import.",
					{ exact: true }
				)
			)
			.toBeVisible();
	});
});

describe('held file audio format and quality specs', () => {
	function entryWithFiles(files: HeldFile[]): HeldEntry {
		return {
			id: 21,
			user_id: 'admin-1',
			user_name: 'Admin',
			origin: 'download',
			state: 'held',
			release_group_mbid: 'rg-21',
			recording_mbid: null,
			drop_item_id: null,
			artist_name: 'The Jimi Hendrix Experience',
			album_title: 'Electric Ladyland',
			created_at: 1,
			expires_at: null,
			files
		};
	}

	it('shows a lossless format chip and bit-depth / sample-rate specs beside the track title', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{
					...file(1),
					track_title: 'Valhalla Calling',
					file_format: 'flac',
					bit_depth: 24,
					sample_rate: 48000,
					bit_rate: 1520
				}
			])
		});

		await expect.element(page.getByText('1. Valhalla Calling')).toBeVisible();
		await expect.element(page.getByText('FLAC', { exact: true })).toBeVisible();
		await expect.element(page.getByText('24-bit / 48 kHz', { exact: true })).toBeVisible();
	});

	it('shows a lossy format chip and bitrate / sample-rate specs beside the track title', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{
					...file(2),
					original_name: '02 Voodoo Child.mp3',
					track_title: 'Voodoo Child',
					file_format: 'mp3',
					bit_depth: null,
					sample_rate: 44100,
					bit_rate: 320
				}
			])
		});

		await expect.element(page.getByText('2. Voodoo Child')).toBeVisible();
		await expect.element(page.getByText('MP3', { exact: true })).toBeVisible();
		await expect.element(page.getByText('320 kbps · 44.1 kHz', { exact: true })).toBeVisible();
	});

	it('falls back to the format chip alone on pre-migration held files without stored specs', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{
					...file(3),
					track_title: 'Pre-Migration Track',
					file_format: 'flac',
					bit_depth: null,
					sample_rate: null,
					bit_rate: null
				}
			])
		});

		await expect.element(page.getByText('FLAC', { exact: true })).toBeVisible();
		await expect.element(page.getByText('kHz', { exact: false })).not.toBeInTheDocument();
		await expect.element(page.getByText('kbps', { exact: false })).not.toBeInTheDocument();
	});

	it('summarises uniform multi-file specs and labels mixed formats on collapsed cards', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{ ...file(1), file_format: 'flac', bit_depth: 16, sample_rate: 44100, bit_rate: 910 },
				{ ...file(2), file_format: 'flac', bit_depth: 16, sample_rate: 44100, bit_rate: 940 }
			])
		});

		await expect
			.element(page.getByText('2 files · FLAC 16-bit / 44.1 kHz · Download', { exact: false }))
			.toBeVisible();

		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{ ...file(3), file_format: 'flac', bit_depth: 16, sample_rate: 44100, bit_rate: 910 },
				{
					...file(4),
					original_name: 'Odds/04.mp3',
					file_format: 'mp3',
					bit_depth: null,
					sample_rate: 44100,
					bit_rate: 320
				}
			])
		});

		await expect
			.element(page.getByText('2 files · Mixed formats · Download', { exact: false }))
			.toBeVisible();
	});
});

describe('the owner label on a held entry', () => {
	const other: HeldEntry = {
		...leftover,
		id: 9,
		origin: 'download',
		user_id: 'user-2',
		user_name: 'Bob'
	};

	it('names the owner to an admin viewing another user entry', async () => {
		await renderWithQuery(HeldEntryCard, { entry: other });

		await expect.element(page.getByText('For Bob', { exact: false })).toBeVisible();
	});

	it('uses the privacy fallback when another user has not chosen a display name', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: { ...other, user_id: 'user-3', user_name: 'No display name' }
		});

		await expect.element(page.getByText('For No display name', { exact: false })).toBeVisible();
		await expect.element(page.getByText('For Cid', { exact: false })).not.toBeInTheDocument();
	});

	it('adds no owner label to the admins own entry or an import-folder entry', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: { ...other, user_id: 'admin-1', user_name: 'Admin' }
		});
		await expect.element(page.getByText('For Admin', { exact: false })).not.toBeInTheDocument();

		await renderWithQuery(HeldEntryCard, { entry: leftover });
		const subtitle = page.getByText('2 files · FLAC · Import folder', { exact: false });
		await expect.element(subtitle).toBeVisible();
		expect(subtitle.element().textContent ?? '').not.toContain('For ');
	});

	it('adds no owner label for a non-admin', async () => {
		authStore.setUser(
			toAuthUser({
				id: 'user-2',
				display_name: 'Bob',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'bob',
				username_display: 'Bob'
			})
		);
		await renderWithQuery(HeldEntryCard, { entry: other });

		await expect.element(page.getByText('For Bob', { exact: false })).not.toBeInTheDocument();
	});
});

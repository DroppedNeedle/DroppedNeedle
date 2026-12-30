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
		display_name: `Odds/0${id} Glory Box.flac`,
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
	is_loose_unit: false,
	bulk_importable: false,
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
			is_loose_unit: false,
			bulk_importable: false,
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

	it('shows the no-key explanation on fingerprint_unconfirmed when AcoustID has no score', async () => {
		const detail =
			'No AcoustID key is set, so DroppedNeedle could not confirm the recording';
		await renderWithQuery(HeldEntryCard, {
			entry: heldEntry({
				reason: 'fingerprint_unconfirmed',
				reason_text:
					'AcoustID could not confirm this is the recording it is named after.',
				reason_action: 'Re-check them later, or listen and use them if they are right.',
				reason_detail: detail,
				evidence_title: null,
				evidence_artist: null,
				evidence_score: null,
				actions: ['use_this_file', 'recheck']
			})
		});

		await expect
			.element(
				page.getByText(
					'AcoustID could not confirm this is the recording it is named after. No AcoustID key is set, so DroppedNeedle could not confirm the recording.',
					{ exact: true }
				)
			)
			.toBeVisible();

		await page.getByRole('button', { name: 'Track diff' }).click();
		const receipt = page.getByRole('list').first();
		await expect
			.element(receipt.getByText(detail, { exact: false }))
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
			is_loose_unit: false,
			bulk_importable: files.some(
				(f) => f.actions.includes('import') || f.actions.includes('use_this_file')
			),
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

	it('renders at most one filled primary action when check, import, retry, and match all apply', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: {
				...entryWithFiles([
					{ ...file(1), reason: 'album_needs_check', actions: ['import'] },
					{ ...file(2), actions: ['retry'] }
				]),
				check_album_id: 'local-album-1'
			}
		});

		const checkLink = page.getByRole('link', { name: 'Check this album' });
		const importBtn = page.getByRole('button', { name: 'Import 1' });
		const retryBtn = page.getByRole('button', { name: 'Retry', exact: true });
		const matchBtn = page.getByRole('button', { name: 'Match…' });
		const discardBtn = page.getByRole('button', { name: 'Discard all' });

		await expect.element(checkLink).toHaveClass(/dn-btn-action/);
		await expect.element(importBtn).toHaveClass(/dn-btn-outline/);
		await expect.element(importBtn).not.toHaveClass(/dn-btn-action/);
		await expect.element(retryBtn).toHaveClass(/dn-btn-outline/);
		await expect.element(retryBtn).not.toHaveClass(/dn-btn-action/);
		await expect.element(matchBtn).toHaveClass(/dn-btn-outline/);
		await expect.element(matchBtn).not.toHaveClass(/dn-btn-action/);
		await expect.element(discardBtn).not.toHaveClass(/dn-btn-action/);
	});

	it('uses server display_name and is_loose_unit instead of hardcoded loose unit or staging prefixes', async () => {
		const looseEntry: HeldEntry = {
			...leftover,
			id: 31,
			origin: 'upload',
			is_loose_unit: true,
			files: [
				{
					...file(1),
					original_name: '000_01 - Lantern Light.flac',
					display_name: '01 - Lantern Light.flac',
					source: 'upload'
				}
			]
		};
		await renderWithQuery(HeldEntryCard, { entry: looseEntry, name: 'Loose tracks' });

		await expect.element(page.getByRole('heading', { name: '01 - Lantern Light' })).toBeVisible();
		await expect.element(page.getByText('Loose tracks')).not.toBeInTheDocument();
		await expect.element(page.getByText('000_01 - Lantern Light.flac')).not.toBeInTheDocument();
	});

	it('renders scored AcoustID mismatch copy even when title and artist are absent', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{
					...file(1),
					track_title: 'All Along the Watchtower',
					reason: 'fingerprint_mismatch',
					reason_text:
						'The audio sounds like a different recording than the track it is named after.',
					evidence_title: null,
					evidence_artist: null,
					evidence_score: 0.94
				}
			])
		});

		await expect
			.element(page.getByText('AcoustID heard a different recording (94%).', { exact: false }))
			.toBeVisible();
	});

	it('expands the inline PaperPanel Track-Match Receipt with drift and AcoustID heard evidence', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{
					...file(1),
					original_name: '01 - Voodoo Child.flac',
					display_name: '01 - Voodoo Child.flac',
					track_number: 3,
					track_title: 'Crosstown Traffic',
					duration_seconds: 252,
					expected_duration_seconds: 145,
					reason: 'fingerprint_mismatch',
					reason_text:
						'The audio sounds like a different recording than the track it is named after.',
					evidence_title: 'Voodoo Child (Slight Return)',
					evidence_artist: 'Jimi Hendrix',
					evidence_score: 0.94,
					source: 'soulseek',
					actions: ['import', 'recheck']
				},
				{
					...file(2),
					original_name: '02 - Burning of the Midnight Lamp.flac',
					display_name: '02 - Burning of the Midnight Lamp.flac',
					track_number: 4,
					track_title: 'Burning of the Midnight Lamp',
					duration_seconds: 220,
					expected_duration_seconds: 221,
					reason: 'no_better_than_yours',
					reason_text: 'Your copy is as good or better.',
					source: 'soulseek',
					actions: ['use_this_file']
				}
			])
		});

		const toggle = page.getByRole('button', { name: /Inspect match \(2 files\)/ });
		await expect.element(toggle).toHaveAttribute('aria-expanded', 'false');
		await toggle.click();
		await expect
			.element(page.getByRole('button', { name: /Hide track receipt/ }))
			.toHaveAttribute('aria-expanded', 'true');

		await expect.element(page.getByText('Track-match receipt')).toBeVisible();
		await expect.element(page.getByText('01 - Voodoo Child.flac')).toBeVisible();
		await expect.element(page.getByText('3. Crosstown Traffic')).toBeVisible();
		await expect.element(page.getByText('+1m 47s drift')).toBeVisible();
		await expect
			.element(
				page.getByText('AcoustID heard "Voodoo Child (Slight Return)" by Jimi Hendrix (94%)')
			)
			.toBeVisible();

		// Multi-file card header owns the single filled primary CTA; embedded receipt rows stay outline/ghost.
		const primaryButtons = document.querySelectorAll('.dn-btn-action');
		expect(primaryButtons.length).toBe(1);
		expect(primaryButtons[0]?.textContent?.trim()).toBe('Import 1');
	});

	it('expands single-file Track diff without duplicating HeldFileRow or primary CTA', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{
					...file(1),
					original_name: '01 - Voodoo Child.flac',
					display_name: '01 - Voodoo Child.flac',
					track_number: 3,
					track_title: 'Crosstown Traffic',
					duration_seconds: 252,
					expected_duration_seconds: 145,
					reason: 'fingerprint_mismatch',
					reason_text:
						'The audio sounds like a different recording than the track it is named after.',
					evidence_title: 'Voodoo Child (Slight Return)',
					evidence_artist: 'Jimi Hendrix',
					evidence_score: 0.94,
					source: 'soulseek',
					actions: ['import']
				}
			])
		});

		const diffToggle = page.getByRole('button', { name: 'Track diff' });
		await expect.element(diffToggle).toHaveAttribute('aria-expanded', 'false');
		await diffToggle.click();
		await expect
			.element(page.getByRole('button', { name: 'Hide diff' }))
			.toHaveAttribute('aria-expanded', 'true');

		await expect.element(page.getByText('Track-match receipt')).toBeVisible();
		await expect.element(page.getByText('+1m 47s drift')).toBeVisible();

		// Single-file card renders only 1 Import CTA and 1 Listen control (no duplicate HeldFileRow).
		expect(document.querySelectorAll('.dn-btn-action').length).toBe(1);
		await expect.element(page.getByRole('button', { name: 'Import', exact: true })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Listen', exact: true })).toBeVisible();
	});

	it('enforces single primary CTA on single-file cards when Check this album applies', async () => {
		await renderWithQuery(HeldEntryCard, {
			entry: {
				...entryWithFiles([{ ...file(1), reason: 'album_needs_check', actions: ['import'] }]),
				check_album_id: 'local-album-1'
			}
		});

		const checkLink = page.getByRole('link', { name: 'Check this album' });
		const importBtn = page.getByRole('button', { name: 'Import', exact: true });
		await expect.element(checkLink).toHaveClass(/dn-btn-action/);
		await expect.element(importBtn).toHaveClass(/dn-btn-outline/);
		await expect.element(importBtn).not.toHaveClass(/dn-btn-action/);
	});

	it('surfaces a card-level forensic slip and Use anyway confirm for multi-file DR holds', async () => {
		const api = fakeApi({
			'POST /api/v3/held/{entry_id}/import': {
				imported: 2,
				already_owned: 0,
				discarded: 0,
				still_held: 0,
				message: null
			}
		});
		const view = await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{
					...file(1),
					reason: 'lower_dynamic_range',
					reason_text: 'Incoming copy has lower dynamic range than your library copy.',
					forensic_existing_dr_score: 12,
					forensic_dr_score: 6,
					actions: ['use_this_file']
				},
				{
					...file(2),
					reason: 'lower_dynamic_range',
					reason_text: 'Incoming copy has lower dynamic range than your library copy.',
					forensic_existing_dr_score: 11,
					forensic_dr_score: 7,
					actions: ['use_this_file']
				}
			])
		});

		// Forensic DR summary is visible on the collapsed card without opening Inspect match.
		await expect.element(page.getByTestId('held-forensic-slip')).toBeVisible();
		await expect.element(page.getByText('-6 DR')).toBeVisible();

		const useBtn = page.getByRole('button', { name: 'Use anyway', exact: true });
		await expect.element(useBtn).toHaveClass(/dn-btn-action/);
		await useBtn.click();

		const dialog = page.getByRole('dialog');
		await expect.element(dialog.getByText('Yours goes to the recycle bin.')).toBeVisible();
		await dialog.getByRole('button', { name: 'Use anyway', exact: true }).click();
		await expect.poll(() => api.calls('POST /api/v3/held/{entry_id}/import').length).toBe(1);
		expect(api.calls('POST /api/v3/held/{entry_id}/import')[0].body).toEqual({
			file_ids: [1, 2]
		});
		view.unmount();

		// Multi-file suspect_transcode cards label importIds as Use anyway instead of Import all.
		await renderWithQuery(HeldEntryCard, {
			entry: entryWithFiles([
				{
					...file(3),
					reason: 'suspect_transcode',
					reason_text: 'High-frequency spectral cutoff detected.',
					forensic_cutoff_hz: 16100,
					forensic_confidence: 0.88,
					actions: ['import']
				},
				{
					...file(4),
					reason: 'suspect_transcode',
					reason_text: 'High-frequency spectral cutoff detected.',
					forensic_cutoff_hz: 16000,
					forensic_confidence: 0.85,
					actions: ['import']
				}
			])
		});
		await expect
			.element(page.getByRole('button', { name: 'Use anyway', exact: true }))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Import all' })).not.toBeInTheDocument();

		// Forensic Use anyway on suspect_transcode requires ConfirmDialog before importing.
		await page.getByRole('button', { name: 'Use anyway', exact: true }).click();
		const forensicDialog = page.getByRole('dialog');
		await expect.element(forensicDialog).toBeVisible();
		await forensicDialog.getByRole('button', { name: 'Cancel' }).click();
	});

	it('uses album-level forensic_summary instead of an inconclusive first track', async () => {
		const profileBands = Array.from({ length: 68 }, (_, i) => (i < 48 ? 200 : 12));

		await renderWithQuery(HeldEntryCard, {
			entry: {
				...entryWithFiles([
					{
						...file(10),
						track_title: 'Intro (Inconclusive)',
						reason: 'suspect_transcode',
						forensic_cutoff_hz: null,
						forensic_confidence: null,
						actions: ['import']
					},
					{
						...file(11),
						track_title: 'Main Track',
						reason: 'suspect_transcode',
						forensic_cutoff_hz: 16200,
						forensic_confidence: 0.91,
						forensic_spectral_profile: profileBands,
						actions: ['import']
					}
				]),
				bulk_importable: false,
				forensic_summary: {
					decided_count: 1,
					flagged_count: 1,
					median_cutoff_hz: 16200,
					median_confidence: 0.91,
					spectral_profile: profileBands
				}
			}
		});

		const slip = page.getByTestId('held-forensic-slip');
		await expect.element(slip).toBeVisible();
		await expect.element(slip).toHaveTextContent('16.2 kHz');
		await expect.element(slip).toHaveTextContent('91% confidence');
		await expect.element(page.getByTestId('spectral-cliff-svg')).toBeVisible();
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

	it('names another user to an admin and falls back when no display name is set', async () => {
		const named = await renderWithQuery(HeldEntryCard, { entry: other });
		await expect.element(page.getByText('For Bob', { exact: false })).toBeVisible();
		named.unmount();

		const missing = await renderWithQuery(HeldEntryCard, {
			entry: { ...other, user_id: 'user-3', user_name: null }
		});
		await expect.element(page.getByText('For No display name', { exact: false })).toBeVisible();
		missing.unmount();

		const blank = await renderWithQuery(HeldEntryCard, {
			entry: { ...other, user_id: 'user-4', user_name: '   ' }
		});
		await expect.element(page.getByText('For No display name', { exact: false })).toBeVisible();
		blank.unmount();
	});

	it('hides the owner label on own, import-folder, compact, and non-admin cards', async () => {
		const own = await renderWithQuery(HeldEntryCard, {
			entry: { ...other, user_id: 'admin-1', user_name: 'Admin' }
		});
		await expect.element(page.getByText('For Admin', { exact: false })).not.toBeInTheDocument();
		own.unmount();

		const importFolder = await renderWithQuery(HeldEntryCard, { entry: leftover });
		const subtitle = page.getByText('2 files · FLAC · Import folder', { exact: false });
		await expect.element(subtitle).toBeVisible();
		expect(subtitle.element().textContent ?? '').not.toContain('For ');
		importFolder.unmount();

		const compactCard = await renderWithQuery(HeldEntryCard, {
			entry: other,
			compact: true,
			embedded: true
		});
		await expect.element(page.getByText('For Bob', { exact: false })).not.toBeInTheDocument();
		compactCard.unmount();

		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Ada',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'Ada'
			})
		);
		const member = await renderWithQuery(HeldEntryCard, { entry: other });
		await expect.element(page.getByText('For Bob', { exact: false })).not.toBeInTheDocument();
		member.unmount();
	});
});

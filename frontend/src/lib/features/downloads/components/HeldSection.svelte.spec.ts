import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';

import HeldSection from './HeldSection.svelte';

function file(id: number, reason: 'no_better_than_yours' | 'no_album_match'): HeldFile {
	const same = reason === 'no_better_than_yours';
	return {
		id,
		original_name: `Album ${id}/01 Song.flac`,
		release_mbid: null,
		release_track_mbid: null,
		recording_mbid: null,
		disc_number: 1,
		track_number: 1,
		track_title: null,
		file_format: 'flac',
		duration_seconds: 180,
		expected_duration_seconds: null,
		evidence_title: null,
		evidence_artist: null,
		evidence_score: null,
		reason,
		reason_text: same ? 'Your copy is as good or better.' : 'No album matched these files.',
		reason_action: '',
		reason_kind: 'hold',
		reason_detail: null,
		source: 'import_folder',
		source_task_id: null,
		created_at: 1,
		actions: same ? ['use_this_file'] : []
	};
}

function entry(id: number, reason: 'no_better_than_yours' | 'no_album_match'): HeldEntry {
	return {
		id,
		origin: 'import_folder',
		state: 'held',
		release_group_mbid: null,
		recording_mbid: null,
		drop_item_id: id,
		artist_name: 'Artist',
		album_title: `Album ${id}`,
		created_at: 1,
		expires_at: null,
		files: [file(id, reason)]
	};
}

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

describe('the held list in bulk', () => {
	it('imports every entry shown for one reason, says what it replaces, and lists what failed', async () => {
		const api = fakeApi({
			'POST /api/v3/held/bulk': {
				results: [
					{
						entry_id: 1,
						done: { imported: 1, already_owned: 0, discarded: 0, still_held: 0, message: null },
						error: null
					},
					{ entry_id: 2, done: null, error: 'This entry is already being handled.' }
				]
			}
		});
		await renderWithQuery(HeldSection, {
			entries: [
				entry(1, 'no_better_than_yours'),
				entry(2, 'no_better_than_yours'),
				entry(3, 'no_album_match')
			]
		});

		await page.getByRole('combobox', { name: 'Show' }).selectOptions('no_better_than_yours');
		await expect.element(page.getByText('Album 3')).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Select all shown (2)' }).click();
		await expect.element(page.getByText('2 selected')).toBeVisible();

		await page.getByRole('button', { name: 'Import', exact: true }).click();
		const dialog = page.getByRole('dialog');
		await expect
			.element(dialog.getByText('2 files would replace copies in your library', { exact: false }))
			.toBeVisible();
		await dialog.getByRole('button', { name: 'Import' }).click();

		await expect.poll(() => api.calls('POST /api/v3/held/bulk').length).toBe(1);
		expect(api.calls('POST /api/v3/held/bulk')[0].body).toEqual({
			entry_ids: [1, 2],
			action: 'import'
		});
		await expect.element(page.getByText('1 entry not handled')).toBeVisible();
		await expect.element(page.getByText('This entry is already being handled.')).toBeVisible();
	});

	it('never discards a ticked entry the filter hides', async () => {
		const api = fakeApi({ 'POST /api/v3/held/bulk': { results: [] } });
		await renderWithQuery(HeldSection, {
			entries: [entry(1, 'no_better_than_yours'), entry(2, 'no_album_match')]
		});

		await page.getByRole('button', { name: 'Select all shown (2)' }).click();
		await page.getByRole('combobox', { name: 'Show' }).selectOptions('no_album_match');
		await expect.element(page.getByText('1 selected')).toBeVisible();

		await page.getByRole('button', { name: 'Discard', exact: true }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Discard' }).click();

		await expect.poll(() => api.calls('POST /api/v3/held/bulk').length).toBe(1);
		expect(api.calls('POST /api/v3/held/bulk')[0].body).toEqual({
			entry_ids: [2],
			action: 'discard'
		});
	});
});

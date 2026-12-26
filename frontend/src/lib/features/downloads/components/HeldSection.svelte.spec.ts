import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { api } from '$lib/api/client';
import { SessionExpiredError } from '$lib/api/errors';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi } from '$lib/test/api';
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

const done = (entry_id: number) => ({
	entry_id,
	status: 'done' as const,
	done: { imported: 1, already_owned: 0, discarded: 0, still_held: 0, message: null },
	message: null
});

const many = (n: number, reason: 'no_better_than_yours' | 'no_album_match') =>
	Array.from({ length: n }, (_, i) => entry(i + 1, reason));

describe('the held list in bulk', () => {
	it('imports five entries a call on a paper warning, skips what it cannot take and lists what failed', async () => {
		const api = fakeApi({
			'POST /api/v3/held/bulk': (request) => ({
				results: (request.body as { entry_ids: number[] }).entry_ids.map((id) =>
					id === 2
						? {
								entry_id: id,
								status: 'failed' as const,
								done: null,
								message: 'This entry is already being handled.'
							}
						: done(id)
				)
			})
		});
		await renderWithQuery(HeldSection, {
			entries: [...many(6, 'no_better_than_yours'), entry(7, 'no_album_match')]
		});

		const selectAll = page.getByRole('button', { name: 'Select all shown (7)' });
		await selectAll.click();
		await expect.element(selectAll).toBeDisabled();
		await expect.element(page.getByText('7 selected')).toBeVisible();
		expect(
			page
				.getByRole('checkbox', { name: 'Select Album 1', exact: true })
				.element()
				.closest('article')
				?.classList.contains('bg-selected')
		).toBe(true);
		await page.getByRole('button', { name: 'Import', exact: true }).click();

		const dialog = page.getByRole('dialog', { name: 'Import 6 files?' });
		await expect
			.element(
				dialog.getByText(
					'6 files go into your library. All 6 replace your copies, which go to the recycle bin.'
				)
			)
			.toBeVisible();
		await expect
			.element(dialog.getByText('Artist - Album 7 has nothing to import and stays held.'))
			.toBeVisible();
		const confirm = dialog.getByRole('button', { name: 'Import', exact: true });
		expect(confirm.element().classList.contains('btn-warning')).toBe(true);
		expect(confirm.element().closest('[data-theme]')?.classList.contains('bg-paper')).toBe(true);
		await confirm.click();

		await expect.poll(() => api.calls('POST /api/v3/held/bulk').length).toBe(2);
		expect(api.calls('POST /api/v3/held/bulk').map((call) => call.body)).toEqual([
			{ entry_ids: [1, 2, 3, 4, 5], action: 'import' },
			{ entry_ids: [6], action: 'import' }
		]);
		await expect.element(page.getByText("Couldn't handle 1 entry")).toBeVisible();
		await expect.element(page.getByText('This entry is already being handled.')).toBeVisible();
		// The failed entry stays ticked for one-press retry; succeeded and skipped ones clear.
		await expect.element(page.getByText('1 selected')).toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: 'Select Album 2', exact: true }))
			.toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Select Album 1', exact: true }))
			.not.toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Select Album 7', exact: true }))
			.not.toBeChecked();

		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect.element(page.getByText("Couldn't handle 1 entry")).not.toBeInTheDocument();
	});

	it('discards 25 entries a call on a paper danger confirm and keeps what was done when a call fails', async () => {
		let call = 0;
		const api = fakeApi({
			'POST /api/v3/held/bulk': (request) => {
				call += 1;
				if (call > 1) return apiError(409, 'CONFLICT', 'The held list changed.');
				return { results: (request.body as { entry_ids: number[] }).entry_ids.map(done) };
			}
		});
		await renderWithQuery(HeldSection, { entries: many(27, 'no_album_match') });

		await page.getByRole('button', { name: 'Select all shown (27)' }).click();
		await page.getByRole('button', { name: 'Discard', exact: true }).click();

		const dialog = page.getByRole('dialog', { name: 'Discard 27 files?' });
		await expect
			.element(
				dialog.getByText(
					'Deletes 27 files from the import folder. Nothing in your library changes.'
				)
			)
			.toBeVisible();
		const confirm = dialog.getByRole('button', { name: 'Discard', exact: true });
		expect(confirm.element().classList.contains('btn-error')).toBe(true);
		expect(confirm.element().closest('[data-theme]')?.classList.contains('bg-paper')).toBe(true);
		await confirm.click();

		await expect.poll(() => api.calls('POST /api/v3/held/bulk').length).toBe(2);
		expect(
			api.calls('POST /api/v3/held/bulk').map((c) => (c.body as { entry_ids: number[] }).entry_ids)
		).toEqual([Array.from({ length: 25 }, (_, i) => i + 1), [26, 27]]);
		await expect.element(page.getByText('Stopped early')).toBeVisible();
		await expect
			.element(
				page.getByText('Stopped: The held list changed. 2 entries may not have been handled.')
			)
			.toBeVisible();
		// Untried entries stay ticked so one press retries them.
		await expect.element(page.getByText('2 selected')).toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: 'Select Album 26', exact: true }))
			.toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Select Album 27', exact: true }))
			.toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Select Album 1', exact: true }))
			.not.toBeChecked();
	});

	it('never discards a ticked entry the filter hides', async () => {
		const api = fakeApi({ 'POST /api/v3/held/bulk': { results: [] } });
		await renderWithQuery(HeldSection, {
			entries: [entry(1, 'no_better_than_yours'), entry(2, 'no_album_match')]
		});

		await page.getByRole('button', { name: 'Select all shown (2)' }).click();
		await page.getByRole('combobox', { name: 'Show' }).selectOptions('no_album_match');
		await expect.element(page.getByText('1 selected')).toBeVisible();

		// On a phone the bar docks at the foot as one short strip.
		await page.viewport(390, 844);
		const bar = page.getByRole('region', { name: 'Selected held entries' });
		await expect.poll(() => getComputedStyle(bar.element()).position).toBe('fixed');
		expect(bar.element().getBoundingClientRect().height).toBeLessThan(160);

		await page.getByRole('button', { name: 'Discard', exact: true }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Discard', exact: true }).click();

		await expect.poll(() => api.calls('POST /api/v3/held/bulk').length).toBe(1);
		expect(api.calls('POST /api/v3/held/bulk')[0].body).toEqual({
			entry_ids: [2],
			action: 'discard'
		});
	});

	it('uses singular grammar when importing one file, replacing one copy, or leaving one file held', async () => {
		await renderWithQuery(HeldSection, {
			entries: [
				{
					...entry(1, 'no_better_than_yours'),
					files: [file(1, 'no_better_than_yours'), file(2, 'no_album_match')]
				},
				{
					...entry(2, 'no_better_than_yours'),
					files: [{ ...file(3, 'no_better_than_yours'), actions: ['import'] }]
				}
			]
		});

		const bar = page.getByRole('region', { name: 'Selected held entries' });

		await page.getByRole('checkbox', { name: 'Select Album 1', exact: true }).click();
		await bar.getByRole('button', { name: 'Import', exact: true }).click();

		const singleDialog = page.getByRole('dialog', { name: 'Import 1 file?' });
		await expect
			.element(
				singleDialog.getByText(
					'1 file goes into your library. It replaces your copy, which goes to the recycle bin.'
				)
			)
			.toBeVisible();
		await expect
			.element(singleDialog.getByText('1 file needs its own button and stays held.'))
			.toBeVisible();
		await singleDialog.getByRole('button', { name: 'Cancel' }).click();

		await page.getByRole('checkbox', { name: 'Select Album 2', exact: true }).click();
		await bar.getByRole('button', { name: 'Import', exact: true }).click();

		const mixedDialog = page.getByRole('dialog', { name: 'Import 2 files?' });
		await expect
			.element(
				mixedDialog.getByText(
					'2 files go into your library. 1 replaces your copy, which goes to the recycle bin.'
				)
			)
			.toBeVisible();
		await expect
			.element(mixedDialog.getByText('1 file needs its own button and stays held.'))
			.toBeVisible();
	});

	it('scrubs 500 internal errors with ref and suppresses SessionExpiredError on bulk held calls', async () => {
		const showSpy = vi.spyOn(toastStore, 'show');
		try {
			fakeApi({
				'POST /api/v3/held/bulk': () =>
					apiError(500, 'INTERNAL_ERROR', 'raw internal stack trace', {
						error_id: 'err_held_500'
					})
			});
			await renderWithQuery(HeldSection, {
				entries: [entry(1, 'no_album_match'), entry(2, 'no_album_match')]
			});

			await page.getByRole('checkbox', { name: 'Select Album 1', exact: true }).click();
			await page.getByRole('button', { name: 'Discard', exact: true }).click();
			await page.getByRole('dialog').getByRole('button', { name: 'Discard', exact: true }).click();

			await expect.element(page.getByText('Stopped early')).toBeVisible();
			await expect
				.element(page.getByText('Stopped: Could not finish. 1 entry may not have been handled.'))
				.toBeVisible();
			expect(showSpy).toHaveBeenCalledWith(
				expect.objectContaining({
					message: 'Could not finish (ref err_held_500)',
					type: 'error'
				})
			);
			expect(showSpy.mock.calls[0]?.[0]?.message).not.toContain('raw internal stack trace');

			showSpy.mockClear();
			const postSpy = vi.spyOn(api.v3, 'POST').mockRejectedValueOnce(new SessionExpiredError());
			try {
				await page.getByRole('button', { name: 'Dismiss' }).click();
				await page.getByRole('button', { name: 'Discard', exact: true }).click();
				await page
					.getByRole('dialog')
					.getByRole('button', { name: 'Discard', exact: true })
					.click();

				await expect.poll(() => postSpy.mock.calls.length).toBe(1);
				await expect.element(page.getByText('Stopped early')).not.toBeInTheDocument();
				expect(showSpy).not.toHaveBeenCalled();
			} finally {
				postSpy.mockRestore();
			}
		} finally {
			showSpy.mockRestore();
		}
	});
});

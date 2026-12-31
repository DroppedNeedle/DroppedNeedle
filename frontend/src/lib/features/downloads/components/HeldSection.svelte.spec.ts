import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { api } from '$lib/api/client';
import { SessionExpiredError } from '$lib/api/errors';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { serverEvents } from '$lib/queries/events/dispatcher';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';

import HeldSection from './HeldSection.svelte';

type Reason = 'no_better_than_yours' | 'fingerprint_unconfirmed' | 'no_album_match';

function file(id: number, reason: Reason): HeldFile {
	const same = reason !== 'no_album_match';
	return {
		id,
		original_name: `Album ${id}/01 Song.flac`,
		display_name: `Album ${id}/01 Song.flac`,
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

function entry(id: number, reason: Reason): HeldEntry {
	return {
		id,
		user_id: null,
		user_name: null,
		origin: 'import_folder',
		state: 'held',
		release_group_mbid: null,
		recording_mbid: null,
		drop_item_id: id,
		artist_name: 'Artist',
		album_title: `Album ${id}`,
		created_at: 1,
		expires_at: null,
		is_loose_unit: false,
		bulk_importable: reason === 'no_better_than_yours',
		files: [file(id, reason)]
	};
}

beforeEach(() => {
	localStorage.clear();
	sessionStorage.clear();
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

const many = (n: number, reason: Reason) =>
	Array.from({ length: n }, (_, i) => entry(i + 1, reason));

describe('the held list in bulk', () => {
	it('imports up to 5 entries synchronously on a paper warning, skips what it cannot take and lists what failed', async () => {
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
			entries: [...many(4, 'no_better_than_yours'), entry(5, 'no_album_match')]
		});

		const selectAll = page.getByRole('button', { name: 'Select all shown (5)' });
		await selectAll.click();
		await expect.element(selectAll).toBeDisabled();
		await expect.element(page.getByText('5 selected')).toBeVisible();
		expect(
			page
				.getByRole('checkbox', { name: 'Select Album 1', exact: true })
				.element()
				.closest('article')
				?.classList.contains('bg-selected')
		).toBe(true);
		await page.getByRole('button', { name: 'Import', exact: true }).click();

		const dialog = page.getByRole('dialog', { name: 'Import 4 files?' });
		await expect
			.element(
				dialog.getByText(
					'4 files go into your library. All 4 replace your copies, which go to the recycle bin.'
				)
			)
			.toBeVisible();
		await expect
			.element(dialog.getByText('Artist - Album 5 has nothing to import and stays held.'))
			.toBeVisible();
		const confirm = dialog.getByRole('button', { name: 'Import', exact: true });
		expect(confirm.element().classList.contains('btn-warning')).toBe(true);
		expect(confirm.element().closest('[data-theme]')?.classList.contains('bg-paper')).toBe(true);
		await confirm.click();

		await expect.poll(() => api.calls('POST /api/v3/held/bulk').length).toBe(1);
		expect(api.calls('POST /api/v3/held/bulk')[0].body).toEqual({
			entry_ids: [1, 2, 3, 4],
			action: 'import'
		});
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
			.element(page.getByRole('checkbox', { name: 'Select Album 5', exact: true }))
			.not.toBeChecked();

		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect.element(page.getByText("Couldn't handle 1 entry")).not.toBeInTheDocument();
	});

	it('queues 6+ imports asynchronously via 202, updates progress via SSE, and re-selects failed entries', async () => {
		let jobState: 'running' | 'done' = 'running';
		let downloadsChangedHandler: (() => void) | null = null;
		const onSpy = vi.spyOn(serverEvents, 'on').mockImplementation((event, handler) => {
			if (event === 'downloads.changed') {
				downloadsChangedHandler = handler as () => void;
			}
			return () => {
				if (event === 'downloads.changed') downloadsChangedHandler = null;
			};
		});
		try {
			const api = fakeApi({
				'POST /api/v3/held/bulk': {
					results: [],
					job_id: '42',
					queued: 6
				},
				'GET /api/v3/held/bulk/{job_id}': () =>
					jobState === 'running'
						? {
								job_id: '42',
								action: 'import' as const,
								state: 'running' as const,
								processed: 4,
								total: 6,
								results: [],
								message: null
							}
						: {
								job_id: '42',
								action: 'import' as const,
								state: 'done' as const,
								processed: 6,
								total: 6,
								results: [1, 2, 3, 4, 5, 6].map((id) =>
									id === 2
										? {
												entry_id: id,
												status: 'failed' as const,
												done: null,
												message: 'This entry is already being handled.'
											}
										: done(id)
								),
								message: null
							}
			});

			await renderWithQuery(HeldSection, {
				entries: [...many(6, 'no_better_than_yours'), entry(7, 'no_album_match')]
			});

			await page.getByRole('button', { name: 'Select all shown (7)' }).click();
			await page.getByRole('button', { name: 'Import', exact: true }).click();
			await page.getByRole('dialog').getByRole('button', { name: 'Import', exact: true }).click();

			await expect.poll(() => api.calls('POST /api/v3/held/bulk').length).toBe(1);
			expect(api.calls('POST /api/v3/held/bulk')[0].body).toEqual({
				entry_ids: [1, 2, 3, 4, 5, 6],
				action: 'import'
			});
			await expect.element(page.getByText('Importing... 4 of 6')).toBeVisible();
			expect(sessionStorage.getItem('dn:held-bulk:admin-1')).toContain('"jobId":"42"');

			// Server emits downloads.changed SSE -> query refetches and settles.
			jobState = 'done';
			expect(downloadsChangedHandler).not.toBeNull();
			downloadsChangedHandler!();

			await expect.element(page.getByText("Couldn't handle 1 entry")).toBeVisible();
			await expect.element(page.getByText('This entry is already being handled.')).toBeVisible();
			await expect.element(page.getByText('1 selected')).toBeVisible();
			await expect
				.element(page.getByRole('checkbox', { name: 'Select Album 2', exact: true }))
				.toBeChecked();
			expect(sessionStorage.getItem('dn:held-bulk:admin-1')).toBeNull();
		} finally {
			onSpy.mockRestore();
		}
	});

	it('restores an in-flight async bulk job from sessionStorage on mount', async () => {
		sessionStorage.setItem(
			'dn:held-bulk:admin-1',
			JSON.stringify({
				jobId: '99',
				action: 'import',
				total: 8,
				names: { 1: 'Artist - Album 1' }
			})
		);
		fakeApi({
			'GET /api/v3/held/bulk/{job_id}': {
				job_id: '99',
				action: 'import' as const,
				state: 'running' as const,
				processed: 3,
				total: 8,
				results: [],
				message: null
			}
		});
		await renderWithQuery(HeldSection, { entries: many(2, 'no_better_than_yours') });

		await expect.element(page.getByText('Importing... 3 of 8')).toBeVisible();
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

	it('never promises bulk import on forensic holds marked bulk_importable: false', async () => {
		const forensicEntry: HeldEntry = {
			...entry(10, 'no_better_than_yours'),
			bulk_importable: false,
			files: [
				{
					...file(10, 'no_better_than_yours'),
					reason: 'suspect_transcode',
					reason_text: 'Sharp high-frequency cutoff detected.',
					actions: ['import']
				}
			]
		};
		await renderWithQuery(HeldSection, {
			entries: [forensicEntry, entry(11, 'no_album_match')]
		});
		await page.getByRole('checkbox', { name: 'Select Album 10', exact: true }).click();
		await expect.element(page.getByRole('button', { name: 'Import', exact: true })).toBeDisabled();
	});

	it('shows a held-copy filter banner, clears it, and keeps the anchor for a resolved copy', async () => {
		let cleared = 0;
		const first = await renderWithQuery(HeldSection, {
			id: 'queue-to-decide',
			entries: [entry(1, 'no_better_than_yours')],
			heldEntryId: 1,
			onshowall: () => {
				cleared += 1;
			}
		});

		await expect.element(page.getByText('Showing one held copy')).toBeVisible();
		expect(document.getElementById('queue-to-decide')).not.toBeNull();
		await page.getByRole('button', { name: 'Show all held files' }).click();
		expect(cleared).toBe(1);
		first.unmount();

		const second = await renderWithQuery(HeldSection, {
			id: 'queue-to-decide',
			entries: [],
			heldEntryId: 42,
			onshowall: () => {
				cleared += 1;
			}
		});
		await expect
			.element(page.getByText(/That held copy is no longer waiting for review/))
			.toBeVisible();
		await expect.element(page.getByText('Showing one held copy')).not.toBeInTheDocument();
		expect(document.getElementById('queue-to-decide')).not.toBeNull();
		await page.getByRole('button', { name: 'Show all held files' }).click();
		expect(cleared).toBe(2);
		second.unmount();
	});

	it('shows an inline error and retries instead of saying the held copy is gone', async () => {
		let retried = 0;
		let cleared = 0;
		await renderWithQuery(HeldSection, {
			id: 'queue-to-decide',
			entries: [],
			heldEntryId: 42,
			error: true,
			onretry: () => {
				retried += 1;
			},
			onshowall: () => {
				cleared += 1;
			}
		});

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent("Couldn't load the held files.");
		await expect
			.element(page.getByText(/That held copy is no longer waiting for review/))
			.not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Retry' }).click();
		expect(retried).toBe(1);
		await page.getByRole('button', { name: 'Show all held files' }).click();
		expect(cleared).toBe(1);
	});

	it('scrolls to its hash anchor once the held list renders', async () => {
		const scroll = vi.spyOn(Element.prototype, 'scrollIntoView').mockImplementation(() => {});
		const before = `${location.pathname}${location.search}`;
		history.replaceState(history.state, '', `${before}#queue-to-decide`);
		try {
			await renderWithQuery(HeldSection, {
				id: 'queue-to-decide',
				entries: [entry(1, 'no_better_than_yours')],
				heldEntryId: 1
			});
			await expect.poll(() => scroll.mock.calls.length).toBeGreaterThan(0);
			expect(scroll.mock.contexts).toContain(document.getElementById('queue-to-decide'));
		} finally {
			scroll.mockRestore();
			history.replaceState(history.state, '', before);
		}
	});

	it('never bulk-imports files AcoustID could not confirm, even beside a replaceable copy', async () => {
		const api = fakeApi({ 'POST /api/v3/held/bulk': { results: [] } });
		const pure: HeldEntry = {
			...entry(20, 'fingerprint_unconfirmed'),
			bulk_importable: true,
			files: [
				{
					...file(20, 'fingerprint_unconfirmed'),
					actions: ['use_this_file', 'recheck']
				}
			]
		};
		const view = await renderWithQuery(HeldSection, {
			entries: [pure, entry(23, 'no_album_match')]
		});
		await page.getByRole('checkbox', { name: 'Select Album 20', exact: true }).click();
		await expect.element(page.getByRole('button', { name: 'Import', exact: true })).toBeDisabled();
		view.unmount();

		const mixed: HeldEntry = {
			...entry(21, 'no_better_than_yours'),
			bulk_importable: true,
			files: [
				file(21, 'no_better_than_yours'),
				{
					...file(22, 'fingerprint_unconfirmed'),
					actions: ['use_this_file', 'recheck']
				}
			]
		};
		await renderWithQuery(HeldSection, {
			entries: [mixed, entry(24, 'no_album_match')]
		});
		await page.getByRole('checkbox', { name: 'Select Album 21', exact: true }).click();
		await page.getByRole('button', { name: 'Import', exact: true }).click();
		const dialog = page.getByRole('dialog', { name: 'Import 1 file?' });
		await expect
			.element(
				dialog.getByText(
					'1 file goes into your library. It replaces your copy, which goes to the recycle bin.'
				)
			)
			.toBeVisible();
		await expect
			.element(dialog.getByText('1 file needs its own button and stays held.'))
			.toBeVisible();
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		expect(api.calls('POST /api/v3/held/bulk').length).toBe(0);
	});
});

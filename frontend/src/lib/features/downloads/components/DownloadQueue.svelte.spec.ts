import { get } from 'svelte/store';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import { queryClient } from '$lib/queries/QueryClient';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { testGoto, testPage } from '$lib/test/page.svelte';
import type { DownloadTask, HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';

import DownloadQueue from './DownloadQueue.svelte';

const year = new Date().getFullYear();
const DOWNLOAD_EXPIRES = new Date(year, 5, 23).getTime();
const UPLOAD_EXPIRES = new Date(year, 6, 4).getTime();

function file(id: number, over: Partial<HeldFile> = {}): HeldFile {
	return {
		id,
		original_name: `Drift/${id}.flac`,
		display_name: `Drift/${id}.flac`,
		release_mbid: null,
		release_track_mbid: null,
		recording_mbid: null,
		disc_number: 1,
		track_number: id,
		track_title: `Track ${id}`,
		file_format: 'flac',
		duration_seconds: 180,
		expected_duration_seconds: null,
		evidence_title: null,
		evidence_artist: null,
		evidence_score: null,
		reason: 'tag_mismatch',
		reason_text: 'Its tags name another album.',
		reason_action: 'Listen, then import or discard it.',
		reason_kind: 'hold',
		reason_detail: null,
		source: 'soulseek',
		source_task_id: 'task-1',
		created_at: 1,
		actions: ['import'],
		...over
	};
}

const download: HeldEntry = {
	id: 1,
	user_id: 'curator-1',
	user_name: 'Curator',
	origin: 'download',
	state: 'held',
	is_loose_unit: false,
	release_group_mbid: null,
	recording_mbid: null,
	drop_item_id: null,
	artist_name: 'Vela',
	album_title: 'Drift',
	created_at: 1,
	expires_at: DOWNLOAD_EXPIRES,
	bulk_importable: true,
	files: [file(1), file(2)]
};

const upload: HeldEntry = {
	id: 2,
	user_id: 'curator-1',
	user_name: 'Curator',
	origin: 'upload',
	state: 'held',
	is_loose_unit: false,
	release_group_mbid: null,
	recording_mbid: null,
	drop_item_id: 7,
	artist_name: 'Orla',
	album_title: 'Tidewater',
	created_at: 2,
	expires_at: UPLOAD_EXPIRES,
	bulk_importable: true,
	files: [
		file(3, { source: 'upload', source_task_id: null }),
		file(4, { source: 'upload', source_task_id: null })
	]
};

function task(id: string, over: Partial<DownloadTask> = {}): DownloadTask {
	return {
		id,
		user_id: 'curator-1',
		download_type: 'album',
		origin: 'user',
		source: 'soulseek',
		release_group_mbid: `rg-${id}`,
		release_mbid: null,
		edition_pinned: false,
		release_track_mbid: null,
		recording_mbid: null,
		artist_name: 'Vela',
		album_title: `Album ${id}`,
		track_title: null,
		year: 2020,
		status: 'cancelled',
		progress_percent: 0,
		total_size_bytes: null,
		downloaded_bytes: 0,
		files_total: 0,
		files_completed: 0,
		files_failed: 0,
		source_username: null,
		search_job_id: null,
		candidate_index: null,
		retry_count: 0,
		created_at: 1,
		updated_at: 1,
		completed_at: null,
		next_retry_at: null,
		retry_max: 0,
		acquisition_cleanup_state: 'not_tracked',
		quality_format: null,
		quality_bit_depth: null,
		quality_sample_rate: null,
		advertised_queue_depth: null,
		queue_position_start: null,
		queue_position_end: null,
		remote_queued: false,
		attempt_number: 0,
		attempt_total: 0,
		has_next_source: false,
		held_for_review: false,
		...over
	};
}

const settled = (code: 'already_in_library' | 'already_downloading') => ({
	code,
	kind: 'settled' as const,
	text: code === 'already_in_library' ? 'Already in your library.' : 'Already downloading.',
	action: 'Nothing to do.'
});

const keptUntil = (ms: number) =>
	`Kept until ${new Date(ms).toLocaleDateString(undefined, { day: 'numeric', month: 'short' })}`;

type TasksResponse = RouteData<'GET /api/v3/downloads/tasks'>;

function tasksPage(items: DownloadTask[] = [], extra: Partial<TasksResponse> = {}): TasksResponse {
	return {
		items,
		page: 1,
		page_size: 100,
		total: items.length,
		has_more: false,
		retry_ladder_minutes: [],
		...extra
	};
}

function heldPage(items: RouteData<'GET /api/v3/held'>['items'] = []) {
	return { items, next_cursor: null, total: items.length };
}

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/downloads/tasks': tasksPage(),
		'GET /api/v3/held': heldPage(),
		...overrides
	});
}

beforeEach(() => {
	localStorage.clear();
	signInAs('trusted', { id: 'curator-1', display_name: 'Curator', username: 'curator' });
	testPage.url = new URL('http://localhost/downloads');
	testGoto.mockClear();
});

function deferred<T>() {
	let resolve!: (value: T) => void;
	const promise = new Promise<T>((done) => (resolve = done));
	return { promise, resolve };
}

describe('the held list on the Downloads queue', () => {
	it('shows a held download and a held upload as two entries with the same actions', async () => {
		const api = serve({ 'GET /api/v3/held': heldPage([download, upload]) });
		await renderWithQuery(DownloadQueue, {});

		await expect.element(page.getByText('2 to decide', { exact: true })).toBeVisible();
		const decideJump = page
			.getByRole('navigation', { name: 'Jump to queue section' })
			.getByRole('link', { name: '2 to decide' });
		await expect.element(decideJump).toHaveAttribute('href', '#queue-to-decide');
		onTestFinished(() =>
			history.replaceState(history.state, '', `${location.pathname}${location.search}`)
		);
		await decideJump.click();
		await expect.poll(() => location.hash).toBe('#queue-to-decide');

		for (const [title, expires] of [
			['Drift', DOWNLOAD_EXPIRES],
			['Tidewater', UPLOAD_EXPIRES]
		] as const) {
			const card = page.getByRole('article').filter({ hasText: title });
			await expect.element(card.getByText(keptUntil(expires))).toBeVisible();
			await expect.element(card.getByRole('button', { name: 'Import all' })).toBeVisible();
			await expect.element(card.getByRole('button', { name: 'Match…' })).toBeVisible();
			await expect.element(card.getByRole('button', { name: 'Discard all' })).toBeVisible();
		}

		await expect.poll(() => api.calls('GET /api/v3/held').length).toBe(1);
		expect(api.calls('GET /api/v3/held')[0]?.query.get('all')).toBeNull();
	});

	it('narrows to ?held=<id>, preserves other params on clear, and keeps the section mounted while loading', async () => {
		testPage.url = new URL('http://localhost/downloads?held=2&from=wanted');
		const pending = deferred<RouteData<'GET /api/v3/held'>>();
		let unfilteredCalls = 0;
		const api = serve({
			'GET /api/v3/held': ({ query }) => {
				if (query.get('entry_id') === '2') return heldPage([upload]);
				unfilteredCalls += 1;
				return pending.promise;
			}
		});
		await renderWithQuery(DownloadQueue, {});

		await expect.element(page.getByText('Showing one held copy')).toBeVisible();
		await expect.element(page.getByText('Tidewater')).toBeVisible();
		await expect.element(page.getByText('Drift')).not.toBeInTheDocument();
		await expect.poll(() => api.calls('GET /api/v3/held').at(-1)?.query.get('entry_id')).toBe('2');

		await page.getByRole('button', { name: 'Show all held files' }).click();
		await expect.poll(() => testGoto.mock.calls.length).toBe(1);
		const target = testGoto.mock.calls[0]?.[0] as URL;
		expect(target.searchParams.get('held')).toBeNull();
		expect(target.searchParams.get('from')).toBe('wanted');
		expect(testGoto.mock.calls[0]?.[1]).toEqual(
			expect.objectContaining({ replaceState: true, noScroll: true, keepFocus: true })
		);

		await expect.poll(() => unfilteredCalls).toBe(1);
		await expect.element(page.getByText('Showing one held copy')).not.toBeInTheDocument();
		expect(document.getElementById('queue-to-decide')).not.toBeNull();
		await expect.element(page.getByText('Nothing on the turntable')).not.toBeInTheDocument();

		pending.resolve(heldPage([download, upload]));
		await expect.element(page.getByText('Drift')).toBeVisible();
		await expect.element(page.getByText('Tidewater')).toBeVisible();
		await expect.element(page.getByText('Nothing on the turntable')).not.toBeInTheDocument();
	});

	it('keeps other held tasks out of Needs you while ?held is active', async () => {
		testPage.url = new URL('http://localhost/downloads?held=2');
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([
				task('other-held', { held_for_review: true, status: 'failed' })
			]),
			'GET /api/v3/held': heldPage([upload])
		});
		await renderWithQuery(DownloadQueue, {});

		await expect.element(page.getByText('Tidewater')).toBeVisible();
		await expect.element(page.getByText('Needs you')).not.toBeInTheDocument();
		await expect.element(page.getByText('Album other-held')).not.toBeInTheDocument();
	});

	it('shows an inline error for a failed ?held read and retries it', async () => {
		testPage.url = new URL('http://localhost/downloads?held=2');
		let attempts = 0;
		fakeApi({
			'GET /api/v3/downloads/tasks': tasksPage(),
			'GET /api/v3/held': ({ query }) => {
				attempts += 1;
				if (attempts === 1) return apiError(500, 'INTERNAL', 'boom');
				return query.get('entry_id') === '2' ? heldPage([upload]) : heldPage([download, upload]);
			}
		});
		await renderWithQuery(DownloadQueue, {});

		const alert = page.getByRole('alert');
		await expect.element(alert).toHaveTextContent("Couldn't load the held files.");
		await expect
			.element(page.getByText(/That held copy is no longer waiting/))
			.not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Retry' }).click();
		await expect.poll(() => attempts).toBe(2);
		await expect.element(page.getByText('Tidewater')).toBeVisible();
		await expect.element(page.getByRole('alert')).not.toBeInTheDocument();
	});
});

describe('a held file retried by itself', () => {
	it('says when it is next tried', async () => {
		const at = new Date(year + 1, 0, 2, 9, 30);
		const day = at.toLocaleDateString(undefined, { day: 'numeric', month: 'short' });
		const time = at.toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
		serve({
			'GET /api/v3/held': heldPage([
				{
					...download,
					next_retry_at: at.getTime(),
					files: [file(1, { reason: 'target_occupied', actions: ['retry'] })]
				}
			])
		});
		await renderWithQuery(DownloadQueue, {});

		await expect
			.element(page.getByText(`Tries again by itself on ${day} at ${time}`))
			.toBeVisible();
	});
});

describe('finished downloads on the Downloads queue', () => {
	it('files a settled stop with finished work and counts only real misses', async () => {
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([
				task('done', { status: 'completed' }),
				task('owned', { reason: settled('already_in_library') }),
				task('stopped'),
				task('broke', { status: 'failed' })
			])
		});
		await renderWithQuery(DownloadQueue, {});

		await expect
			.element(page.getByRole('button', { name: /^History/ }))
			.toHaveTextContent("1 in your crate · 2 didn't make it");

		const crateJump = page
			.getByRole('navigation', { name: 'Jump to queue section' })
			.getByRole('link', { name: '1 in your crate' });
		await expect.element(crateJump).toHaveAttribute('href', '#queue-history');
		await expect
			.element(page.getByRole('article').filter({ hasText: 'Album done' }))
			.not.toBeInTheDocument();
		onTestFinished(() =>
			history.replaceState(history.state, '', `${location.pathname}${location.search}`)
		);
		await crateJump.click();
		await expect.element(page.getByRole('article').filter({ hasText: 'Album done' })).toBeVisible();
		await expect.poll(() => location.hash).toBe('#queue-history');
	});

	it("links a stop to another user's download fetching the same album", async () => {
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([
				task('live', {
					user_id: 'listener-2',
					status: 'downloading',
					release_group_mbid: 'RG-1',
					created_at: 2
				}),
				task('waited', { release_group_mbid: 'rg-1', reason: settled('already_downloading') })
			])
		});
		await renderWithQuery(DownloadQueue, {});

		await page.getByRole('button', { name: /^History/ }).click();
		const row = page.getByRole('article').filter({ hasText: 'Album waited' });
		await expect.element(row.getByLabelText('Status: Done')).toBeVisible();
		await expect
			.element(row.getByRole('link', { name: 'See the download' }))
			.toHaveAttribute('href', '#download-live');
		await expect
			.element(row.getByRole('button', { name: 'Retry download' }))
			.not.toBeInTheDocument();
	});

	it('settles Retry when it joins a download already running', async () => {
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([task('broke', { status: 'failed' })]),
			'POST /api/v3/downloads/tasks/{task_id}/retry': { success: true, task_id: 'elsewhere' }
		});
		onTestFinished(() => {
			queryClient.clear();
			toastStore.hide();
		});
		// The app's client: a retry refreshes the lists there before it is judged.
		await renderWithQuery(DownloadQueue, {}, { client: queryClient });

		await page.getByRole('button', { name: /^History/ }).click();
		const retry = page.getByRole('button', { name: 'Retry download' });
		await retry.click();

		await expect.poll(() => get(toastStore)?.message).toBe('Already downloading.');
		await expect.element(retry).toHaveTextContent(/^\s*Retry\s*$/);
		await expect.element(retry).toBeEnabled();
	});

	it('shows the failure box only where a source failed or found nothing', async () => {
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([
				task('upgrade', {
					status: 'cancelled',
					outcome_code: 'no_better_copy',
					reason: {
						code: 'no_better_copy',
						kind: 'settled',
						text: 'No better copy was found, so yours stays.',
						action: 'Nothing to do. To choose a copy yourself, use Pick a source.'
					}
				}),
				task('stalled', {
					status: 'failed',
					outcome_code: 'stalled',
					reason: {
						code: 'stalled',
						kind: 'source',
						text: 'The transfer stopped moving and timed out.',
						action: 'Nothing to do: DroppedNeedle retries later, or retry it now.'
					}
				}),
				task('none', {
					status: 'failed',
					outcome_code: 'no_source',
					reason: {
						code: 'no_source',
						kind: 'source',
						text: 'No download source had this release.',
						action:
							'DroppedNeedle retries later. You can also search by hand or pick another edition.'
					}
				}),
				task('unanswered', {
					status: 'failed',
					outcome_code: 'source_unanswered',
					reason: {
						code: 'source_unanswered',
						kind: 'source',
						text: "A download source didn't answer, so this release may still be out there.",
						action:
							'DroppedNeedle retries later. If it keeps happening, check your download sources in Settings.'
					}
				})
			])
		});
		await renderWithQuery(DownloadQueue, {});

		await page.getByRole('button', { name: /^History/ }).click();
		const row = (id: string) => page.getByRole('article').filter({ hasText: `Album ${id}` });

		await expect
			.element(row('upgrade').getByText('No better copy was found, so yours stays.'))
			.toBeVisible();
		await expect.element(row('upgrade').getByText('The source gave up')).not.toBeInTheDocument();
		await expect.element(row('stalled').getByText('The source gave up')).toBeVisible();
		await expect.element(row('none').getByText('Nothing found yet')).toBeVisible();
		await expect.element(row('unanswered').getByText('The source gave up')).toBeVisible();
		await expect.element(row('unanswered').getByText('Nothing found yet')).not.toBeInTheDocument();
	});

	it('shows the held box for a format the settings do not list', async () => {
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([
				task('unlisted', {
					status: 'failed',
					outcome_code: 'format_not_listed',
					reason: {
						code: 'format_not_listed',
						kind: 'hold',
						text: "The files are in a format or quality your download settings don't list.",
						action:
							'Import them from the held list if you want them. DroppedNeedle tries another source.'
					}
				})
			])
		});
		await renderWithQuery(DownloadQueue, {});

		await page.getByRole('button', { name: /^History/ }).click();
		const row = page.getByRole('article').filter({ hasText: 'Album unlisted' });
		await expect.element(row.getByText('Held: not in your quality settings')).toBeVisible();
		await expect
			.element(row.getByText('The files wait on the Held list for you to import or discard.'))
			.toBeVisible();
	});
});

describe('download client health on the Downloads queue', () => {
	it('shows an admin every blocking client issue with a Fix link', async () => {
		signInAs('admin');
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([task('live', { status: 'downloading' })], {
				client_issues: [
					{ client: 'deemix', kind: 'not_signed_in' },
					{ client: 'slskd', kind: 'unreachable' }
				],
				sources_paused: true
			}),
			'GET /api/v3/downloads/quarantine': { items: [], next_cursor: null, total: 0 }
		});
		await renderWithQuery(DownloadQueue, {});

		await expect
			.element(page.getByText("Deemix isn't signed in to Deezer. Sign in on Deemix's page."))
			.toBeVisible();
		await expect.element(page.getByText("slskd isn't answering.")).toBeVisible();
		const fixes = page.getByRole('link', { name: 'Fix' });
		await expect.element(fixes).toHaveLength(2);
		await expect
			.element(fixes.nth(0))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=sources#deemix'));
		await expect
			.element(fixes.nth(1))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=sources#slskd'));
		await expect
			.element(
				page.getByText("Downloads are paused - a download source needs your admin's attention.")
			)
			.not.toBeInTheDocument();
	});

	it('tells a plain user downloads are paused without naming a client or offering a fix', async () => {
		serve({ 'GET /api/v3/downloads/tasks': tasksPage([], { sources_paused: true }) });
		await renderWithQuery(DownloadQueue, {});

		await expect
			.element(
				page.getByText("Downloads are paused - a download source needs your admin's attention.")
			)
			.toBeVisible();
		await expect.element(page.getByText('Nothing on the turntable')).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Fix' })).not.toBeInTheDocument();
		await expect.element(page.getByText(/Deemix|slskd/)).not.toBeInTheDocument();
	});

	it('shows no pause note while a download source is healthy', async () => {
		serve({ 'GET /api/v3/downloads/tasks': tasksPage([], { sources_paused: false }) });
		await renderWithQuery(DownloadQueue, {});

		await expect.element(page.getByText('Nothing on the turntable')).toBeVisible();
		await expect.element(page.getByText(/Downloads are paused/)).not.toBeInTheDocument();
	});
});

describe('why a source was turned down', () => {
	const finding = 'the download holds no audio tracks';

	it('shows what the check found on the download', async () => {
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([
				task('empty', {
					status: 'failed',
					outcome_code: 'no_audio',
					reason: {
						code: 'no_audio',
						kind: 'source',
						text: 'The download contains no music files.',
						action: 'Nothing to do: DroppedNeedle tries another source.'
					},
					decision: {
						outcome: 'rejected',
						reason_code: 'no_audio',
						detail: finding,
						files_total: 1,
						files_imported: 0,
						files_held: 0,
						decided_at: 1
					}
				})
			])
		});
		await renderWithQuery(DownloadQueue, {});

		await page.getByRole('button', { name: /^History/ }).click();
		const row = page.getByRole('article').filter({ hasText: 'Album empty' });
		await expect.element(row.getByText(finding)).toBeVisible();
	});

	it('keeps a fault on our side to its sentence', async () => {
		const fault = 'database is locked';
		serve({
			'GET /api/v3/downloads/tasks': tasksPage([
				task('local', {
					status: 'failed',
					outcome_code: 'local_fault',
					reason: {
						code: 'local_fault',
						kind: 'library',
						text: 'Something on this server stopped the import.',
						action: 'Nothing to do: DroppedNeedle retries later.'
					},
					decision: {
						outcome: 'rejected',
						reason_code: 'local_fault',
						detail: fault,
						files_total: 1,
						files_imported: 0,
						files_held: 0,
						decided_at: 1
					}
				})
			])
		});
		await renderWithQuery(DownloadQueue, {});

		await page.getByRole('button', { name: /^History/ }).click();
		const row = page.getByRole('article').filter({ hasText: 'Album local' });
		await expect
			.element(row.getByText('Something on this server stopped the import.'))
			.toBeVisible();
		await expect.element(row.getByText(fault)).not.toBeInTheDocument();
	});

	it('shows what the check found on the blocklist', async () => {
		signInAs('admin');
		serve({
			'GET /api/v3/downloads/quarantine': ({ query }) =>
				query.get('cursor') === 'page-2'
					? {
							items: [
								{
									id: 2,
									source: 'plugin:qobuz-dl',
									album_title: 'Copper & Static',
									artist_name: 'Halcyon Press',
									release_group_mbid: 'rg-copper',
									release_name: null,
									username: null,
									folder: null,
									file_count: 1,
									reason_text: 'The download from this source failed.',
									detail: 'upstream stream link expired',
									quarantined_at: 1765497600
								}
							],
							next_cursor: null,
							total: 3
						}
					: {
							items: [
								{
									id: 1,
									source: 'soulseek',
									album_title: 'Glass Harbor',
									artist_name: 'Northbound Static',
									release_group_mbid: 'rg-glass',
									release_name: null,
									username: 'vinylhoarder92',
									folder: 'Glass Harbor (2024)',
									file_count: 13,
									reason_text: 'The download contains no music files.',
									detail: finding,
									quarantined_at: 1765584000
								}
							],
							next_cursor: 'page-2',
							total: 2
						}
		});
		await renderWithQuery(DownloadQueue, {});

		const header = page.getByRole('button', { name: /^Quarantine/ });
		await expect.element(header).toHaveTextContent('2');
		await header.click();

		const list = page.getByRole('list', { name: 'Quarantined sources' });
		await expect.element(list).toBeVisible();
		const firstRow = list.getByRole('listitem').first();
		await expect
			.element(firstRow.getByRole('link', { name: 'Glass Harbor' }))
			.toHaveAttribute('href', '/album/rg-glass');
		await expect.element(firstRow.getByText('Northbound Static')).toBeVisible();
		await expect.element(firstRow.getByText('Soulseek', { exact: true })).toBeVisible();
		await expect
			.element(firstRow.getByText(/vinylhoarder92 \/ Glass Harbor \(2024\)/))
			.toBeVisible();
		await expect.element(firstRow.getByText('13 files', { exact: true })).toBeVisible();
		await expect.element(firstRow.getByText('The download contains no music files.')).toBeVisible();
		await expect.element(firstRow.getByText('The download holds no audio tracks')).toBeVisible();

		// Screen-reader text keeps real spaces where aria-hidden dots sit, and
		// visible spacing around each dot stays even on both sides.
		const firstEl = firstRow.element();
		const spokenText = (el: Element | null) =>
			Array.from(el?.childNodes ?? [])
				.filter((node) => !(node instanceof Element && node.getAttribute('aria-hidden') === 'true'))
				.map((node) => node.textContent ?? '')
				.join('')
				.replace(/\s+/g, ' ')
				.trim();
		expect(spokenText(firstEl.querySelector('.q-title'))).toBe('Glass Harbor Northbound Static');
		expect(spokenText(firstEl.querySelector('.q-meta'))).toContain(
			'Soulseek vinylhoarder92 / Glass Harbor (2024) 13 files'
		);
		const titleLink = firstEl.querySelector('.q-album-link')!.getBoundingClientRect();
		const titleDot = firstEl.querySelector('.q-title .q-dot')!.getBoundingClientRect();
		const titleArtist = firstEl.querySelector('.q-artist')!.getBoundingClientRect();
		expect(
			Math.abs(titleDot.left - titleLink.right - (titleArtist.left - titleDot.right))
		).toBeLessThan(1.5);

		// Delete button carries an accessible name for its row in both states.
		const delBtn = firstRow.getByRole('button', { name: 'Delete & allow retry: Glass Harbor' });
		await expect.element(delBtn).toBeVisible();
		await delBtn.click();
		await expect
			.element(
				firstRow.getByRole('button', { name: 'Confirm - delete & allow retry: Glass Harbor' })
			)
			.toBeVisible();

		await page.getByRole('button', { name: 'Show more' }).click();
		await expect.element(header).toHaveTextContent('3');
		await expect.element(list.getByRole('listitem')).toHaveLength(2);
		await expect.element(page.getByRole('link', { name: 'Copper & Static' })).toBeVisible();
		await expect.element(page.getByText('qobuz-dl', { exact: true })).toBeVisible();
		await expect.element(page.getByText('plugin:qobuz-dl')).not.toBeInTheDocument();
		await expect.element(page.getByText('Upstream stream link expired')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Show more' })).not.toBeInTheDocument();
	});

	it('clears the whole blocklist after one confirm', async () => {
		signInAs('admin');
		let cleared = false;
		const api = serve({
			'GET /api/v3/downloads/quarantine': () => ({
				items: cleared
					? []
					: [
							{
								id: 1,
								source: 'soulseek',
								album_title: 'Drift',
								artist_name: 'Vela',
								release_group_mbid: 'rg-drift',
								release_name: null,
								username: 'peer',
								folder: 'Drift',
								file_count: 1,
								reason_text: 'The download failed.',
								detail: null,
								quarantined_at: 1765584000
							}
						],
				next_cursor: null,
				total: cleared ? 0 : 1
			}),
			'POST /api/v3/downloads/quarantine/clear': () => {
				cleared = true;
				return { cleared: 3 };
			}
		});
		onTestFinished(() => {
			queryClient.clear();
			toastStore.hide();
		});
		// The app's client: the clear refreshes the blocklist there.
		await renderWithQuery(DownloadQueue, {}, { client: queryClient });

		await expect.element(page.getByRole('button', { name: 'Clear all' })).not.toBeInTheDocument();
		await page.getByRole('button', { name: /^Quarantine/ }).click();
		await page.getByRole('button', { name: 'Clear all' }).click();
		expect(api.calls('POST /api/v3/downloads/quarantine/clear')).toHaveLength(0);
		await page.getByRole('dialog').getByRole('button', { name: 'Clear all' }).click();

		await expect.poll(() => api.calls('POST /api/v3/downloads/quarantine/clear').length).toBe(1);
		await expect.poll(() => get(toastStore)?.message).toBe('Quarantine cleared');
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: /^Quarantine/ })).not.toBeInTheDocument();
	});
});

describe("an admin seeing another user's album-version hold", () => {
	const RECORDING = '6d0b7a1e-0000-4000-8000-000000001081';

	it('asks for every held entry and offers Get it from the album', async () => {
		signInAs('admin');
		const albumOnly: HeldEntry = {
			...download,
			id: 3,
			recording_mbid: RECORDING,
			artist_name: 'Thylacine',
			album_title: 'Singles',
			files: [
				file(5, {
					reason: 'album_version_only',
					reason_text: 'Only the album version was found.',
					reason_action: 'Choose Get it from the album on the request.',
					recording_mbid: RECORDING,
					actions: ['get_from_album']
				})
			]
		};
		const api = serve({
			'GET /api/v3/downloads/tasks': tasksPage([
				task('task-1', {
					user_id: 'listener-2',
					download_type: 'track',
					recording_mbid: RECORDING,
					held_for_review: true
				})
			]),
			'GET /api/v3/held': ({ query }) => heldPage(query.get('all') === 'true' ? [albumOnly] : []),
			'POST /api/v3/requests/tracks/{musicbrainz_id}/from-album': {
				success: true,
				message: 'Getting it from the album'
			},
			'GET /api/v3/downloads/quarantine': { items: [], next_cursor: null, total: null }
		});
		onTestFinished(() => toastStore.hide());

		await renderWithQuery(DownloadQueue, {});

		await expect.element(page.getByRole('button', { name: 'Get it from the album' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: /^Discard/ })).toBeVisible();
		await expect.element(page.getByText("(another user's download)")).not.toBeInTheDocument();
		await expect.poll(() => api.calls('GET /api/v3/held').length).toBe(1);
		expect(api.calls('GET /api/v3/held')[0]?.query.get('all')).toBe('true');

		await page.getByRole('button', { name: 'Get it from the album' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/requests/tracks/{musicbrainz_id}/from-album').length)
			.toBe(1);
		const [fromAlbumCall] = api.calls('POST /api/v3/requests/tracks/{musicbrainz_id}/from-album');
		expect(fromAlbumCall?.params).toEqual({ musicbrainz_id: RECORDING });
	});
});

describe('long download queues', () => {
	it('loads later pages, deduplicates shifting ids, and recovers from a failed page load', async () => {
		const first = Array.from({ length: 100 }, (_, i) => task(`a-${i}`, { status: 'queued' }));
		// `a-99` repeats on page 2 as happens when a new task shifts the offset.
		const second = [task('a-99', { status: 'queued' }), task('b-0', { status: 'queued' })];
		let page2Attempts = 0;
		const api = serve({
			'GET /api/v3/downloads/tasks': ({ query }) => {
				const pageNumber = Number(query.get('page') ?? '1');
				if (pageNumber === 1) {
					return tasksPage(first, { total: 101, has_more: true });
				}
				page2Attempts += 1;
				if (page2Attempts === 1) {
					return apiError(500, 'INTERNAL', 'Temporary error');
				}
				return tasksPage(second, { page: 2, total: 101 });
			}
		});

		await renderWithQuery(DownloadQueue, {});

		await expect.element(page.getByText('100 cueing up', { exact: true })).toBeVisible();
		await expect.element(page.getByText('100 of 101 downloads loaded')).toBeVisible();

		// First attempt to load page 2 fails: keep page 1 visible and show inline alert.
		await page.getByRole('button', { name: 'Load more downloads' }).click();
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent("Couldn't load more downloads - try again.");
		await expect.element(page.getByText('100 cueing up', { exact: true })).toBeVisible();

		// Retry succeeds with an overlapping ID and clears the button when has_more is false.
		await page.getByRole('button', { name: 'Load more downloads' }).click();
		await expect.element(page.getByText('101 cueing up', { exact: true })).toBeVisible();
		await expect.element(page.getByRole('alert')).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Load more downloads' }))
			.not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/downloads/tasks').map((call) => call.query.get('page'))).toEqual([
			'1',
			'2',
			'2'
		]);
	});

	it('hides Load more downloads on an exact-page queue when has_more is false', async () => {
		const exactPage = Array.from({ length: 100 }, (_, i) => task(`e-${i}`, { status: 'queued' }));
		serve({ 'GET /api/v3/downloads/tasks': tasksPage(exactPage) });

		await renderWithQuery(DownloadQueue, {});

		await expect.element(page.getByText('100 cueing up', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Load more downloads' }))
			.not.toBeInTheDocument();
	});

	it('paginates held entries with total count and Load more held files', async () => {
		const page2Entry: HeldEntry = {
			...upload,
			id: 99,
			artist_name: 'Kiasmos',
			album_title: 'Swept'
		};
		const api = serve({
			'GET /api/v3/held': ({ query }) =>
				query.get('cursor') === 'held-p2'
					? { items: [page2Entry], next_cursor: null, total: 2 }
					: { items: [download], next_cursor: 'held-p2', total: 2 }
		});

		await renderWithQuery(DownloadQueue, {});

		await expect.element(page.getByText('2 to decide', { exact: true })).toBeVisible();
		await expect.element(page.getByText('1 of 2 loaded')).toBeVisible();
		await expect.element(page.getByText('Drift')).toBeVisible();
		await expect.element(page.getByText('Swept')).not.toBeInTheDocument();

		await page.getByRole('button', { name: 'Load more held files' }).click();

		await expect.element(page.getByText('Swept')).toBeVisible();
		await expect.element(page.getByText('1 of 2 loaded')).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Load more held files' }))
			.not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/held').map((call) => call.query.get('cursor'))).toEqual([
			null,
			'held-p2'
		]);
	});
});

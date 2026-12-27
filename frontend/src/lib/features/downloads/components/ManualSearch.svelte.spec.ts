import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import ManualSearch from './ManualSearch.svelte';

type Job = RouteData<'GET /api/v3/downloads/search/{job_id}'>;
type Candidate = Job['candidates'][number];

function candidate(index: number, over: Partial<Candidate> = {}): Candidate {
	return {
		candidate_index: index,
		source: 'soulseek',
		title: 'Dummy (1994)',
		tier: 'recommended',
		note: { code: 'complete', text: 'Holds all 11 tracks of this edition.' },
		refusal: [],
		username: 'collector',
		files: [],
		file_count: 11,
		size_bytes: 320_000_000,
		tracks_matched: 11,
		length_misses: 0,
		tracks_total: 11,
		format: 'FLAC 16-bit',
		has_free_slot: true,
		queue_length: 0,
		upload_speed: 1_000_000,
		indexer: null,
		posted_at: null,
		grabs: null,
		score: null,
		...over
	};
}

const job: Job = {
	job_id: 'job-1',
	status: 'completed',
	artist_name: 'Portishead',
	album_title: 'Dummy',
	year: 1994,
	release_group_mbid: 'rg-1',
	release_mbid: 'rel-1',
	edition_pinned: false,
	tracks_total: 11,
	candidate_count: 2,
	candidates: [
		candidate(0, { score: 0.87 }),
		candidate(1, {
			title: 'Dummy [MP3]',
			username: 'mp3peer',
			tier: 'refused',
			refusal: ['quality_outside_range'],
			format: 'MP3 320'
		})
	],
	reason: null,
	task_id: null
};

beforeEach(() => {
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'User',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'user',
			username_display: 'User'
		})
	);
});

describe('picking a source by hand', () => {
	it("shows a candidate's score and format, and asks before an outside pick", async () => {
		const api = fakeApi({
			'GET /api/v3/downloads/search/{job_id}': job,
			'GET /api/v3/plugins/sources': { sources: [] },
			'POST /api/v3/downloads/search/{job_id}/pick': { task_id: 'task-1' }
		});
		await renderWithQuery(ManualSearch, { jobId: 'job-1' });

		const scored = page.getByRole('article').filter({ hasText: 'collector' });
		await expect.element(scored.getByText('score 87%')).toBeVisible();
		await expect.element(scored.getByText('FLAC 16-bit', { exact: true })).toBeVisible();

		const refused = page.getByRole('article').filter({ hasText: 'mp3peer' });
		await expect.element(refused.getByText('Not in your quality settings')).toBeVisible();

		await refused.getByRole('button', { name: /^Pick Dummy \[MP3\]/ }).click();
		const dialog = page.getByRole('dialog');
		await expect
			.element(dialog.getByText('Not in your quality settings. Download it anyway?'))
			.toBeVisible();
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		expect(api.calls('POST /api/v3/downloads/search/{job_id}/pick')).toHaveLength(0);

		await refused.getByRole('button', { name: /^Pick Dummy \[MP3\]/ }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Download anyway' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/downloads/search/{job_id}/pick').map((c) => c.body))
			.toEqual([{ candidate_index: 1, confirm_policy_break: true }]);
	});

	it('shows unpinned any-edition summary and renders minor_length_drift in muted text', async () => {
		fakeApi({
			'GET /api/v3/downloads/search/{job_id}': {
				...job,
				edition_pinned: false,
				candidates: [
					candidate(0, {
						tier: 'recommended',
						note: {
							code: 'minor_length_drift',
							text: 'Holds all 11 tracks; 1 track length differs slightly.'
						}
					})
				]
			},
			'GET /api/v3/plugins/sources': { sources: [] }
		});
		await renderWithQuery(ManualSearch, { jobId: 'job-1' });

		await expect
			.element(
				page.getByText(
					'1 candidate · Best match (any edition). Picking is safe: every file is checked before it reaches your library.'
				)
			)
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Search any edition' }))
			.not.toBeInTheDocument();

		const note = page.getByTestId('candidate-note');
		await expect
			.element(note)
			.toHaveTextContent('Holds all 11 tracks; 1 track length differs slightly.');
		await expect.element(note).toHaveClass(/text-muted/);
		await expect.element(note).not.toHaveClass(/text-success/);
		await expect.element(note).not.toHaveClass(/text-warning/);
	});

	it('shows pinned summary with track count and Search any edition action', async () => {
		const onSearchAnyEdition = vi.fn();
		fakeApi({
			'GET /api/v3/downloads/search/{job_id}': {
				...job,
				edition_pinned: true,
				tracks_total: 11
			},
			'GET /api/v3/plugins/sources': { sources: [] }
		});
		await renderWithQuery(ManualSearch, { jobId: 'job-1', onSearchAnyEdition });

		await expect.element(page.getByText('2 candidates · Pinned edition · 11 tracks')).toBeVisible();
		const broaden = page.getByRole('button', { name: 'Search any edition' });
		await expect.element(broaden).toBeVisible();
		await broaden.click();
		expect(onSearchAnyEdition).toHaveBeenCalledTimes(1);
	});

	it('keeps None of these available when a search fails because a source did not answer', async () => {
		const api = fakeApi({
			'GET /api/v3/downloads/search/{job_id}': {
				...job,
				status: 'failed',
				candidate_count: 0,
				candidates: [],
				reason: {
					code: 'sources_failed',
					text: 'No copy found, and not every download source answered.',
					action: 'Check that your download clients and indexers are running, then search again.'
				}
			},
			'GET /api/v3/plugins/sources': { sources: [] },
			'POST /api/v3/downloads/search/{job_id}/dismiss': { success: true, state: 'watching' }
		});
		await renderWithQuery(ManualSearch, { jobId: 'job-1' });

		await expect
			.element(page.getByText('No copy found, and not every download source answered.'))
			.toBeVisible();
		const keepWatching = page.getByRole('button', { name: 'None of these - keep watching' });
		await expect.element(keepWatching).toBeVisible();
		await keepWatching.click();
		await expect
			.poll(() => api.calls('POST /api/v3/downloads/search/{job_id}/dismiss').length)
			.toBe(1);
	});

	it('hides None of these when a search failed because it was interrupted', async () => {
		fakeApi({
			'GET /api/v3/downloads/search/{job_id}': {
				...job,
				status: 'failed',
				candidate_count: 0,
				candidates: [],
				reason: {
					code: 'interrupted',
					text: 'The search stopped before it could finish.',
					action: 'Start a new search.'
				}
			},
			'GET /api/v3/plugins/sources': { sources: [] }
		});
		await renderWithQuery(ManualSearch, { jobId: 'job-1' });

		await expect
			.element(page.getByText('The search stopped before it could finish.'))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'None of these - keep watching' }))
			.not.toBeInTheDocument();
	});

	it('gives only the top recommended candidate the primary Pick fill and avoids duplicating Usenet indexer', async () => {
		fakeApi({
			'GET /api/v3/downloads/search/{job_id}': {
				...job,
				candidate_count: 2,
				candidates: [
					candidate(0, {
						source: 'usenet',
						title: 'Dummy [FLAC 24]',
						username: null,
						indexer: 'NZBgeek',
						grabs: 42,
						format: 'FLAC 24-bit',
						tier: 'recommended'
					}),
					candidate(1, {
						source: 'soulseek',
						title: 'Dummy [FLAC 16]',
						username: 'secondpeer',
						format: 'FLAC 16-bit',
						tier: 'recommended'
					})
				]
			},
			'GET /api/v3/plugins/sources': { sources: [] }
		});
		await renderWithQuery(ManualSearch, { jobId: 'job-1' });

		const firstPick = page.getByRole('button', { name: 'Pick Dummy [FLAC 24] from NZBgeek' });
		const secondPick = page.getByRole('button', { name: 'Pick Dummy [FLAC 16] from secondpeer' });
		await expect.element(firstPick).toHaveClass(/dn-btn-action/);
		await expect.element(secondPick).toHaveClass(/dn-btn-outline/);
		await expect.element(secondPick).not.toHaveClass(/dn-btn-action/);

		// NZBgeek appears once (as the candidate subtitle), never duplicated in the metadata line.
		const usenetRow = page.getByRole('article').filter({ hasText: 'Dummy [FLAC 24]' });
		expect((usenetRow.element().textContent ?? '').match(/NZBgeek/g)?.length).toBe(1);
	});
});

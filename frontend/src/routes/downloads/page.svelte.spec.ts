import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { testGoto, testPage } from '$lib/test/page.svelte';
import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';

import Downloads from './+page.svelte';

function file(id: number): HeldFile {
	return {
		id,
		original_name: `Tidewater/${id}.flac`,
		display_name: `Tidewater/${id}.flac`,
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
		source: 'upload',
		source_task_id: null,
		created_at: 1,
		actions: ['import']
	};
}

const held: HeldEntry = {
	id: 1,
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
	created_at: 1,
	expires_at: null,
	bulk_importable: true,
	files: [file(1), file(2)]
};

const noClientStatus = {
	download_client: false,
	jellyfin: false,
	lastfm: false,
	library: true,
	listenbrainz: false,
	localfiles: false,
	navidrome: false,
	plex: false,
	sound_analysis: false,
	speakers: false,
	youtube: false,
	youtube_api: false
};

beforeEach(() => {
	localStorage.clear();
	testPage.url = new URL('http://localhost/downloads');
	testGoto.mockClear();
	authStore.setUser(
		toAuthUser({
			id: 'curator-1',
			display_name: 'Curator',
			role: 'trusted',
			email: null,
			avatar_url: null,
			username: 'curator',
			username_display: 'Curator'
		})
	);
});

describe('the Downloads page with no download source on', () => {
	it('still lists the files kept for a decision', async () => {
		fakeApi({
			'GET /api/v3/home/integration-status': {
				download_client: false,
				jellyfin: false,
				lastfm: false,
				library: true,
				listenbrainz: false,
				localfiles: false,
				navidrome: false,
				plex: false,
				sound_analysis: false,
				speakers: false,
				youtube: false,
				youtube_api: false
			},
			'GET /api/v3/held': { items: [held], next_cursor: null, total: 1 }
		});
		// The source switch is read through the app's own query client.
		await renderWithQuery(Downloads, {}, { client: queryClient });

		await expect
			.element(page.getByRole('heading', { name: 'Download client not configured' }))
			.toBeVisible();
		const card = page.getByRole('article').filter({ hasText: 'Tidewater' });
		await expect.element(card.getByRole('button', { name: 'Import all' })).toBeVisible();
	});

	it('syncs the active tab with ?tab=import and updates the URL on switch', async () => {
		testPage.url = new URL('http://localhost/downloads?tab=import');
		fakeApi({
			'GET /api/v3/home/integration-status': noClientStatus,
			'GET /api/v3/held': { items: [], next_cursor: null, total: 0 },
			'GET /api/v3/import/jobs': { jobs: [] }
		});
		await renderWithQuery(Downloads, {}, { client: queryClient });

		await expect
			.element(page.getByRole('tab', { name: 'Import' }))
			.toHaveAttribute('aria-selected', 'true');
		await page.getByRole('tab', { name: 'Queue' }).click();
		expect(testGoto).toHaveBeenCalledWith(
			expect.objectContaining({ search: '' }),
			expect.objectContaining({ replaceState: true, keepFocus: true })
		);
	});

	it('filters the no-client held list to ?held=<id>, preserves other params, and keeps the anchor while loading', async () => {
		testPage.url = new URL('http://localhost/downloads?held=1&from=wanted');
		const pending = deferred<RouteData<'GET /api/v3/held'>>();
		let unfilteredCalls = 0;
		const api = fakeApi({
			'GET /api/v3/home/integration-status': noClientStatus,
			'GET /api/v3/held': ({ query }) => {
				if (query.get('entry_id') === '1') {
					return { items: [held], next_cursor: null, total: 1 };
				}
				unfilteredCalls += 1;
				return pending.promise;
			}
		});
		await renderWithQuery(Downloads, {}, { client: queryClient });

		await expect.element(page.getByText('Showing one held copy')).toBeVisible();
		const card = page.getByRole('article').filter({ hasText: 'Tidewater' });
		await expect.element(card.getByRole('button', { name: 'Import all' })).toBeVisible();
		expect(document.getElementById('queue-to-decide')).not.toBeNull();
		await expect.poll(() => api.calls('GET /api/v3/held').at(-1)?.query.get('entry_id')).toBe('1');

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
		await expect
			.element(page.getByText(/That held copy is no longer waiting/))
			.not.toBeInTheDocument();

		pending.resolve({ items: [held], next_cursor: null, total: 1 });
		await expect.element(card.getByRole('button', { name: 'Import all' })).toBeVisible();
		await expect.element(page.getByText('Showing one held copy')).not.toBeInTheDocument();
	});

	it('keeps the no-client held anchor and offers Show all when ?held is already resolved', async () => {
		testPage.url = new URL('http://localhost/downloads?held=42&from=wanted');
		const api = fakeApi({
			'GET /api/v3/home/integration-status': noClientStatus,
			'GET /api/v3/held': { items: [], next_cursor: null, total: 0 }
		});
		await renderWithQuery(Downloads, {}, { client: queryClient });

		await expect
			.element(page.getByText(/That held copy is no longer waiting for review/))
			.toBeVisible();
		expect(document.getElementById('queue-to-decide')).not.toBeNull();
		await page.getByRole('button', { name: 'Show all held files' }).click();
		await expect.poll(() => testGoto.mock.calls.length).toBe(1);
		const target = testGoto.mock.calls[0]?.[0] as URL;
		expect(target.searchParams.get('held')).toBeNull();
		expect(target.searchParams.get('from')).toBe('wanted');
		await expect.poll(() => api.calls('GET /api/v3/held').at(-1)?.query.get('entry_id')).toBeNull();
		await expect
			.element(page.getByText(/That held copy is no longer waiting/))
			.not.toBeInTheDocument();
	});

	it('shows a filtered held read error and retries in the no-client fallback', async () => {
		testPage.url = new URL('http://localhost/downloads?held=1');
		let attempts = 0;
		fakeApi({
			'GET /api/v3/home/integration-status': noClientStatus,
			'GET /api/v3/held': () => {
				attempts += 1;
				return attempts === 1
					? apiError(500, 'INTERNAL', 'boom')
					: { items: [held], next_cursor: null, total: 1 };
			}
		});
		await renderWithQuery(Downloads, {}, { client: queryClient });

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent("Couldn't load the held files.");
		await page.getByRole('button', { name: 'Retry' }).click();
		await expect.poll(() => attempts).toBe(2);
		await expect.element(page.getByRole('article').filter({ hasText: 'Tidewater' })).toBeVisible();
	});
});

function deferred<T>() {
	let resolve!: (value: T) => void;
	const promise = new Promise<T>((done) => (resolve = done));
	return { promise, resolve };
}

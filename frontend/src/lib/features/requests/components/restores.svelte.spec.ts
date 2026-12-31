import type { ComponentProps } from 'svelte';
import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';

import type { RequestItem } from '$lib/features/requests/queries/types';
import type {
	WantedRetryingItem,
	WantedWatchItem
} from '$lib/features/requests/queries/wanted.svelte';
import { fakeApi, type FakeRoutes } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

import ApprovalsTab from './ApprovalsTab.svelte';
import HistoryTab from './HistoryTab.svelte';
import WantedTab from './WantedTab.svelte';

// The lazy loader would fetch the cover, and a failed fetch removes the image.
// With it off, the cover keeps the URL it would fetch in data-src.
vi.mock('$lib/media/lazyImage', async (importOriginal) => ({
	...(await importOriginal<Record<string, unknown>>()),
	lazyImage: () => ({ destroy() {} })
}));

const now = Math.floor(Date.now() / 1000);

const watch: WantedWatchItem = {
	musicbrainz_id: 'rg-blue-lines',
	album_title: 'Blue Lines',
	artist_name: 'Massive Attack',
	kind: 'missing',
	state: 'watching',
	check_count: 2,
	created_at: now - 86400,
	next_check_at: now + 3600,
	new_candidate_count: 0,
	year: 1991
};

const retrying: WantedRetryingItem = {
	musicbrainz_id: 'rg-collected',
	album_title: 'Collected',
	artist_name: 'Massive Attack',
	max_attempts: 5,
	retry_count: 2,
	next_retry_at: now + 1800,
	waiting_on_held: false
};

const trackApproval: RequestItem = {
	musicbrainz_id: 'recording-angel',
	request_kind: 'track',
	track_title: 'Angel',
	track_release_group_mbid: 'ca09fb65-7ef7-46ea-ac4c-c6b775f612dd',
	album_title: 'Mezzanine',
	artist_name: 'Massive Attack',
	origin: 'user',
	requested_at: now - 3600,
	requester_count: 0,
	status: 'awaiting_approval'
};

const emptyHistory: FakeRoutes = {
	'GET /api/v3/requests/history': { items: [], total: 0, page: 1, page_size: 20, total_pages: 1 },
	'GET /api/v3/requests/wanted': { count: 0, items: [], retrying: [] }
};

describe('requests restores', () => {
	it('shows whose watch each wanted card is to an admin', async () => {
		signInAs('admin');
		fakeApi({
			'GET /api/v3/requests/wanted': {
				count: 1,
				items: [{ ...watch, user_id: 'user-2', user_name: 'Alice' }],
				retrying: [{ ...retrying, user_id: 'user-2', user_name: 'Alice' }]
			}
		});
		await renderWithQuery(WantedTab, { active: true });

		await expect.element(page.getByText('watched for Alice')).toBeInTheDocument();
		await expect.element(page.getByText('requested by Alice')).toBeInTheDocument();
	});

	it('sends the owner to the held copy from a waiting retry, not a next try', async () => {
		signInAs('user');
		fakeApi({
			'GET /api/v3/requests/wanted': {
				count: 0,
				items: [],
				retrying: [
					{ ...retrying, next_retry_at: undefined, waiting_on_held: true, held_entry_id: 42 }
				]
			}
		});
		await renderWithQuery(WantedTab, { active: true });

		await expect.element(page.getByText('Held copy waiting')).toBeVisible();
		const review = page.getByRole('link', { name: 'Review held copy' });
		await expect.element(review).toHaveAttribute('href', '/downloads?held=42#queue-to-decide');
		await expect.element(page.getByText('retry 3 of 5')).toBeVisible();
		await expect.element(page.getByText('paused until held copy is reviewed')).toBeVisible();
		await expect.element(page.getByText(/next try/)).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Manage in Downloads' }))
			.not.toBeInTheDocument();
	});

	it("tells a co-requester the owner's held copy waits without a link", async () => {
		signInAs('user');
		fakeApi({
			'GET /api/v3/requests/wanted': {
				count: 0,
				items: [],
				retrying: [{ ...retrying, next_retry_at: undefined, waiting_on_held: true }]
			}
		});
		await renderWithQuery(WantedTab, { active: true });

		await expect.element(page.getByText('Held copy waiting')).toBeVisible();
		await expect.element(page.getByText("waiting on requester's held copy")).toBeVisible();
		await expect.element(page.getByText('retry 3 of 5')).toBeVisible();
		await expect.element(page.getByText(/next try/)).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Review held copy' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Manage in Downloads' }))
			.toHaveAttribute('href', '/downloads');
	});

	it('keeps a scheduled retry showing Still hunting and its next try', async () => {
		signInAs('user');
		fakeApi({
			'GET /api/v3/requests/wanted': { count: 0, items: [], retrying: [retrying] }
		});
		await renderWithQuery(WantedTab, { active: true });

		await expect.element(page.getByText('Still hunting')).toBeVisible();
		await expect.element(page.getByText(/next try/)).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Manage in Downloads' }))
			.toHaveAttribute('href', '/downloads');
		await expect.element(page.getByText('Held copy waiting')).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Review held copy' }))
			.not.toBeInTheDocument();
	});

	it('lets a user stop their own watch', async () => {
		signInAs('user');
		fakeApi({
			'GET /api/v3/requests/wanted': { count: 1, items: [watch], retrying: [] }
		});
		await renderWithQuery(WantedTab, { active: true });

		await expect.element(page.getByRole('button', { name: 'Stop' })).toBeInTheDocument();
	});

	it('shows the album cover on a track approval', async () => {
		signInAs('admin');
		fakeApi({
			'GET /api/v3/requests/approvals': { count: 1, items: [trackApproval] },
			'GET /api/v3/requests/approvals/batches': { cards: [], library_adds: [] }
		});
		await renderWithQuery(ApprovalsTab, { active: true });

		await expect
			.element(page.getByRole('img', { name: 'Mezzanine' }))
			.toHaveAttribute('data-src', expect.stringContaining('ca09fb65-7ef7-46ea-ac4c-c6b775f612dd'));
	});

	it('lets an admin list the requests that can be reimported', async () => {
		signInAs('admin');
		const api = fakeApi(emptyHistory);
		await renderWithQuery(HistoryTab, { active: true });

		await userEvent.selectOptions(
			page.getByRole('combobox', { name: 'Filter by status' }),
			'reimportable'
		);
		await expect
			.poll(() => api.calls('GET /api/v3/requests/history').at(-1)?.query.get('status'))
			.toBe('reimportable');
	});

	it('combines the admin requester and status filters, each change back on page 1', async () => {
		signInAs('admin');
		const api = fakeApi({
			...emptyHistory,
			'GET /api/v3/requests/history': {
				items: [],
				total: 40,
				page: 1,
				page_size: 20,
				total_pages: 2
			}
		});
		const view = await renderWithQuery<ComponentProps<typeof HistoryTab>>(HistoryTab, {
			active: true
		});
		const lastQuery = () => {
			const query = api.calls('GET /api/v3/requests/history').at(-1)?.query;
			return [query?.get('requester'), query?.get('status'), query?.get('page')];
		};

		await userEvent.selectOptions(
			page.getByRole('combobox', { name: 'Filter by status' }),
			'failed'
		);
		await page.getByRole('button', { name: 'Next page' }).click();
		await expect.poll(lastQuery).toEqual([null, 'failed', '2']);
		await userEvent.selectOptions(
			page.getByRole('combobox', { name: 'Filter by requester' }),
			'others'
		);
		await expect.poll(lastQuery).toEqual(['others', 'failed', '1']);

		// the Active tab shares the requester, so a change made there starts over too
		await page.getByRole('button', { name: 'Next page' }).click();
		await expect.poll(lastQuery).toEqual(['others', 'failed', '2']);
		await view.rerender({ requester: 'mine' });
		await expect.poll(lastQuery).toEqual(['mine', 'failed', '1']);
	});

	it('offers the reimport filter to admins only', async () => {
		signInAs('user');
		fakeApi(emptyHistory);
		await renderWithQuery(HistoryTab, { active: true });

		await expect
			.element(page.getByRole('combobox', { name: 'Filter by status' }))
			.toBeInTheDocument();
		await expect
			.element(page.getByRole('option', { name: 'Can reimport' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('combobox', { name: 'Filter by requester' }))
			.not.toBeInTheDocument();
	});
});

import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

const invalidated = vi.hoisted(() => vi.fn());
vi.mock('$lib/queries/QueryClient', async (importOriginal) => {
	const actual = await importOriginal<typeof import('$lib/queries/QueryClient')>();
	return {
		...actual,
		invalidateQueriesWithPersister: (...args: unknown[]) => {
			invalidated(...args);
			return actual.invalidateQueriesWithPersister(
				...(args as Parameters<typeof actual.invalidateQueriesWithPersister>)
			);
		}
	};
});

import ApprovalBatchCard from './ApprovalBatchCard.svelte';

type Card = RouteData<'GET /api/v3/requests/approvals/batches'>['cards'][number];

const album = (n: number, title: string): Card['items'][number] => ({
	musicbrainz_id: `a0000000-0000-4000-8000-00000000000${n}`,
	release_group_mbid: `a0000000-0000-4000-8000-00000000000${n}`,
	title,
	album_title: null,
	artist_name: 'Willow Fen',
	cover_url: `/api/v3/covers/release-group/a0000000-0000-4000-8000-00000000000${n}?size=250`,
	song_count: n
});

const CARD: Card = {
	id: '5c2a1b7e-0000-4000-8000-000000000001',
	source: 'playlist',
	request_kind: 'album',
	name: 'Road Trip',
	requester_name: 'Sam',
	created_at: '2026-11-23T10:00:00Z',
	waiting: 3,
	items: [album(1, 'Harbour Lights'), album(2, 'Copper Sky'), album(3, 'Deep Water')]
};

beforeEach(() => {
	localStorage.clear();
	invalidated.mockClear();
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

describe('an approval card', () => {
	it('approves only the ticked albums, saying the rest are rejected', async () => {
		const api = fakeApi({
			'POST /api/v3/requests/approvals/batches/{batch_id}/decide': {
				approved: 2,
				rejected: 1,
				skipped: 0
			}
		});
		await renderWithQuery(ApprovalBatchCard, { card: CARD });

		await expect.element(page.getByRole('button', { name: 'Approve all 3' })).toBeVisible();
		await page.getByRole('button', { name: 'Show the 3 albums' }).click();
		await expect.element(page.getByText('3 of 3 ticked')).toBeVisible();

		await page.getByRole('checkbox', { name: 'Approve Copper Sky' }).click();
		await expect.element(page.getByText('2 of 3 ticked')).toBeVisible();
		await expect.element(page.getByText('The 1 unticked is rejected.')).toBeVisible();
		await page.getByRole('button', { name: 'Approve 2' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/requests/approvals/batches/{batch_id}/decide').length)
			.toBe(1);
		const [call] = api.calls('POST /api/v3/requests/approvals/batches/{batch_id}/decide');
		expect(call?.params).toEqual({ batch_id: CARD.id });
		expect(call?.body).toEqual({
			approve: [CARD.items[0].musicbrainz_id, CARD.items[2].musicbrainz_id]
		});
	});

	it('rejects every album with Reject all', async () => {
		const api = fakeApi({
			'POST /api/v3/requests/approvals/batches/{batch_id}/decide': {
				approved: 0,
				rejected: 3,
				skipped: 0
			}
		});
		await renderWithQuery(ApprovalBatchCard, { card: CARD });

		await page.getByRole('button', { name: 'Reject all' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/requests/approvals/batches/{batch_id}/decide').length)
			.toBe(1);
		const [call] = api.calls('POST /api/v3/requests/approvals/batches/{batch_id}/decide');
		expect(call?.body).toEqual({ approve: [] });
	});

	it('labels an import approval card as Import', async () => {
		fakeApi({});
		await renderWithQuery(ApprovalBatchCard, {
			card: { ...CARD, source: 'import', name: 'Spotify Saved Albums' }
		});
		await expect.element(page.getByText('Import', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Spotify Saved Albums')).toBeVisible();
	});

	it("decides a person's asks from the server by local album id, unticked ones declined", async () => {
		const api = fakeApi({
			'POST /api/v3/requests/approvals/library-adds/{user_id}/decide': {
				approved: 1,
				rejected: 1,
				skipped: 0
			}
		});
		const ask = (id: string, title: string) => ({
			album_id: id,
			title,
			artist_name: 'Willow Fen',
			cover_url: `/api/v3/covers/album/${id}?size=250`,
			asked_at: '2026-12-16T10:00:00Z'
		});
		await renderWithQuery(ApprovalBatchCard, {
			card: {
				id: 'adds:user-7',
				user_id: 'user-7',
				requester_name: 'Mo',
				created_at: '2026-12-16T10:00:00Z',
				waiting: 2,
				items: [ask('album-1', 'Winter Psalms'), ask('album-2', 'Salt and Static')]
			}
		});

		await expect.element(page.getByText('Add from the server')).toBeVisible();
		await expect.element(page.getByText('Asked by Mo')).toBeVisible();
		await page.getByRole('button', { name: 'Show the 2 albums' }).click();
		await page.getByRole('checkbox', { name: 'Approve Salt and Static' }).click();
		await page.getByRole('button', { name: 'Approve 1' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/requests/approvals/library-adds/{user_id}/decide').length)
			.toBe(1);
		const [call] = api.calls('POST /api/v3/requests/approvals/library-adds/{user_id}/decide');
		expect(call?.params).toEqual({ user_id: 'user-7' });
		expect(call?.body).toEqual({ approve_ids: ['album-1'], reject_ids: ['album-2'] });
	});

	it('renders grouped playlist song cards with album covers and approves only ticked songs', async () => {
		const api = fakeApi({
			'POST /api/v3/requests/approvals/batches/{batch_id}/decide': {
				approved: 1,
				rejected: 1,
				skipped: 0
			}
		});
		const rg = 'b0000000-0000-4000-8000-000000000001';
		const rec1 = 'c0000000-0000-4000-8000-000000000001';
		const rec2 = 'c0000000-0000-4000-8000-000000000002';
		const trackCard: Card = {
			id: '5c2a1b7e-0000-4000-8000-000000000099',
			source: 'playlist',
			request_kind: 'track',
			name: 'Late Night Drives',
			requester_name: 'Alex',
			created_at: '2026-12-22T10:00:00Z',
			waiting: 2,
			items: [
				{
					musicbrainz_id: rec1,
					release_group_mbid: rg,
					title: 'Everything In Its Right Place',
					album_title: 'Kid A',
					artist_name: 'Radiohead',
					cover_url: `/api/v3/covers/release-group/${rg}?size=250`,
					song_count: null
				},
				{
					musicbrainz_id: rec2,
					release_group_mbid: rg,
					title: 'The National Anthem',
					album_title: 'Kid A',
					artist_name: 'Radiohead',
					cover_url: `/api/v3/covers/release-group/${rg}?size=250`,
					song_count: null
				}
			]
		};
		await renderWithQuery(ApprovalBatchCard, { card: trackCard });

		await expect.element(page.getByText('2 songs', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Show the 2 songs' }).click();
		await expect.element(page.getByText('Radiohead - Kid A').first()).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Hide the songs' })).toBeVisible();

		// Cover images must use the album release_group_mbid, never recording MBIDs.
		await expect
			.poll(() => {
				const imgs = [...document.querySelectorAll('img')];
				return (
					imgs.length > 0 &&
					imgs.every((img) => {
						const src = img.dataset.src || img.getAttribute('src') || '';
						return (
							src.includes(`/api/v3/covers/release-group/${rg}`) &&
							!src.includes(rec1) &&
							!src.includes(rec2)
						);
					})
				);
			})
			.toBe(true);

		await page.getByRole('checkbox', { name: 'Approve The National Anthem' }).click();
		await page.getByRole('button', { name: 'Approve 1' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/requests/approvals/batches/{batch_id}/decide').length)
			.toBe(1);
		const [call] = api.calls('POST /api/v3/requests/approvals/batches/{batch_id}/decide');
		expect(call?.params).toEqual({ batch_id: trackCard.id });
		expect(call?.body).toEqual({ approve: [rec1] });

		// Album-status invalidations must receive deduplicated release_group_mbid once, never recording MBIDs.
		await expect.poll(() => invalidated.mock.calls.length).toBeGreaterThan(0);
		const serializedKeys = invalidated.mock.calls.map(([filter]) => JSON.stringify(filter));
		const rgStatusHits = serializedKeys.filter((k) => k.includes(rg));
		expect(rgStatusHits).toHaveLength(1);
		expect(serializedKeys.some((k) => k.includes(rec1) || k.includes(rec2))).toBe(false);
	});

	it('uses singular Show/Hide the song when a track card has 1 waiting song', async () => {
		fakeApi({});
		const rg = 'b0000000-0000-4000-8000-000000000002';
		await renderWithQuery(ApprovalBatchCard, {
			card: {
				id: '5c2a1b7e-0000-4000-8000-000000000098',
				source: 'playlist',
				request_kind: 'track',
				name: 'Solo Pick',
				requester_name: 'Alex',
				created_at: '2026-12-22T10:00:00Z',
				waiting: 1,
				items: [
					{
						musicbrainz_id: 'c0000000-0000-4000-8000-000000000011',
						release_group_mbid: rg,
						title: 'Teardrop',
						album_title: 'Mezzanine',
						artist_name: 'Massive Attack',
						cover_url: `/api/v3/covers/release-group/${rg}?size=250`,
						song_count: null
					}
				]
			}
		});

		await expect.element(page.getByText('1 song', { exact: true })).toBeVisible();
		const toggle = page.getByRole('button', { name: 'Show the song' });
		await expect.element(toggle).toBeVisible();
		await toggle.click();
		await expect.element(page.getByRole('button', { name: 'Hide the song' })).toBeVisible();
	});
});

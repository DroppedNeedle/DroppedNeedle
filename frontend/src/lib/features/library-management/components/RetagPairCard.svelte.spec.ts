import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type { RetagPair } from '$lib/features/library-management/queries/LibraryRetagPairQueries.svelte';

const h = vi.hoisted(() => ({ goto: vi.fn() }));
vi.mock('$app/navigation', () => ({ goto: h.goto }));

import RetagPairCard from './RetagPairCard.svelte';

function side(
	id: string,
	title: string,
	edition: Partial<NonNullable<RetagPair['old_album']['edition']>> | null
) {
	return {
		id,
		title,
		album_artist_name: 'Artist',
		track_count: id === 'old' ? 12 : 11,
		identity_token: id === 'old' ? '3:a' : '7:b',
		edition: edition
			? {
					chosen: true,
					custom: false,
					release_group_mbid: `rg-${id}`,
					release_mbid: `rel-${id}`,
					...edition
				}
			: null
	};
}

function pair(overrides: Partial<RetagPair> = {}): RetagPair {
	return {
		old_album: side('old', 'Blue Hour', {}),
		new_album: side('new', 'Blue Hour (Remaster)', {}),
		reason: 'chosen_matches_differ',
		editions_differ: true,
		recorded_at: 0,
		...overrides
	};
}

function serve() {
	return fakeApi({
		'GET /api/v3/albums/{album_id}/editions': ({ params }) => ({
			items: [
				{
					release_mbid: params.album_id === 'rg-old' ? 'rel-old' : 'rel-new',
					date: '2011-03-01',
					country: params.album_id === 'rg-old' ? 'GB' : 'US',
					media_formats: ['CD'],
					track_count: 12,
					is_owned: true,
					is_pinned: false
				}
			]
		}),
		'POST /api/v3/library/retag-pairs/{old_album_id}/{new_album_id}/join': { album_id: 'new' },
		'POST /api/v3/library/retag-pairs/{old_album_id}/{new_album_id}/dismiss': { dismissed: true }
	});
}

beforeEach(() => {
	h.goto.mockReset();
	signInAs('admin');
});

describe('RetagPairCard', () => {
	it('asks which edition to keep before a merge of two chosen editions', async () => {
		const api = serve();
		await renderWithQuery(RetagPairCard, { pair: pair() });

		await expect
			.element(
				page.getByText('have different editions chosen, so DroppedNeedle did not join them.', {
					exact: false
				})
			)
			.toBeVisible();
		const merge = page.getByRole('button', { name: 'Merge into one album' });
		await expect.element(merge).toBeDisabled();

		await page.getByRole('radio', { name: 'Keep the 2011 GB CD edition (from Blue Hour)' }).click();
		await expect.element(merge).toBeEnabled();
		await expect
			.element(page.getByText('the album is left unmanaged after the merge', { exact: false }))
			.toBeVisible();
		await merge.click();

		const joinRoute =
			'POST /api/v3/library/retag-pairs/{old_album_id}/{new_album_id}/join' as const;
		await expect.poll(() => api.calls(joinRoute).length).toBe(1);
		expect(api.calls(joinRoute)[0]?.params).toEqual({ old_album_id: 'old', new_album_id: 'new' });
		expect(api.calls(joinRoute)[0]?.body).toEqual({
			keep_edition_of: 'old',
			expected_identity_tokens: { old: '3:a', new: '7:b' }
		});
	});

	it('says a split album gives its edition to the named album only', async () => {
		const api = serve();
		await renderWithQuery(RetagPairCard, {
			pair: pair({ reason: 'tracks_elsewhere', editions_differ: false })
		});

		await expect
			.element(
				page.getByText("Blue Hour's edition goes to Blue Hour (Remaster) only.", { exact: false })
			)
			.toBeVisible();
		await expect.element(page.getByRole('radio')).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Merge into one album' }).click();

		const joinRoute =
			'POST /api/v3/library/retag-pairs/{old_album_id}/{new_album_id}/join' as const;
		await expect.poll(() => api.calls(joinRoute).length).toBe(1);
		expect(api.calls(joinRoute)[0]?.body).toMatchObject({ keep_edition_of: null });
	});

	it('warns before the click that a custom edition is dropped for good', async () => {
		serve();
		await renderWithQuery(RetagPairCard, {
			pair: pair({
				reason: 'custom_edition',
				editions_differ: false,
				old_album: side('old', 'Blue Hour', { custom: true })
			})
		});

		await expect
			.element(
				page.getByText("Merging drops it: it does not carry over and can't be put back.", {
					exact: false
				})
			)
			.toBeVisible();
	});

	it('keeps them apart with a dismiss', async () => {
		const api = serve();
		await renderWithQuery(RetagPairCard, { pair: pair() });

		await page.getByRole('button', { name: 'Keep them apart' }).click();

		const dismissRoute =
			'POST /api/v3/library/retag-pairs/{old_album_id}/{new_album_id}/dismiss' as const;
		await expect.poll(() => api.calls(dismissRoute).length).toBe(1);
		expect(api.calls(dismissRoute)[0]?.params).toEqual({
			old_album_id: 'old',
			new_album_id: 'new'
		});
		expect(
			api.calls('POST /api/v3/library/retag-pairs/{old_album_id}/{new_album_id}/join')
		).toHaveLength(0);
	});
});

import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { testGoto, testPage } from '$lib/test/page.svelte';

import type { ArtistMergePreviewResponse } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import type {
	ArtistDuplicateGroupDetail,
	ArtistDuplicateGroupSummary,
	ArtistReconciliationProgress
} from '$lib/features/library/queries/artist-reconciliation.svelte';

vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));
vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));

import ArtistIdentityDesk from './ArtistIdentityDesk.svelte';

const memberOne = {
	id: 'artist-1',
	name: 'KIRA',
	sort_name: 'KIRA',
	row_revision: 3,
	provider_mbid: 'mbid-kira',
	album_credit_count: 2,
	track_credit_count: 10,
	primary_album_count: 2,
	favorite_count: 1,
	history_count: 2,
	proven_credit_count: 12,
	active_credit_count: 12
};
const memberTwo = {
	...memberOne,
	id: 'artist-2',
	row_revision: 5,
	provider_mbid: null,
	album_credit_count: 1,
	track_credit_count: 4,
	primary_album_count: 1,
	proven_credit_count: 0,
	active_credit_count: 5
};

const group: ArtistDuplicateGroupSummary = {
	id: 'group-1',
	display_name: 'KIRA',
	state: 'waiting_for_identity',
	member_count: 2,
	members: [memberOne, memberTwo],
	provider_mbids: ['mbid-kira'],
	recommended_survivor_id: 'artist-1',
	affected_reference_count: 31,
	reason_code: 'INCOMPLETE_PROVIDER_PROOF',
	reason: {
		code: 'INCOMPLETE_PROVIDER_PROOF',
		message: 'Only some of these records are matched to MusicBrainz yet.',
		action: 'Identify the unmatched albums.'
	},
	resolved_at: null,
	merge_basis: null,
	can_undo: false
};

const detail: ArtistDuplicateGroupDetail = {
	...group,
	evidence: [
		{
			subject_kind: 'album',
			subject_id: 'album-1',
			subject_name: 'Night Garden',
			source_local_artist_id: 'artist-1',
			local_artist_id: 'artist-1',
			artist_mbid: 'mbid-kira',
			canonical_name: 'KIRA',
			credited_name: 'KIRA',
			join_phrase: '',
			release_mbid: 'release-1',
			release_track_mbid: null,
			album_identity_revision: 2,
			track_identity_revision: null,
			evidence_hash: 'evidence-1'
		}
	],
	releases: [
		{
			id: 'album-1',
			name: 'Night Garden',
			row_revision: 7,
			identity_ready: true,
			exact_track_mapping_ready: false
		}
	],
	tracks: [],
	reference_counts: {
		album_credits: 3,
		track_credits: 14,
		favorites: 2,
		history: 4
	},
	member_revisions: { 'artist-1': 3, 'artist-2': 5 }
};

const progress: ArtistReconciliationProgress = {
	automatically_resolved_count: 14,
	waiting_for_identity_count: 49,
	genuine_review_count: 3,
	provider_conflict_count: 1,
	ambiguous_credit_structure_count: 1,
	same_name_only_count: 1
};

const previewResult: ArtistMergePreviewResponse = {
	preview_token: 'preview-1',
	surviving_artist_id: 'artist-1',
	identity_conflicts: [],
	aliases: ['artist-2'],
	reference_counts: detail.reference_counts
};

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/library/artists/reconciliation': progress,
		'GET /api/v3/library/artists/duplicate-groups': {
			items: [group],
			next_cursor: null,
			total: 1,
			counts: {}
		},
		'GET /api/v3/library/artists/duplicate-groups/{group_id}': detail,
		'POST /api/v3/library/artists/merge-preview': previewResult,
		'POST /api/v3/library/artists/merge': {
			kind: 'merge_artists',
			surviving_artist_id: 'artist-1',
			affected_album_ids: [],
			catalog_revision: 1
		} as unknown as RouteData<'POST /api/v3/library/artists/merge'>,
		'POST /api/v3/library/artists/duplicate-groups/{group_id}/dismiss': {
			group_id: 'group-1',
			dismissed_pairs: 1
		},
		'POST /api/v3/library/artists/duplicate-groups/{group_id}/undo': {
			group_id: 'resolved:join-1',
			surviving_artist_id: 'artist-1',
			restored_artist_ids: ['artist-2'],
			put_back: {},
			left_in_place: {}
		} as unknown as RouteData<'POST /api/v3/library/artists/duplicate-groups/{group_id}/undo'>,
		...overrides
	});
}

beforeEach(async () => {
	testGoto.mockClear();
	await page.viewport(1280, 720);
	testPage.url = new URL('https://example.test/library/management/artists');
	signInAs('admin', { id: 'admin-1' });
});

describe('ArtistIdentityDesk', () => {
	it('previews and confirms the whole group while restoring focus', async () => {
		const api = serve();
		await renderWithQuery(ArtistIdentityDesk, {});
		await page.getByRole('button', { name: /KIRA/ }).click();
		const opener = page.getByRole('button', { name: 'Preview group merge' });
		await opener.click();
		await expect
			.element(page.getByRole('heading', { name: 'Confirm artist group merge' }))
			.toHaveFocus();
		const confirmation = page.getByRole('dialog');
		await expect.element(confirmation.getByText('Chosen survivor')).toBeVisible();
		await expect.element(confirmation.getByText('artist-1', { exact: true })).toBeVisible();
		await expect.element(confirmation.getByText('Retired records · 1')).toBeVisible();
		await expect.element(confirmation.getByText('artist-2', { exact: true })).toBeVisible();
		expect(api.calls('POST /api/v3/library/artists/merge-preview')[0]?.body).toEqual({
			source_artist_ids: ['artist-1', 'artist-2'],
			surviving_artist_id: 'artist-1',
			expected_revisions: { 'artist-1': 3, 'artist-2': 5 },
			provider_choice: 'retain_survivor'
		});
		await page.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(opener).toHaveFocus();
		await opener.click();
		await page.getByRole('checkbox', { name: /preserve retired IDs/ }).click();
		await page.getByRole('button', { name: 'Merge artists' }).click();

		await expect.poll(() => api.calls('POST /api/v3/library/artists/merge').length).toBe(1);
		expect(api.calls('POST /api/v3/library/artists/merge')[0]?.body).toMatchObject({
			preview_token: 'preview-1',
			provider_choice: 'retain_survivor'
		});
	});

	it('resets a prior detach choice before every new merge preview', async () => {
		const api = serve({
			'POST /api/v3/library/artists/merge-preview': {
				...previewResult,
				identity_conflicts: ['mbid-conflict']
			}
		});
		await renderWithQuery(ArtistIdentityDesk, {});
		await page.getByRole('button', { name: /KIRA/ }).first().click();
		const opener = page.getByRole('button', { name: 'Preview group merge' });
		await opener.click();
		await page.getByRole('radio', { name: 'Detach conflicting provider identities' }).click();
		await page.getByRole('button', { name: 'Cancel' }).click();

		await opener.click();
		await expect
			.element(page.getByRole('radio', { name: "Keep the chosen survivor's provider identity" }))
			.toBeChecked();
		await page.getByRole('checkbox', { name: /preserve retired IDs/ }).click();
		await page.getByRole('button', { name: 'Merge artists' }).click();

		await expect.poll(() => api.calls('POST /api/v3/library/artists/merge').length).toBe(1);
		expect(api.calls('POST /api/v3/library/artists/merge')[0]?.body).toMatchObject({
			provider_choice: 'retain_survivor'
		});
	});

	it('keeps a stale preview safe and requires a new one', async () => {
		serve({
			'POST /api/v3/library/artists/merge': apiError(409, 'CONFLICT', 'stale')
		});
		await renderWithQuery(ArtistIdentityDesk, {});
		await page.getByRole('button', { name: /KIRA/ }).click();
		await page.getByRole('button', { name: 'Preview group merge' }).click();
		await page.getByRole('checkbox', { name: /preserve retired IDs/ }).click();
		await page.getByRole('button', { name: 'Merge artists' }).click();
		await expect.element(page.getByText(/changed after preview/)).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Merge artists' })).toBeDisabled();
	});

	it('dismisses the exact member revisions after confirmation', async () => {
		const api = serve();
		await renderWithQuery(ArtistIdentityDesk, {});
		await page.getByRole('button', { name: /KIRA/ }).click();
		await page.getByRole('button', { name: 'Mark records as distinct' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Keep these artists distinct?' }))
			.toHaveFocus();
		await expect.element(page.getByText(/If any of these records/)).toBeVisible();
		await page.getByRole('button', { name: 'Mark as distinct' }).click();

		const route = 'POST /api/v3/library/artists/duplicate-groups/{group_id}/dismiss' as const;
		await expect.poll(() => api.calls(route).length).toBe(1);
		expect(api.calls(route)[0]?.params).toEqual({ group_id: 'group-1' });
		expect(api.calls(route)[0]?.body).toEqual({
			expected_member_revisions: { 'artist-1': 3, 'artist-2': 5 }
		});
	});

	it('undoes a join by name after confirmation, and only a join', async () => {
		const joined: ArtistDuplicateGroupSummary = {
			...group,
			id: 'resolved:join-1',
			state: 'resolved_automatically',
			members: [
				{ ...memberOne, disambiguation: 'US singer' },
				{ ...memberTwo, disambiguation: null }
			],
			reason_code: 'AUTOMATIC_SAME_NAME_ARTISTS_JOINED',
			reason: {
				code: 'AUTOMATIC_SAME_NAME_ARTISTS_JOINED',
				message: 'These records have the same name.',
				action: 'Undo if they are different artists.'
			},
			merge_basis: 'same_name',
			can_undo: true
		};
		const api = serve({
			'GET /api/v3/library/artists/duplicate-groups': {
				items: [joined],
				next_cursor: null,
				total: 1,
				counts: {}
			},
			'GET /api/v3/library/artists/duplicate-groups/{group_id}': { ...detail, ...joined }
		});
		const { unmount } = await renderWithQuery(ArtistIdentityDesk, {});
		await page.getByRole('button', { name: /KIRA/ }).click();
		await expect.element(page.getByText('US singer')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Preview group merge' }))
			.not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Undo this join' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Split these artists apart?' }))
			.toHaveFocus();
		await expect.element(page.getByText(/Anything added since the join/)).toBeVisible();
		await page.getByRole('button', { name: 'Undo join' }).click();

		const undoRoute = 'POST /api/v3/library/artists/duplicate-groups/{group_id}/undo' as const;
		await expect.poll(() => api.calls(undoRoute).length).toBe(1);
		expect(api.calls(undoRoute)[0]?.params).toEqual({ group_id: 'resolved:join-1' });
		unmount();

		api.use({
			'GET /api/v3/library/artists/duplicate-groups': {
				items: [{ ...joined, can_undo: false }],
				next_cursor: null,
				total: 1,
				counts: {}
			},
			'GET /api/v3/library/artists/duplicate-groups/{group_id}': {
				...detail,
				...joined,
				can_undo: false
			}
		});
		await renderWithQuery(ArtistIdentityDesk, {});
		await page.getByRole('button', { name: /KIRA/ }).click();
		await expect
			.element(page.getByRole('button', { name: 'Undo this join' }))
			.not.toBeInTheDocument();
	});

	it('renders the working header, kit StatRow, and reactive debounced filters with Clear filters', async () => {
		const api = serve();
		await renderWithQuery(ArtistIdentityDesk, {});

		await expect
			.element(page.getByRole('heading', { level: 1, name: 'Artist identity' }))
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Back to Activity' }))
			.toHaveAttribute('href', '/library/management?tab=activity');
		await expect
			.element(page.getByRole('button', { name: 'Apply filters' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByText('49', { exact: true })).toBeVisible();

		// SelectField filters immediately without a submit button.
		const stateSelect = page.getByRole('combobox', { name: 'Evidence state' });
		await stateSelect.selectOptions('provider_conflict');
		await expect
			.poll(() =>
				api
					.calls('GET /api/v3/library/artists/duplicate-groups')
					.some((call) => call.query.get('state') === 'provider_conflict')
			)
			.toBe(true);
		expect(testGoto).toHaveBeenCalledWith(
			'/library/management/artists?state=provider_conflict',
			expect.objectContaining({ replaceState: true })
		);

		// Search input debounces and updates query + URL.
		const searchBox = page.getByRole('searchbox', { name: 'Search artist groups' });
		await searchBox.fill('KIRA');
		await expect
			.poll(() =>
				api
					.calls('GET /api/v3/library/artists/duplicate-groups')
					.some((call) => call.query.get('search') === 'KIRA')
			)
			.toBe(true);

		// Clear filters resets both state and search.
		await page.getByRole('button', { name: 'Clear filters' }).click();
		await expect.element(searchBox).toHaveValue('');
		await expect.element(stateSelect).toHaveValue('');
	});
});

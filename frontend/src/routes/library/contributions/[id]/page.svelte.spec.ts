import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import type { LibraryContribution } from '$lib/features/library/queries/types';

const h = vi.hoisted(() => ({ goto: vi.fn() }));
vi.mock('$app/navigation', () => ({ goto: (...args: unknown[]) => h.goto(...args) }));

import ContributionPage from './+page.svelte';

function makeContribution(overrides: Partial<LibraryContribution> = {}): LibraryContribution {
	return {
		id: 'contribution-1',
		local_album_id: 'album-1',
		created_by_user_id: 'curator-1',
		updated_by_user_id: 'curator-1',
		state: 'draft',
		album_row_revision: 1,
		input_revision: 'input-1',
		local_snapshot: {
			schema_version: 1,
			local_album_id: 'album-1',
			local_artist_id: 'artist-1',
			album_row_revision: 1,
			input_revision: 'input-1',
			title: 'Basement Pressing',
			album_artist_name: 'Signal Path',
			artist_kind: 'group',
			musicbrainz_artist_id: null,
			musicbrainz_release_group_id: null,
			musicbrainz_release_id: null,
			release_date: '2024',
			year: 2024,
			is_compilation: false,
			captured_at: 1_700_000_000,
			media: [
				{
					position: 1,
					title: null,
					tracks: [
						{
							local_track_id: 'track-1',
							disc_number: 1,
							track_number: 1,
							title: 'First Track',
							artist_name: 'Signal Path',
							duration_seconds: 180,
							duration_reliable: true
						}
					]
				}
			]
		},
		draft: {
			schema_version: 1,
			title: { value: 'Basement Pressing', source: 'local' },
			artist_credit: { value: 'Signal Path', source: 'local' },
			release_date: { value: '2024', source: 'local' },
			country: { value: null, source: 'local' },
			label: { value: null, source: 'local' },
			catalogue_number: { value: null, source: 'local' },
			barcode: { value: null, source: 'local' },
			packaging: { value: null, source: 'local' },
			media: [
				{
					position: 1,
					title: { value: null, source: 'local' },
					format: { value: null, source: 'local' },
					tracks: [
						{
							local_track_id: 'track-1',
							disc_number: 1,
							track_number: 1,
							title: { value: 'First Track', source: 'local' },
							artist_name: { value: 'Signal Path', source: 'local' },
							duration_seconds: 180
						}
					]
				}
			]
		},
		source_selection: { schema_version: 1, sources: [], alignments: [] },
		provider_snapshot_expires_at: null,
		discogs_source: null,
		duplicate_result: null,
		duplicate_checked_at: null,
		result_release_mbid: null,
		result_source: null,
		result_received_at: null,
		seeded_at: null,
		terminal_at: null,
		created_at: 1,
		updated_at: 1,
		row_revision: 1,
		input_is_current: true,
		validation: [],
		next_actions: ['edit_draft', 'run_duplicate_check', 'cancel'],
		review_reason: null,
		...overrides
	};
}

beforeEach(() => {
	h.goto.mockReset();
	queryClient.clear();
	signInAs('trusted', { id: 'curator-1' });
});

describe('library contribution page', () => {
	it('presents the local proof sheet without filesystem data', async () => {
		const contribution = makeContribution();
		fakeApi({ 'GET /api/v3/library/contributions/{id}': contribution });

		await renderWithQuery(ContributionPage, {
			data: { contributionId: contribution.id, user: null }
		});

		await expect.element(page.getByRole('heading', { name: 'Basement Pressing' })).toBeVisible();
		await expect.element(page.getByRole('heading', { name: 'Local metadata' })).toBeVisible();
		await expect.element(page.getByText('1 medium · 1 track')).toBeVisible();
		await expect.element(page.getByText('/private/music')).not.toBeInTheDocument();
	});

	it('marks edits as entered here and saves against the current revision', async () => {
		const contribution = makeContribution();
		const api = fakeApi({
			'GET /api/v3/library/contributions/{id}': contribution,
			'PUT /api/v3/library/contributions/{id}/draft': ({ body }) => ({
				...contribution,
				row_revision: 2,
				draft: (body as { draft: LibraryContribution['draft'] }).draft
			})
		});

		await renderWithQuery(ContributionPage, {
			data: { contributionId: contribution.id, user: null }
		});

		const title = page.getByRole('textbox', { name: 'Release title' });
		await title.fill('Corrected pressing');
		await page.getByRole('button', { name: 'Save draft' }).click();

		await expect
			.poll(() => api.calls('PUT /api/v3/library/contributions/{id}/draft').length)
			.toBe(1);
		const [call] = api.calls('PUT /api/v3/library/contributions/{id}/draft');
		expect(call?.params).toEqual({ id: 'contribution-1' });
		expect(call?.body).toMatchObject({
			expected_row_revision: 1,
			draft: {
				title: { value: 'Corrected pressing', source: 'entered_here' }
			}
		});
	});

	it('blocks provider actions until visible draft edits are saved or discarded', async () => {
		const contribution = makeContribution();
		fakeApi({ 'GET /api/v3/library/contributions/{id}': contribution });

		await renderWithQuery(ContributionPage, {
			data: { contributionId: contribution.id, user: null }
		});

		await page.getByRole('textbox', { name: 'Release title' }).fill('Unsaved title');

		await expect
			.element(page.getByText('Save this draft before checking provider data'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Search' })).toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Check MusicBrainz' })).toBeDisabled();
	});

	it('does not sweep the catalog or force-refetch on revisit of an already-linked contribution', async () => {
		const linked = makeContribution({
			id: 'contribution-linked',
			state: 'linked',
			result_release_mbid: 'rel-1',
			next_actions: []
		});
		const api = fakeApi({ 'GET /api/v3/library/contributions/{id}': linked });
		const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');
		onTestFinished(() => invalidateSpy.mockRestore());
		queryClient.setQueryData(LibraryQueryKeyFactory.catalog.stats('curator-1'), {
			total_albums: 1
		});

		const first = await renderWithQuery(
			ContributionPage,
			{ data: { contributionId: linked.id, user: null } },
			{ client: queryClient }
		);

		await expect.element(page.getByText('linked', { exact: true })).toBeVisible();
		expect(api.calls('GET /api/v3/library/contributions/{id}')).toHaveLength(1);
		expect(invalidateSpy).not.toHaveBeenCalled();

		await first.unmount();

		await renderWithQuery(
			ContributionPage,
			{ data: { contributionId: linked.id, user: null } },
			{ client: queryClient }
		);

		await expect.element(page.getByText('linked', { exact: true })).toBeVisible();
		expect(api.calls('GET /api/v3/library/contributions/{id}')).toHaveLength(1);
		expect(invalidateSpy).not.toHaveBeenCalled();
	});

	it('omits non-http(s) Discogs links in source, comparison, and search results', async () => {
		const unsafeSelected = makeContribution({
			id: 'contribution-unsafe-discogs',
			source_selection: {
				schema_version: 1,
				sources: [
					{
						provider: 'discogs',
						entity_type: 'release',
						external_id: '12345',
						canonical_url: 'javascript:alert(1)',
						fetched_at: 1_700_000_000
					}
				],
				alignments: []
			},
			discogs_source: {
				expired: false,
				expires_at: null,
				release: {
					release_id: '12345',
					master_id: null,
					canonical_release_url: 'javascript:alert(2)',
					canonical_master_url: null,
					title: 'Discogs Pressing',
					artist_name: 'Signal Path',
					artists: [],
					released_date: '2024',
					year: 2024,
					country: 'UK',
					labels: [],
					barcode: null,
					identifiers: [],
					formats: [],
					media: [],
					source_fetched_at: 1_700_000_000
				}
			}
		});
		fakeApi({ 'GET /api/v3/library/contributions/{id}': unsafeSelected });

		const first = await renderWithQuery(ContributionPage, {
			data: { contributionId: unsafeSelected.id, user: null }
		});
		await expect.element(page.getByRole('heading', { name: 'Discogs Pressing' })).toBeVisible();
		await expect
			.element(page.getByRole('heading', { name: 'Compare edition metadata' }))
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: /Data provided by Discogs/i }))
			.not.toBeInTheDocument();
		await first.unmount();

		const searchContribution = makeContribution({ id: 'contribution-unsafe-search' });
		fakeApi({
			'GET /api/v3/library/contributions/{id}': searchContribution,
			'POST /api/v3/library/contributions/{id}/discogs/search': {
				results: [
					{
						release_id: '999',
						title: 'Unsafe Candidate',
						artist_name: 'Signal Path',
						canonical_url: 'javascript:alert(3)',
						year: 2024,
						country: 'UK',
						label: null,
						catalogue_number: null,
						format_summary: null,
						track_count: 1,
						master_id: null,
						fetched_at: 1_700_000_000
					}
				]
			}
		});
		await renderWithQuery(ContributionPage, {
			data: { contributionId: searchContribution.id, user: null }
		});
		await page.getByRole('textbox', { name: 'Discogs release' }).fill('Unsafe Candidate');
		await page.getByRole('button', { name: 'Search', exact: true }).click();
		await expect.element(page.getByText('Unsafe Candidate')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: /Data provided by Discogs/i }))
			.not.toBeInTheDocument();
	});
});

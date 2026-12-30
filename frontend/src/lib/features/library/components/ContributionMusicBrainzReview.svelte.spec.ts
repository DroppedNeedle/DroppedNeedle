import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type { LibraryContribution, MusicBrainzSeed } from '$lib/features/library/queries/types';

import ContributionMusicBrainzReview from './ContributionMusicBrainzReview.svelte';

const contribution = (overrides: Partial<LibraryContribution> = {}): LibraryContribution => ({
	id: 'contribution-1',
	local_album_id: 'album-1',
	created_by_user_id: 'curator-1',
	updated_by_user_id: 'curator-1',
	state: 'ready',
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
		media: []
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
		media: []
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
	row_revision: 4,
	input_is_current: true,
	validation: [],
	next_actions: ['edit_draft', 'run_duplicate_check', 'cancel'],
	review_reason: null,
	...overrides
});

beforeEach(() => {
	signInAs('trusted', { id: 'curator-1' });
});

describe('ContributionMusicBrainzReview', () => {
	it('runs the duplicate check against the current revision', async () => {
		const record = contribution();
		const api = fakeApi({
			'POST /api/v3/library/contributions/{id}/musicbrainz/duplicates': record
		});
		await renderWithQuery(ContributionMusicBrainzReview, { contribution: record });

		await page.getByRole('button', { name: 'Check MusicBrainz' }).click();

		const route = 'POST /api/v3/library/contributions/{id}/musicbrainz/duplicates' as const;
		await expect.poll(() => api.calls(route).length).toBe(1);
		expect(api.calls(route)[0]?.params).toEqual({ id: 'contribution-1' });
		expect(api.calls(route)[0]?.body).toEqual({
			expected_row_revision: 4,
			different_edition_confirmed: false
		});
	});

	it('blocks creation and offers attachment for one exact Discogs relationship', async () => {
		const exact = contribution({
			state: 'needs_review',
			duplicate_result: {
				schema_version: 1,
				checked_at: 2,
				input_revision: 'input-1',
				different_edition_confirmed: false,
				candidates: [
					{
						release_mbid: 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa',
						release_group_mbid: 'bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb',
						title: 'Basement Pressing',
						artist_name: 'Signal Path',
						evidence_kind: 'exact_discogs_url',
						exact: true,
						differences: []
					}
				]
			},
			next_actions: ['edit_draft', 'run_duplicate_check', 'attach_existing', 'cancel']
		});
		const api = fakeApi({
			'POST /api/v3/library/contributions/{id}/musicbrainz/attach': { ...exact, state: 'linked' }
		});
		await renderWithQuery(ContributionMusicBrainzReview, { contribution: exact });

		await expect.element(page.getByText('Exact match found')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Continue on MusicBrainz' }))
			.not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Use this MusicBrainz release' }).click();

		const route = 'POST /api/v3/library/contributions/{id}/musicbrainz/attach' as const;
		await expect.poll(() => api.calls(route).length).toBe(1);
		expect(api.calls(route)[0]?.params).toEqual({ id: 'contribution-1' });
		expect(api.calls(route)[0]?.body).toEqual({
			expected_row_revision: 4,
			release_mbid: 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa'
		});
	});

	it('posts every ordered seed field to the fixed MusicBrainz editor', async () => {
		const fields = [
			{ name: 'name', value: 'Basement & Pressing' },
			{ name: 'mediums.0.track.0.name', value: 'One' },
			{ name: 'mediums.0.track.0.name', value: 'One (duplicate field)' },
			{ name: 'redirect_uri', value: 'https://example.test/callback?token=a%2Bb' }
		];
		const seed: MusicBrainzSeed = {
			action_url: 'https://musicbrainz.org/release/add',
			method: 'POST',
			fields,
			contribution_revision: 5,
			expires_at: 1_900_000_000
		};
		const api = fakeApi({
			'POST /api/v3/library/contributions/{id}/musicbrainz/seed': seed
		});
		const popup = {
			opener: window,
			document: { title: '', body: { textContent: '' } },
			close: vi.fn()
		} as unknown as Window;
		const openSpy = vi.spyOn(window, 'open').mockReturnValue(popup);
		let submitted:
			| {
					action: string;
					method: string;
					target: string;
					entries: Array<[string, FormDataEntryValue]>;
			  }
			| undefined;
		const submitSpy = vi.spyOn(HTMLFormElement.prototype, 'submit').mockImplementation(function (
			this: HTMLFormElement
		) {
			submitted = {
				action: this.action,
				method: this.method,
				target: this.target,
				entries: Array.from(new FormData(this).entries())
			};
		});
		try {
			await renderWithQuery(ContributionMusicBrainzReview, {
				contribution: contribution({
					state: 'seeded',
					duplicate_result: {
						schema_version: 1,
						checked_at: 2,
						input_revision: 'input-1',
						candidates: [],
						different_edition_confirmed: false
					},
					next_actions: ['seed_musicbrainz', 'cancel']
				})
			});

			await page.getByRole('button', { name: 'Continue again' }).click();

			const route = 'POST /api/v3/library/contributions/{id}/musicbrainz/seed' as const;
			await expect.poll(() => api.calls(route).length).toBe(1);
			expect(api.calls(route)[0]?.params).toEqual({ id: 'contribution-1' });
			expect(api.calls(route)[0]?.body).toEqual({ expected_row_revision: 4 });
			await expect
				.poll(() => submitted)
				.toEqual({
					action: 'https://musicbrainz.org/release/add',
					method: 'post',
					target: 'droppedneedle-musicbrainz-contribution-1',
					entries: fields.map((field) => [field.name, field.value])
				});
		} finally {
			openSpy.mockRestore();
			submitSpy.mockRestore();
		}
	});

	it('validates and queues a pasted MusicBrainz recovery result locally', async () => {
		const record = contribution({
			state: 'seeded',
			duplicate_result: {
				schema_version: 1,
				checked_at: 2,
				input_revision: 'input-1',
				candidates: [],
				different_edition_confirmed: false
			},
			next_actions: ['seed_musicbrainz', 'cancel']
		});
		const api = fakeApi({
			'PUT /api/v3/library/contributions/{id}/musicbrainz/result': record
		});
		await renderWithQuery(ContributionMusicBrainzReview, { contribution: record });
		const input = page.getByRole('textbox', { name: 'MusicBrainz release MBID or URL' });

		await input.fill('https://evil.example/release/aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa');
		await page.getByRole('heading', { name: 'Already submitted the release?' }).click();
		await expect
			.element(page.getByText('Enter a release MBID or an official musicbrainz.org release URL.'))
			.toBeVisible();
		await input.fill('https://musicbrainz.org/release/AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA');
		await page.getByRole('button', { name: 'Verify result' }).click();

		const route = 'PUT /api/v3/library/contributions/{id}/musicbrainz/result' as const;
		await expect.poll(() => api.calls(route).length).toBe(1);
		expect(api.calls(route)[0]?.params).toEqual({ id: 'contribution-1' });
		expect(api.calls(route)[0]?.body).toEqual({
			expected_row_revision: 4,
			release_id_or_url: 'aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa',
			replace_existing_result: false
		});
	});
});

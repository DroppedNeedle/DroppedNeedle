import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import type {
	GenrePreviewRequest,
	GenrePreviewResponse,
	LibraryGenreCatalogResponse,
	LibraryManagementSettingsResponse
} from '$lib/features/library-management/queries/types';
import type { EditionPreferences } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type FakeRoutes } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { hasUnsavedSettings } from '$lib/ui/settingsSection.svelte';
import { baseSettings, profileId } from '$lib/test/libraryManagementTestFixtures';
import GenresTab from './GenresTab.svelte';

vi.mock('$app/navigation', () => ({
	beforeNavigate: vi.fn(),
	goto: vi.fn()
}));

const testRoots: LibraryRootSettings[] = [
	{
		id: 'root-music',
		label: 'Music',
		path: '/music',
		policy: 'automatic',
		rules: []
	}
];

function makeSettingsResponse(automatic = false): LibraryManagementSettingsResponse {
	const settings = baseSettings();
	settings.profiles[0].genres.sources = ['musicbrainz', 'listenbrainz', 'existing_local'];
	settings.profiles[0].genres.maximum_count = 2;
	settings.profiles[0].genres.denylist = ['seen live'];
	settings.root_assignments = [
		{
			root_id: 'root-music',
			profile_id: profileId,
			overrides: null,
			enabled: true,
			automatic_acquisitions: automatic,
			automatic_drop_imports: false,
			automatic_scan_discovered: false,
			automatic_custom_editions: false,
			activation_profile_revision: automatic ? settings.profiles[0].revision : null,
			activation_naming_policy_revision: null,
			activation_policy_revision: null,
			activation_settings_revision: automatic ? settings.settings_revision : null,
			activation_preview_token: null,
			activation_preview_hash: null,
			activation_confirmed_at: automatic ? 1 : null,
			activation_confirmed_by: automatic ? 'admin' : null
		}
	];
	return settings;
}

const baseCatalog: LibraryGenreCatalogResponse = {
	profile_id: profileId,
	profile_name: 'Picard-style Organizer',
	root_id: null,
	genres_enabled: true,
	genres_mode: 'replace',
	total_library_genres: 3,
	mapped_count: 0,
	unmapped_count: 2,
	blocked_count: 1,
	resulting_canonical_count: 2,
	items: [
		{
			name: 'Pop/Rock',
			folded_name: 'pop/rock',
			raw_spellings: ['Pop/Rock', 'pop/rock'],
			variant_count: 2,
			album_count: 4,
			track_count: 32,
			mapped_to: ['Pop/Rock'],
			status: 'unmapped',
			source: 'unchanged'
		},
		{
			name: 'Indie Rock',
			folded_name: 'indie rock',
			raw_spellings: ['Indie Rock'],
			variant_count: 1,
			album_count: 3,
			track_count: 24,
			mapped_to: ['Indie Rock'],
			status: 'unmapped',
			source: 'unchanged'
		},
		{
			name: 'seen live',
			folded_name: 'seen live',
			raw_spellings: ['seen live'],
			variant_count: 1,
			album_count: 2,
			track_count: 10,
			mapped_to: [],
			status: 'blocked',
			source: 'denylist'
		}
	],
	canonical_buckets: [
		{ name: 'Pop/Rock', album_count: 4, track_count: 32, source_count: 1 },
		{ name: 'Indie Rock', album_count: 3, track_count: 24, source_count: 1 }
	]
};

const editionPrefs: EditionPreferences = {
	avoid_types: ['live', 'compilation'],
	status_order: ['official'],
	format_order: ['digital media', 'cd'],
	countries: ['GB'],
	date: 'earliest',
	version: 'standard',
	manage_unconfirmed: false
};

describe('GenresTab', () => {
	beforeEach(() => {
		authStore.setUser({
			id: 'admin-1',
			display_name: 'Admin',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'admin',
			username_display: 'admin',
			providers: []
		});
	});

	it('audits library genres, supports bulk multi-target mapping, live test preview and unsaved guard', async () => {
		const previewBodies: GenrePreviewRequest[] = [];
		const routes: FakeRoutes = {
			'GET /api/v3/settings/library-management': () => makeSettingsResponse(false),
			'GET /api/v3/settings/edition-preferences': editionPrefs,
			'GET /api/v3/library/management/genres/catalog': () => baseCatalog,
			'POST /api/v3/library/management/genres/preview': ({ body }) => {
				const req = body as GenrePreviewRequest;
				previewBodies.push(req);
				const aliasCount = req.settings.aliases.length;
				const response: GenrePreviewResponse = {
					preview: {
						output_genres: ['Rock', 'Pop Rock'],
						excluded_by_limit: ['Hip Hop'],
						maximum_count: 2,
						items: []
					},
					catalog: req.include_catalog
						? {
								...baseCatalog,
								mapped_count: aliasCount > 0 ? 2 : 0,
								unmapped_count: aliasCount > 0 ? 0 : 2,
								items: baseCatalog.items.map((item) =>
									aliasCount > 0 && item.status !== 'blocked'
										? {
												...item,
												mapped_to: ['Rock', 'Pop Rock'],
												status: 'mapped',
												source: 'rule'
											}
										: item
								),
								canonical_buckets:
									aliasCount > 0
										? [
												{ name: 'Rock', album_count: 7, track_count: 56, source_count: 2 },
												{ name: 'Pop Rock', album_count: 7, track_count: 56, source_count: 2 }
											]
										: baseCatalog.canonical_buckets
							}
						: null
				};
				return response;
			}
		};
		fakeApi(routes);

		await renderWithQuery(GenresTab, { roots: testRoots, policyRevision: 'pol-1' });

		await expect.element(page.getByText('Pop/Rock', { exact: true }).first()).toBeVisible();
		await expect.element(page.getByText('2 spellings')).toBeVisible();
		await expect.element(page.getByText('1. Rock')).toBeVisible();
		await expect.element(page.getByText('Excluded by limit: Hip Hop')).toBeVisible();
		expect(hasUnsavedSettings()).toBe(false);

		// Multi-select two unmapped genres and bulk map to ordered ["Rock", "Pop Rock"].
		await page.getByRole('checkbox', { name: 'Select Pop/Rock' }).click();
		await page.getByRole('checkbox', { name: 'Select Indie Rock' }).click();
		await expect.element(page.getByText('2 selected')).toBeVisible();

		await page.getByRole('button', { name: 'Map selected...' }).click();
		const targetInput = page.getByRole('textbox', { name: 'Add target genre' });
		await targetInput.fill('Rock, Pop Rock');
		await page.getByRole('button', { name: 'Apply to draft' }).click();

		expect(hasUnsavedSettings()).toBe(true);
		await expect
			.poll(() =>
				previewBodies.some(
					(req) =>
						req.include_catalog &&
						req.settings.aliases.some(
							(alias) => alias.source === 'Pop/Rock' && alias.targets?.join(',') === 'Rock,Pop Rock'
						) &&
						req.settings.aliases.some(
							(alias) =>
								alias.source === 'Indie Rock' && alias.targets?.join(',') === 'Rock,Pop Rock'
						)
				)
			)
			.toBe(true);
		await expect.element(page.getByText('Unsaved genre rule changes.')).toBeVisible();
	});

	it('switches SaveBar to warning tone when widening active automatic folder rules', async () => {
		const routes: FakeRoutes = {
			'GET /api/v3/settings/library-management': () => makeSettingsResponse(true),
			'GET /api/v3/settings/edition-preferences': editionPrefs,
			'GET /api/v3/library/management/genres/catalog': () => baseCatalog,
			'POST /api/v3/settings/library-management/classify-drift': {
				current_settings_revision: 'settings-1',
				stale: false,
				widened_root_ids: ['root-music'],
				roots: [{ root_id: 'root-music', drift: 'widening' }]
			},
			'POST /api/v3/library/management/genres/preview': () => ({
				preview: {
					output_genres: ['Rock'],
					excluded_by_limit: [],
					maximum_count: 2,
					items: []
				},
				catalog: baseCatalog
			})
		};
		fakeApi(routes);

		await renderWithQuery(GenresTab, { roots: testRoots, policyRevision: 'pol-1' });

		await expect.element(page.getByText('Pop/Rock', { exact: true }).first()).toBeVisible();
		await page.getByRole('checkbox', { name: /Collapse subgenres/i }).click();

		const reviewButton = page.getByRole('button', { name: 'Review and turn on' });
		await expect.element(reviewButton).toBeVisible();
		await expect.element(reviewButton).toHaveClass(/btn-warning/);
	});

	it('switches to Album queue sub-tab, shows proposed genres, and advances on Save & next even when saved album leaves filtered queue', async () => {
		let savedFirst = false;
		const firstRow = {
			local_album_id: 'alb-q1',
			title: 'Untagged Tape',
			album_artist_id: 'art-q1',
			album_artist_name: 'Tape Band',
			year: 2022,
			has_cover: false,
			root_id: 'root-music',
			track_count: 4,
			current_genres: ['Pop/Rock', 'Indie Rock', 'Lo-Fi'],
			proposed_genres: ['Rock', 'Indie Rock'],
			excluded_by_limit: ['Lo-Fi'],
			unmapped_genres: ['Pop/Rock'],
			mixed_across_tracks: false,
			untagged: false,
			has_album_override: false,
			track_override_count: 0
		};
		const secondRow = {
			local_album_id: 'alb-q2',
			title: 'Second Tape',
			album_artist_id: 'art-q2',
			album_artist_name: 'Other Band',
			year: 2023,
			has_cover: false,
			root_id: 'root-music',
			track_count: 3,
			current_genres: [],
			proposed_genres: [],
			excluded_by_limit: [],
			unmapped_genres: [],
			mixed_across_tracks: false,
			untagged: true,
			has_album_override: false,
			track_override_count: 0
		};
		const routes: FakeRoutes = {
			'GET /api/v3/settings/library-management': () => makeSettingsResponse(false),
			'GET /api/v3/settings/edition-preferences': editionPrefs,
			'GET /api/v3/library/management/genres/catalog': () => baseCatalog,
			'POST /api/v3/settings/library-management/classify-drift': {
				current_settings_revision: 'settings-1',
				stale: false,
				widened_root_ids: ['root-music'],
				roots: [{ root_id: 'root-music', drift: 'widening' }]
			},
			'POST /api/v3/library/management/genres/preview': () => ({
				preview: {
					output_genres: ['Rock'],
					excluded_by_limit: [],
					maximum_count: 2,
					items: []
				},
				catalog: baseCatalog
			}),
			'GET /api/v3/library/management/genres/albums': () => ({
				items: savedFirst ? [secondRow] : [firstRow, secondRow],
				next_cursor: null,
				total: null
			}),
			'GET /api/v3/library/genres': () => ({ items: [] }),
			'GET /api/v3/library/management/albums/{local_album_id}/genre-editor': ({ params }) => ({
				local_album_id: params.local_album_id,
				title: params.local_album_id === 'alb-q2' ? 'Second Tape' : 'Untagged Tape',
				album_artist_id: params.local_album_id === 'alb-q2' ? 'art-q2' : 'art-q1',
				album_artist_name: params.local_album_id === 'alb-q2' ? 'Other Band' : 'Tape Band',
				year: 2022,
				has_cover: false,
				root_id: 'root-music',
				profile_id: profileId,
				profile_name: 'Standard Organizer',
				settings_revision: 'set-1',
				policy_revision: 'pol-1',
				track_count: 4,
				formats: ['FLAC'],
				has_id3v23_mp3: false,
				matched: false,
				release_mbid: null,
				release_group_mbid: null,
				can_reset_to_rules: false,
				current_genres: params.local_album_id === 'alb-q2' ? [] : ['Rock'],
				proposed_genres: params.local_album_id === 'alb-q2' ? [] : ['Rock'],
				excluded_by_limit: [],
				mixed_across_tracks: false,
				track_genres: [],
				album_override_id: null,
				album_override_mode: null,
				album_override_values: [],
				album_override_row_revision: null,
				track_override_count: 0,
				musicbrainz_cache_state: 'unmatched',
				listenbrainz_cache_state: 'unmatched',
				musicbrainz_suggestions: [],
				listenbrainz_suggestions: [],
				canonical_genres: ['Rock', 'Indie Rock'],
				artist_album_count: 1,
				artist_writable_album_count: 1,
				artist_skipped_album_count: 0,
				artist_writable_track_count: 4
			}),
			'POST /api/v3/library/management/albums/{local_album_id}/genre-editor/apply': () => {
				savedFirst = true;
				return {
					job_id: 'job-next-1',
					operation_row_revision: 1,
					state: 'succeeded',
					scope: 'album',
					affected_album_count: 1,
					affected_track_count: 4,
					skipped_albums: [],
					existing: false
				};
			}
		};
		fakeApi(routes);

		await renderWithQuery(GenresTab, { roots: testRoots, policyRevision: 'pol-1' });

		await page.getByRole('tab', { name: 'Album queue' }).click();
		await expect.element(page.getByText('Untagged Tape')).toBeVisible();
		await expect.element(page.getByText('Excluded by limit: Lo-Fi')).toBeVisible();

		await page.getByRole('button', { name: 'Edit genres' }).first().click();
		await expect.element(page.getByText('Edit genres - Untagged Tape')).toBeVisible();
		await page.getByRole('button', { name: 'Save & next' }).click();
		await page.getByRole('button', { name: 'Write genres to album' }).last().click();

		await expect.element(page.getByText('Edit genres - Second Tape')).toBeVisible();
	});
});

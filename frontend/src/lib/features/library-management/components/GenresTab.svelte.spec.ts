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
import GenresTab from './GenresTab.svelte';
import { baseSettings, profileId } from './libraryManagementTestFixtures';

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
});

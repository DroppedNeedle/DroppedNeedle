import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';

import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import RulesProfileSharingModal from './RulesProfileSharingModal.svelte';

describe('RulesProfileSharingModal', () => {
	it('shows collapsible naming and tagging script sources and unsigned warning in import preview', async () => {
		fakeApi({
			'POST /api/v3/settings/library-management/profile-imports/preview': {
				profile: {
					id: 'imp-1',
					name: 'Shared Archive',
					description: 'Shared community rules',
					preset_origin: null,
					preset_version: null,
					revision: 'r1',
					metadata: {
						enabled: true,
						fields: [],
						artist_credits: {
							standardization: 'credited',
							translate_names: false,
							preferred_locales: []
						},
						relationships: { enabled: false, types: [] },
						tagging_script_ids: ['ts-1'],
						preserve_fields: [],
						scrub_unmanaged_tags: false,
						preserve_embedded_art_during_scrub: true,
						normalize_tags: false
					},
					genres: {
						enabled: false,
						mode: 'fill_missing',
						sources: [],
						maximum_count: 5,
						musicbrainz_minimum_count: 1,
						listenbrainz_minimum_count: 1,
						listenbrainz_curated_only: true,
						canonicalize: true,
						collapse_subgenres: false,
						casing: 'vocabulary',
						allowlist: [],
						denylist: [],
						aliases: [],
						preferred_casing: [],
						write_primary_only_for_constrained_formats: false
					},
					artwork: {
						embedded_enabled: false,
						external_enabled: false,
						local_file_patterns: [],
						embedded_maximum_size: 1200,
						embedded_format: 'jpeg',
						external_maximum_size: 0,
						external_format: 'original',
						never_replace_with_smaller: true,
						use_edition_cover: false
					},
					organization: {
						rename_enabled: true,
						move_enabled: true,
						naming_script_id: 'ns-1',
						multi_disc_naming_script_id: null,
						path_rules: [],
						compatibility: {
							windows_compatible: true,
							replace_non_ascii: false,
							replace_spaces_with_underscores: false,
							separator_replacement: '_',
							maximum_component_length: 240,
							maximum_path_length: 4096,
							unicode_normalization: 'NFC',
							extension_case: 'preserve',
							windows_legacy_path_limit: false
						},
						move_sidecars: true,
						sidecar_patterns: []
					},
					enrichment: {
						lyrics: {
							enabled: false,
							write_plain: true,
							write_synced: true,
							preserve_existing: false,
							required: false
						},
						replaygain: {
							enabled: false,
							mode: 'preserve',
							album_aware: true,
							required: false
						}
					},
					identity: {
						automatic_edition_acceptance_enabled: false,
						unmatched_albums: 'skip'
					},
					notification: { refresh_external_servers: false }
				},
				naming_scripts: [
					{
						id: 'ns-1',
						name: 'Vinyl Layout',
						source: '{albumartist}/{year} - {album}/{track:02d} {title}.{ext}',
						revision: 'nr1',
						preset_origin: null,
						preset_version: null
					}
				],
				tagging_scripts: [
					{
						id: 'ts-1',
						name: 'Clean Comment',
						source: 'unset comment',
						revision: 'tr1',
						preset_origin: null,
						preset_version: null
					}
				],
				aspects: ['Rename files', 'Tagging scripts'],
				warnings: [
					{
						code: 'tagging_scripts',
						severity: 'warning',
						title: 'Runs custom tagging scripts',
						message: 'Review the script source before importing.'
					}
				],
				bundle_hash: 'abc123',
				settings_revision: 'set-rev-1'
			}
		});

		await renderWithQuery(RulesProfileSharingModal, {
			shareProfile: null,
			importOpen: true,
			settingsRevision: 'set-rev-1',
			onshareclose: vi.fn(),
			onimportclose: vi.fn(),
			onimported: vi.fn()
		});

		await page.getByRole('textbox', { name: 'Or paste a text code' }).fill('DNLP2:sample');
		await page.getByRole('button', { name: 'Review rule set' }).click();

		await expect.element(page.getByText(/Shared files aren't signed\./).first()).toBeVisible();
		await expect.element(page.getByRole('heading', { name: 'Naming scripts' })).toBeVisible();
		await expect.element(page.getByRole('heading', { name: 'Tagging scripts' })).toBeVisible();

		await page.getByText('Vinyl Layout').click();
		await expect
			.element(page.getByText('{albumartist}/{year} - {album}/{track:02d} {title}.{ext}'))
			.toBeVisible();

		await page.getByText('Clean Comment').click();
		await expect.element(page.getByText('unset comment')).toBeVisible();
	});
});

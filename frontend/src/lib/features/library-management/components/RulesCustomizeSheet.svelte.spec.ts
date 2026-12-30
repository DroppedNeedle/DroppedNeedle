import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';

import type {
	LibraryManagementProfile,
	ManagedFieldInfo,
	ManagementScriptSettings
} from '$lib/features/library-management/queries/types';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import {
	TEST_ALL_RELATIONSHIP_TYPES,
	TEST_DEFAULT_LOCAL_ARTWORK_PATTERNS,
	TEST_DEFAULT_SIDECAR_PATTERNS,
	testPresetCatalog
} from '$lib/test/libraryManagementTestFixtures';
import RulesCustomizeSheet from './RulesCustomizeSheet.svelte';

// Omit `normalize_tags`, `use_edition_cover`, `path_rules`, and `unmatched_albums`
// to match real Rust `skip_serializing_if` payloads.
const baseProfile = {
	id: 'prof-1',
	name: 'Names, folders and missing tags',
	description: 'Default rules',
	preset_origin: 'names_folders_and_missing_tags',
	preset_version: 1,
	revision: 'rev-1',
	metadata: {
		enabled: true,
		fields: [{ field: 'title', mode: 'fill_missing', clear_when_canonical_missing: false }],
		artist_credits: { standardization: 'credited', translate_names: false, preferred_locales: [] },
		relationships: { enabled: true, types: [...TEST_ALL_RELATIONSHIP_TYPES] },
		tagging_script_ids: [],
		preserve_fields: [],
		scrub_unmanaged_tags: false,
		preserve_embedded_art_during_scrub: true
	},
	genres: {
		enabled: true,
		mode: 'fill_missing',
		sources: ['musicbrainz', 'listenbrainz'],
		maximum_count: 5,
		musicbrainz_minimum_count: 1,
		listenbrainz_minimum_count: 1,
		listenbrainz_curated_only: true,
		canonicalize: true,
		allowlist: [],
		denylist: [],
		aliases: [],
		preferred_casing: [],
		write_primary_only_for_constrained_formats: false
	},
	artwork: {
		embedded_enabled: true,
		external_enabled: false,
		local_file_patterns: [...TEST_DEFAULT_LOCAL_ARTWORK_PATTERNS],
		embedded_maximum_size: 1200,
		embedded_format: 'jpeg',
		external_maximum_size: 0,
		external_format: 'original',
		never_replace_with_smaller: true
	},
	organization: {
		rename_enabled: true,
		move_enabled: true,
		naming_script_id: 'ns-1',
		multi_disc_naming_script_id: null,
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
		sidecar_patterns: [...TEST_DEFAULT_SIDECAR_PATTERNS]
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
		automatic_edition_acceptance_enabled: false
	},
	notification: { refresh_external_servers: false }
} as unknown as LibraryManagementProfile;

const namingScripts: ManagementScriptSettings[] = [
	{
		id: 'ns-1',
		name: 'Single disc',
		source: '{albumartist}/{album}/{track:02d} - {title}.{ext}',
		revision: 'r1',
		preset_origin: null,
		preset_version: null
	}
];

const NO_PREVIEW = { naming_fault: null, multi_disc_fault: null, rule_faults: [], samples: [] };

const managedFields: ManagedFieldInfo[] = [
	{
		name: 'title',
		label: 'Title',
		source: 'Track title',
		modes: ['disabled', 'replace', 'fill_missing'],
		clearable: true,
		mergeable: false
	}
];

const presets = testPresetCatalog(baseProfile.metadata.fields, { naming: 'ns-1', multiDisc: null });

describe('RulesCustomizeSheet', () => {
	it('hydrates omitted fields, manages ordered path rules, blocks blank validation, and applies changes', async () => {
		fakeApi({
			'POST /api/v3/settings/library/script-preview': {
				fault: null,
				samples: []
			},
			'POST /api/v3/settings/library/naming-rules-preview': NO_PREVIEW
		});

		const onapply = vi.fn();
		await renderWithQuery(RulesCustomizeSheet, {
			open: true,
			initialTab: 'naming',
			profile: baseProfile,
			namingScripts,
			taggingScripts: [],
			managedFields,
			presets,
			onapply
		});

		await expect.element(page.getByRole('heading', { name: 'Customize rules' })).toBeVisible();

		// Add two path rules, reorder them, then remove one.
		await page.getByRole('button', { name: 'Compilation', exact: true }).click();
		await page.getByRole('button', { name: 'Add rule' }).click();
		await page.getByRole('button', { name: 'Soundtrack', exact: true }).click();
		await expect.element(page.getByRole('button', { name: /^Rule 2: Soundtracks/ })).toBeVisible();

		await page.getByRole('button', { name: 'Move Soundtracks up' }).click();
		await page
			.getByRole('group', { name: 'Rule 2, Compilations' })
			.getByRole('button', { name: 'Remove rule' })
			.click();

		// Blank rule name disables Done with an inline validation alert.
		const labelInput = page.getByRole('textbox', { name: 'Name', exact: true });
		await labelInput.fill('');
		await expect.element(page.getByRole('button', { name: 'Done' })).toBeDisabled();
		await expect
			.element(page.getByText('Give every path rule a name, a condition and a path template.'))
			.toBeVisible();
		await labelInput.fill('Soundtracks');
		await expect.element(page.getByRole('button', { name: 'Done' })).toBeEnabled();

		// Switch to Tag rules tab: hydrated `unmatched_albums` starts at 'skip', `normalize_tags` false.
		await page.getByRole('tab', { name: 'Tag rules' }).click();
		await expect.element(page.getByText(/POPM/)).toBeVisible();
		const unmatchedSelect = page.getByRole('combobox', { name: 'Unmatched albums' });
		await expect.element(unmatchedSelect).toHaveValue('skip');
		await unmatchedSelect.selectOptions('local_tags');
		await page.getByRole('checkbox', { name: 'Repair tags' }).click();

		// Switch to Artwork tab: embedded is on, external is off, archive cover stays enabled!
		await page.getByRole('tab', { name: 'Artwork' }).click();
		const archiveToggle = page.getByRole('checkbox', { name: "Use edition's archive cover" });
		await expect.element(archiveToggle).toBeEnabled();
		await archiveToggle.click();

		await page.getByRole('button', { name: 'Done' }).click();

		expect(onapply).toHaveBeenCalledTimes(1);
		const applied = onapply.mock.calls[0][0] as { profile: LibraryManagementProfile };
		expect(applied.profile.organization.path_rules).toHaveLength(1);
		expect(applied.profile.organization.path_rules[0].label).toBe('Soundtracks');
		expect(applied.profile.identity.unmatched_albums).toBe('local_tags');
		expect(applied.profile.metadata.normalize_tags).toBe(true);
		expect(applied.profile.artwork.use_edition_cover).toBe(true);
	});

	it('resets Customize-sheet fields back to preset defaults on Reset to preset', async () => {
		fakeApi({
			'POST /api/v3/settings/library/script-preview': {
				fault: null,
				samples: []
			},
			'POST /api/v3/settings/library/naming-rules-preview': NO_PREVIEW
		});

		const onapply = vi.fn();
		await renderWithQuery(RulesCustomizeSheet, {
			open: true,
			initialTab: 'naming',
			profile: baseProfile,
			namingScripts,
			taggingScripts: [],
			managedFields,
			presets,
			onapply
		});

		await page.getByRole('button', { name: 'Live album', exact: true }).click();
		const rule = page.getByRole('button', { name: /^Rule 1: Live albums/ });
		await expect.element(rule).toBeVisible();

		await page.getByRole('button', { name: 'Reset to preset' }).click();
		await expect.element(rule).not.toBeInTheDocument();

		await page.getByRole('button', { name: 'Done' }).click();
		const applied = onapply.mock.calls[0][0] as { profile: LibraryManagementProfile };
		expect(applied.profile.organization.path_rules).toEqual([]);
	});

	it('confirms before discarding unsaved edits and caps artwork sizes at 20000', async () => {
		fakeApi({
			'POST /api/v3/settings/library/script-preview': {
				fault: null,
				samples: []
			},
			'POST /api/v3/settings/library/naming-rules-preview': NO_PREVIEW
		});

		const onapply = vi.fn();
		await renderWithQuery(RulesCustomizeSheet, {
			open: true,
			initialTab: 'artwork',
			profile: baseProfile,
			namingScripts,
			taggingScripts: [],
			managedFields,
			presets,
			onapply
		});

		await expect
			.element(page.getByRole('spinbutton', { name: 'Embedded maximum size (px)' }))
			.toHaveAttribute('max', '20000');
		await expect
			.element(page.getByRole('spinbutton', { name: 'Folder cover maximum size (px)' }))
			.toHaveAttribute('max', '20000');

		await page.getByRole('tab', { name: 'Tag rules' }).click();
		const signalToggle = page.getByRole('checkbox', {
			name: 'Send refresh signal for this rule set'
		});
		await expect.element(signalToggle).toBeVisible();
		await signalToggle.click();

		await page.getByRole('button', { name: 'Cancel' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Discard your rule changes?' }))
			.toBeVisible();

		await page.getByRole('button', { name: 'Keep editing' }).click();
		await expect.element(page.getByRole('heading', { name: 'Customize rules' })).toBeVisible();

		await page.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Discard changes' }).click();
		expect(onapply).not.toHaveBeenCalled();
	});
});

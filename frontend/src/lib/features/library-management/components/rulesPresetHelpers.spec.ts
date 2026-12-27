import { describe, expect, it } from 'vitest';

import type {
	LibraryManagementProfile,
	ManagementScriptSettings
} from '$lib/features/library-management/queries/types';
import { testPresetCatalog } from '$lib/test/libraryManagementTestFixtures';
import {
	activePresets,
	applyPresetToProfile,
	copyPresetGroup,
	countDiffsAgainstPreset,
	describePresetMatch,
	findPresetByOrigin,
	groupDiffers,
	hydrateProfile
} from './rulesPresetHelpers';

const namingScripts: ManagementScriptSettings[] = [
	{
		id: 'script-1',
		name: 'Single disc',
		source: '{albumartist}/{album}/{track:02d} - {title}.{ext}',
		revision: 'ns-1',
		preset_origin: null,
		preset_version: null
	}
];

describe('rulesPresetHelpers', () => {
	it('filters active vs legacy presets and looks up any tracked origin', () => {
		const catalog = testPresetCatalog(undefined, { naming: 'script-1', multiDisc: null });
		expect(catalog).toHaveLength(6);
		expect(activePresets(catalog).map((preset) => preset.origin)).toEqual([
			'names_and_folders',
			'names_folders_and_missing_tags',
			'tag_files_only',
			'everything'
		]);
		expect(findPresetByOrigin(catalog, 'picard_style_organizer')?.legacy).toBe(true);
		expect(findPresetByOrigin(catalog, 'unknown')).toBeNull();
		expect(findPresetByOrigin(catalog, null)).toBeNull();
	});

	it('hydrates omitted Rust skip_serializing_if fields without phantom diffs', () => {
		const catalog = testPresetCatalog(undefined, { naming: 'script-1', multiDisc: null });
		const missingTags = findPresetByOrigin(catalog, 'names_folders_and_missing_tags')!;
		// Strip fields Rust omits via skip_serializing_if on default values.
		const wireProfile = structuredClone(missingTags.profile) as unknown as Record<string, unknown>;
		delete (wireProfile.metadata as Record<string, unknown>).normalize_tags;
		delete (wireProfile.genres as Record<string, unknown>).collapse_subgenres;
		delete (wireProfile.genres as Record<string, unknown>).casing;
		delete (wireProfile.artwork as Record<string, unknown>).use_edition_cover;
		delete (wireProfile.organization as Record<string, unknown>).path_rules;
		delete (wireProfile.identity as Record<string, unknown>).unmatched_albums;

		const hydrated = hydrateProfile(wireProfile as unknown as LibraryManagementProfile);
		expect(hydrated.metadata.normalize_tags).toBe(false);
		expect(hydrated.genres.collapse_subgenres).toBe(false);
		expect(hydrated.genres.casing).toBe('vocabulary');
		expect(hydrated.artwork.use_edition_cover).toBe(false);
		expect(hydrated.organization.path_rules).toEqual([]);
		expect(hydrated.identity.unmatched_albums).toBe('skip');

		const match = describePresetMatch(hydrated, catalog, namingScripts);
		expect(match).toEqual({
			selectedPreset: 'names_folders_and_missing_tags',
			baseOrigin: 'names_folders_and_missing_tags',
			baseLabel: 'Names, folders and missing tags',
			changeCount: 0,
			isLegacy: false
		});
	});

	it('applies a server preset while preserving profile identity and unknown script IDs', () => {
		const catalog = testPresetCatalog(undefined, {
			naming: 'server-script-missing',
			multiDisc: 'server-multi-missing'
		});
		const everything = findPresetByOrigin(catalog, 'everything')!;
		const target = structuredClone(findPresetByOrigin(catalog, 'names_and_folders')!.profile);
		target.id = 'custom-id';
		target.name = 'My Rules';
		target.preset_origin = null;
		target.organization.naming_script_id = 'script-1';
		target.organization.multi_disc_naming_script_id = null;

		applyPresetToProfile(target, everything.profile, namingScripts);

		expect(target.id).toBe('custom-id');
		expect(target.name).toBe('My Rules');
		expect(target.preset_origin).toBeNull();
		// Script IDs not present in namingScripts are preserved instead of broken.
		expect(target.organization.naming_script_id).toBe('script-1');
		expect(target.organization.multi_disc_naming_script_id).toBeNull();
		expect(target.enrichment.lyrics.enabled).toBe(true);
		expect(target.artwork.use_edition_cover).toBe(true);
		expect(countDiffsAgainstPreset(target, everything.profile, namingScripts)).toBe(0);
	});

	it('classifies tracked legacy presets, custom profiles, and per-group reset/copy', () => {
		const catalog = testPresetCatalog(undefined, { naming: 'script-1', multiDisc: null });
		expect(describePresetMatch(catalog[0].profile, [], namingScripts)).toBeNull();

		const picard = structuredClone(findPresetByOrigin(catalog, 'picard_style_organizer')!.profile);
		const legacyMatch = describePresetMatch(picard, catalog, namingScripts);
		expect(legacyMatch).toEqual({
			selectedPreset: null,
			baseOrigin: 'picard_style_organizer',
			baseLabel: 'Picard-style Organizer',
			changeCount: 0,
			isLegacy: true
		});

		const custom = structuredClone(findPresetByOrigin(catalog, 'tag_files_only')!.profile);
		custom.preset_origin = null;
		custom.artwork.use_edition_cover = true;
		const customMatch = describePresetMatch(custom, catalog, namingScripts);
		expect(customMatch).toEqual({
			selectedPreset: null,
			baseOrigin: 'tag_files_only',
			baseLabel: 'Tag files only',
			changeCount: 1,
			isLegacy: false
		});

		const tagOnlyPreset = findPresetByOrigin(catalog, 'tag_files_only')!.profile;
		expect(groupDiffers(custom, tagOnlyPreset, 'artwork')).toBe(true);
		expect(groupDiffers(custom, tagOnlyPreset, 'genres')).toBe(false);
		copyPresetGroup(custom, tagOnlyPreset, 'artwork');
		expect(groupDiffers(custom, tagOnlyPreset, 'artwork')).toBe(false);
	});
});

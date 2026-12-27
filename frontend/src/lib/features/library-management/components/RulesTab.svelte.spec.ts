import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';

import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import type {
	LibraryManagementProfile,
	LibraryManagementSettings,
	LibraryManagementSettingsResponse,
	ManagementSampleReceiptResponse
} from '$lib/features/library-management/queries/types';
import type { EditionPreferences } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type FakeRoutes } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { hasUnsavedSettings } from '$lib/ui/settingsSection.svelte';
import {
	TEST_ALL_RELATIONSHIP_TYPES,
	TEST_DEFAULT_LOCAL_ARTWORK_PATTERNS,
	TEST_DEFAULT_RELATIONSHIP_TYPES,
	TEST_DEFAULT_SIDECAR_PATTERNS,
	testPresetCatalog
} from '$lib/test/libraryManagementTestFixtures';
import RulesTab from './RulesTab.svelte';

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

function makeProfile(
	id: string,
	name: string,
	origin: string | null,
	overrides: Partial<LibraryManagementProfile> = {}
): LibraryManagementProfile {
	const isNamesOnly = origin === 'names_and_folders';
	const fieldMode = isNamesOnly ? 'disabled' : 'fill_missing';
	// Intentionally omit `normalize_tags`, `use_edition_cover`, `path_rules`, and
	// `unmatched_albums` just like Rust `skip_serializing_if` does on default values.
	const profile = {
		id,
		name,
		description: `${name} rules`,
		preset_origin: origin,
		preset_version: origin ? 1 : null,
		revision: `rev-${id}`,
		metadata: {
			enabled: !isNamesOnly,
			fields: [
				{ field: 'title', mode: fieldMode, clear_when_canonical_missing: false },
				{ field: 'album', mode: fieldMode, clear_when_canonical_missing: false },
				{ field: 'acoustid_id', mode: fieldMode, clear_when_canonical_missing: false },
				{ field: 'acoustid_fingerprint', mode: fieldMode, clear_when_canonical_missing: false }
			],
			artist_credits: {
				standardization: 'credited',
				translate_names: false,
				preferred_locales: []
			},
			relationships: {
				enabled: true,
				types: isNamesOnly ? [...TEST_DEFAULT_RELATIONSHIP_TYPES] : [...TEST_ALL_RELATIONSHIP_TYPES]
			},
			tagging_script_ids: [],
			preserve_fields: [],
			scrub_unmanaged_tags: false,
			preserve_embedded_art_during_scrub: true
		},
		genres: {
			enabled: !isNamesOnly,
			mode: isNamesOnly ? 'replace' : 'fill_missing',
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
			embedded_enabled: !isNamesOnly,
			external_enabled: !isNamesOnly,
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
			naming_script_id: 'script-1',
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
		notification: { refresh_external_servers: false },
		...overrides
	};
	return profile as unknown as LibraryManagementProfile;
}

function makeSettingsResponse(defaultProfileId = 'prof-safe'): LibraryManagementSettingsResponse {
	const safeDefault = makeProfile(
		'prof-safe',
		'Names, folders and missing tags',
		'names_folders_and_missing_tags'
	);
	const namesOnly = makeProfile('prof-names', 'Names and folders', 'names_and_folders');
	const assignment = {
		root_id: 'root-music',
		profile_id: null,
		overrides: null,
		enabled: true,
		automatic_acquisitions: false,
		automatic_drop_imports: false,
		automatic_scan_discovered: false,
		automatic_custom_editions: false,
		activation_profile_revision: null,
		activation_naming_policy_revision: null,
		activation_policy_revision: null,
		activation_settings_revision: null,
		activation_preview_token: null,
		activation_preview_hash: null,
		activation_confirmed_at: null
		// `activation_confirmed_by` intentionally omitted like Rust `skip_serializing_if`
	};
	return {
		schema_version: 1,
		preset_catalog_version: 3,
		settings_revision: 'set-rev-1',
		default_profile_id: defaultProfileId,
		profiles: [namesOnly, safeDefault],
		naming_scripts: [
			{
				id: 'script-1',
				name: 'Picard-style: single disc',
				source: '{albumartist}/{album}/{track:02d} - {title}.{ext}',
				revision: 'ns-1',
				preset_origin: 'picard_style_organizer',
				preset_version: 6
			}
		],
		tagging_scripts: [],
		root_assignments: [assignment as LibraryManagementSettingsResponse['root_assignments'][number]],
		preview_retention_hours: 24,
		undo_retention_days: 90,
		recycle_retention_days: 30,
		recycle_bin_path: '',
		external_refresh: {
			enabled: false,
			jellyfin_enabled: false,
			plex_enabled: false,
			navidrome_enabled: false
		},
		managed_fields: [
			{
				name: 'title',
				label: 'Title',
				source: 'Track title',
				modes: ['disabled', 'replace', 'fill_missing'],
				clearable: true,
				mergeable: false
			}
		],
		recycle_bin_warning: null,
		settings_unreadable: false,
		organize_job_id: null,
		presets: testPresetCatalog(safeDefault.metadata.fields, {
			naming: 'script-1',
			multiDisc: null
		})
	};
}

function makeSampleReceipt(): ManagementSampleReceiptResponse {
	return {
		album_title: 'OK Computer',
		artist_name: 'Radiohead',
		year: 1997,
		album_has_cover: true,
		track_count: 12,
		local_album_id: 'alb-1',
		is_synthetic: false,
		naming_and_paths: {
			rename_enabled: true,
			move_enabled: true,
			changed_track_count: 12,
			samples: [
				{
					before_relative_path: 'unsorted/01 airbag.flac',
					after_relative_path: 'Radiohead/OK Computer/01 - Airbag.flac',
					changed: true
				}
			]
		},
		sidecars: { enabled: true, moves: [] },
		tags: {
			enabled: true,
			normalize_tags: false,
			changed_track_count: 12,
			scrubbed_tag_count: 0,
			sample_changes: [{ field: 'date', before: [], after: ['1997'] }]
		},
		genres: { enabled: true, sources: ['musicbrainz'], sample_values: [], deferred: true },
		identity_and_credits: {
			credits_enabled: true,
			acoustid_enabled: true,
			changed_fields: [],
			deferred: true
		},
		lyrics: { enabled: false, changed_track_count: 0, generated_paths: [], deferred: false },
		replaygain: { enabled: false, changed_track_count: 0, deferred: false },
		embedded_artwork: { enabled: true, changed_track_count: 12, deferred: false },
		external_cover: { enabled: true, generated_paths: ['cover.jpg'], deferred: false },
		will_fetch_on_apply: ['genres'],
		warnings: [],
		blockers: []
	};
}

function makeEditionPrefs(manageUnconfirmed = false): EditionPreferences {
	return {
		avoid_types: ['live', 'compilation'],
		status_order: ['official'],
		format_order: ['digital media', 'cd'],
		countries: ['GB'],
		date: 'earliest',
		version: 'standard',
		manage_unconfirmed: manageUnconfirmed
	};
}

function baseHandlers(
	settings: LibraryManagementSettingsResponse,
	manageUnconfirmed = false
): FakeRoutes {
	return {
		'GET /api/v3/settings/library-management': settings,
		'GET /api/v3/settings/edition-preferences': makeEditionPrefs(manageUnconfirmed),
		'GET /api/v3/settings/library-management/activation-health': {
			stale_root_ids: [],
			blocked_root_ids: [],
			blocked_reason: null
		},
		'GET /api/v3/settings/library-management/placement': {
			roots: [{ root_id: 'root-music', mode: 'link' }]
		},
		'GET /api/v3/library/management/overview': {
			total_albums: 100,
			matched_albums: 95,
			needs_identification_albums: 5,
			organized_albums: 80,
			waiting_clean_albums: 15,
			needs_call_albums: 5,
			stale_rules_albums: 0,
			excluded_albums: 0,
			active_job: null,
			recent_undoable_apply: null,
			roots: [
				{
					root_id: 'root-music',
					name: 'Music',
					policy: 'automatic',
					enabled: true,
					activation_state: 'off',
					assigned_profile_id: settings.default_profile_id,
					organized_albums: 80,
					stale_rules_albums: 0,
					waiting_clean_albums: 15,
					needs_call_albums: 5
				}
			]
		},
		'GET /api/v3/library/albums': { items: [], next: null, total: 0 },
		'GET /api/v3/settings/library-management/profiles/{profile_id}/preset-diff': (req) => {
			const profile =
				settings.profiles.find((item) => item.id === req.params.profile_id) ?? settings.profiles[0];
			return {
				profile_id: profile.id,
				preset_origin: profile.preset_origin,
				preset_version: profile.preset_version,
				differs: false,
				changed_groups: [],
				version_upgrade_groups: [],
				preset_profile: profile.preset_origin ? profile : null
			};
		},
		'POST /api/v3/library/management/preview-sample': makeSampleReceipt(),
		'POST /api/v3/settings/library-management/classify-drift': (req) => {
			const body = req.body as { settings: LibraryManagementSettings };
			const widened = body.settings.root_assignments
				.filter((next) => {
					const nextAuto =
						next.enabled &&
						(next.automatic_acquisitions ||
							next.automatic_drop_imports ||
							next.automatic_scan_discovered);
					if (!nextAuto) return false;
					const prev = settings.root_assignments.find((item) => item.root_id === next.root_id);
					const prevAuto = Boolean(
						prev &&
						prev.enabled &&
						(prev.automatic_acquisitions ||
							prev.automatic_drop_imports ||
							prev.automatic_scan_discovered)
					);
					return !prevAuto;
				})
				.map((item) => item.root_id);
			return {
				current_settings_revision: settings.settings_revision,
				stale: false,
				widened_root_ids: widened,
				roots: widened.map((root_id) => ({ root_id, drift: 'widening' as const }))
			};
		}
	};
}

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

describe('RulesTab', () => {
	it('hydrates omitted backend fields with zero dirty state on initial load, restores retention & media refresh, and keeps decoupled archive cover', async () => {
		const settings = makeSettingsResponse();
		fakeApi(baseHandlers(settings));

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		await expect
			.element(page.getByText('Names, folders and missing tags (Recommended)'))
			.toBeVisible();
		await expect.element(page.getByText('OK Computer').first()).toBeVisible();

		// Omitted backend fields must NOT mark the form dirty on initial load.
		const saveButton = page.getByRole('button', { name: 'Save rules' });
		await expect.element(saveButton).toBeDisabled();
		expect(hasUnsavedSettings()).toBe(false);

		// Up-to-date built-in preset shows zero preset-update UI.
		await expect
			.element(page.getByRole('button', { name: 'Updated preset available' }))
			.not.toBeInTheDocument();

		// Retention folds into one summary line until opened.
		await expect
			.element(page.getByText('Undo 90 days · Previews 24h · Bin 30 days', { exact: true }))
			.toBeVisible();
		await page.getByText('History and recycle bin').click();
		const retentionInput = page.getByRole('spinbutton', { name: 'Keep previews (hours)' });
		await expect.element(retentionInput).toBeVisible();
		await expect.element(retentionInput).toHaveAttribute('max', '168');
		const refreshToggle = page.getByRole('switch', { name: 'Media server refresh' });
		await refreshToggle.click();
		await expect
			.element(
				page.getByRole('checkbox', {
					name: 'Refresh for rule set "Names, folders and missing tags"'
				})
			)
			.toBeVisible();
		await expect.element(page.getByRole('checkbox', { name: 'Plex' })).toBeVisible();
		await expect.element(page.getByRole('checkbox', { name: 'Jellyfin' })).toBeVisible();
		await expect.element(page.getByRole('checkbox', { name: 'Navidrome' })).toBeVisible();
		await refreshToggle.click();
		await expect.element(saveButton).toBeDisabled();

		// Decoupled archive cover: turning off external cover keeps it enabled while embedded cover is on.
		const externalToggle = page.getByRole('checkbox', { name: 'Save cover image beside tracks' });
		const embeddedToggle = page.getByRole('checkbox', { name: 'Embed cover art' });
		const archiveCoverToggle = page.getByRole('checkbox', { name: "Use edition's archive cover" });

		await externalToggle.click();
		await expect.element(archiveCoverToggle).toBeEnabled();
		await expect.element(page.getByText(/Based on Names, folders and missing tags/)).toBeVisible();

		await embeddedToggle.click();
		await expect.element(archiveCoverToggle).toBeDisabled();
	});

	it('activates managed fields to fill_missing when turning Write tags ON from Names and folders', async () => {
		let savedRequest: { settings: LibraryManagementSettings } | null = null;
		const settings = makeSettingsResponse('prof-names');

		fakeApi({
			...baseHandlers(settings),
			'POST /api/v3/settings/library-management/validate': {
				affected_root_ids: [],
				classification: 'harmless',
				current_settings_revision: 'set-rev-1',
				preview_required: false,
				proposed_settings_revision: 'prop-1',
				reasons: [],
				stale: false
			},
			'POST /api/v3/settings/library-management/impact': {
				affected_root_ids: [],
				classification: 'harmless',
				current_settings_revision: 'set-rev-1',
				preview_required: false,
				proposed_settings_revision: 'prop-1',
				reasons: [],
				stale: false
			},
			'PUT /api/v3/settings/library-management': (req) => {
				savedRequest = req.body as { settings: LibraryManagementSettings };
				return {
					...settings,
					...savedRequest.settings,
					settings_revision: 'set-rev-2'
				};
			}
		});

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		// Credits & AcoustID is disabled while Write tags is off on Names and folders.
		await expect.element(page.getByRole('checkbox', { name: 'Credits & AcoustID' })).toBeDisabled();

		await page.getByRole('checkbox', { name: 'Write tags' }).click();
		await page.getByRole('button', { name: 'Save rules' }).click();

		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(savedRequest).not.toBeNull();
		const savedNamesProfile = savedRequest!.settings.profiles.find((p) => p.id === 'prof-names');
		expect(savedNamesProfile?.metadata.enabled).toBe(true);
		const titleField = savedNamesProfile?.metadata.fields.find((f) => f.field === 'title');
		expect(titleField?.mode).toBe('fill_missing');
	});

	it('guards unsaved manage_unconfirmed edits, discards both stores cleanly, and saves only EditionPreferences', async () => {
		let savedEditionBody: EditionPreferences | null = null;
		let currentEditionPrefs = makeEditionPrefs(false);
		let managementPutCalls = 0;

		fakeApi({
			...baseHandlers(makeSettingsResponse()),
			'GET /api/v3/settings/edition-preferences': () => currentEditionPrefs,
			'PUT /api/v3/settings/edition-preferences': (req) => {
				savedEditionBody = req.body as EditionPreferences;
				currentEditionPrefs = savedEditionBody;
				return savedEditionBody;
			},
			'PUT /api/v3/settings/library-management': () => {
				managementPutCalls += 1;
				return makeSettingsResponse();
			}
		});

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		const bestGuessToggle = page.getByRole('checkbox', {
			name: 'Also organize best-guess matches'
		});
		await bestGuessToggle.click();

		// UnsavedChangesGuard sees edition-only edits.
		expect(hasUnsavedSettings()).toBe(true);

		// Discard resets edition toggle cleanly.
		await page.getByRole('button', { name: 'Discard' }).click();
		expect(hasUnsavedSettings()).toBe(false);
		await expect.element(bestGuessToggle).not.toBeChecked();

		// Flip again and save: only EditionPreferences is written, preserving other fields.
		await bestGuessToggle.click();
		const saveButton = page.getByRole('button', { name: 'Save rules' });
		await expect.element(saveButton).toBeEnabled();
		await saveButton.click();

		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(managementPutCalls).toBe(0);
		expect(savedEditionBody).toEqual({
			...makeEditionPrefs(true),
			countries: ['GB']
		});
	});

	it('guards the last automatic trigger, runs impact before Sample Check, and adopts saved state atomically on confirm', async () => {
		const initial = makeSettingsResponse();
		let impactCalls = 0;

		fakeApi({
			...baseHandlers(initial),
			'POST /api/v3/settings/library-management/validate': {
				affected_root_ids: ['root-music'],
				classification: 'destructive',
				current_settings_revision: 'set-rev-1',
				preview_required: true,
				proposed_settings_revision: 'prop-1',
				reasons: ['Automation widens on Music'],
				stale: false
			},
			'POST /api/v3/settings/library-management/impact': () => {
				impactCalls += 1;
				return {
					affected_root_ids: ['root-music'],
					classification: 'destructive',
					current_settings_revision: 'set-rev-1',
					preview_required: true,
					proposed_settings_revision: 'prop-1',
					reasons: ['Automation widens on Music'],
					stale: false
				};
			},
			'POST /api/v3/settings/library-management/activation/preflight': {
				root_id: 'root-music',
				preflight_token: 'pf-tok-1',
				proposed_settings_revision: 'prop-1',
				profile_revision: 'prof-rev-1',
				naming_revision: 'nam-rev-1',
				root_policy_revision: 'rpol-1',
				expires_at: Date.now() / 1000 + 600,
				total_root_albums: 50,
				waiting_unorganized_albums: 0,
				sampled_albums: []
			},
			'POST /api/v3/settings/library-management/activation-confirmations': (req) => {
				const body = req.body as { settings: LibraryManagementSettingsResponse };
				return {
					...initial,
					...body.settings,
					settings_revision: 'set-rev-2'
				};
			}
		});

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		await page.getByRole('switch', { name: 'Automatic organizing' }).click();

		// Unticking down to 1 trigger disables the last remaining checked trigger instead of flipping mode.
		await page.getByRole('checkbox', { name: 'Import folder and uploads' }).click();
		await expect.element(page.getByRole('checkbox', { name: 'New downloads' })).toBeDisabled();
		await expect.element(page.getByText('Keep one trigger on.')).toBeVisible();

		const reviewButton = page.getByRole('button', { name: 'Review and turn on' });
		await expect.element(reviewButton).toBeVisible();
		await reviewButton.click();

		expect(impactCalls).toBe(1);
		await expect.element(page.getByRole('heading', { name: 'Review and turn on' })).toBeVisible();

		await page.getByRole('button', { name: 'Turn on automatic management' }).click();

		// After Sample Check confirms, accept(saved) updates saved + draft atomically -> clean SaveBar!
		await expect.element(page.getByRole('button', { name: 'Save rules' })).toBeDisabled();
		expect(hasUnsavedSettings()).toBe(false);
	});

	it('reviews built-in preset updates, resets a section, and bumps preset_version on save', async () => {
		const initial = makeSettingsResponse();
		const updatedPreset = makeProfile(
			'prof-safe',
			'Names, folders and missing tags',
			'names_folders_and_missing_tags',
			{
				preset_version: 2,
				genres: {
					...initial.profiles[1].genres,
					maximum_count: 8
				}
			}
		);
		let savedRequest: { settings: LibraryManagementSettings } | null = null;

		fakeApi({
			...baseHandlers(initial),
			'GET /api/v3/settings/library-management/profiles/{profile_id}/preset-diff': {
				profile_id: 'prof-safe',
				preset_origin: 'names_folders_and_missing_tags',
				preset_version: 1,
				differs: true,
				changed_groups: ['genres'],
				version_upgrade_groups: ['genres'],
				preset_profile: updatedPreset
			},
			'POST /api/v3/settings/library-management/validate': {
				affected_root_ids: [],
				classification: 'harmless',
				current_settings_revision: 'set-rev-1',
				preview_required: false,
				proposed_settings_revision: 'prop-1',
				reasons: [],
				stale: false
			},
			'POST /api/v3/settings/library-management/impact': {
				affected_root_ids: [],
				classification: 'harmless',
				current_settings_revision: 'set-rev-1',
				preview_required: false,
				proposed_settings_revision: 'prop-1',
				reasons: [],
				stale: false
			},
			'PUT /api/v3/settings/library-management': (req) => {
				savedRequest = req.body as { settings: LibraryManagementSettings };
				return {
					...initial,
					...savedRequest.settings,
					settings_revision: 'set-rev-2'
				};
			}
		});

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		const updateButton = page.getByRole('button', { name: 'Updated preset available' });
		await expect.element(updateButton).toBeVisible();
		await updateButton.click();

		await expect
			.element(page.getByRole('heading', { name: 'Updated preset available' }))
			.toBeVisible();
		await expect.element(page.getByText('Preset update')).toBeVisible();

		await page.getByRole('button', { name: 'Reset section' }).click();
		await expect.element(page.getByText('Up to date', { exact: true })).toBeVisible();

		await page.getByRole('button', { name: 'Update rule set' }).click();
		await page.getByRole('button', { name: 'Save rules' }).click();

		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(savedRequest).not.toBeNull();
		const savedSafe = savedRequest!.settings.profiles.find((p) => p.id === 'prof-safe');
		expect(savedSafe?.preset_version).toBe(2);
		expect(savedSafe?.genres.maximum_count).toBe(8);
	});

	it('opens ActivationSampleSheet when PUT refuses with ACTIVATION_CONFIRMATION_REQUIRED', async () => {
		const initial = makeSettingsResponse();
		initial.root_assignments[0] = {
			...initial.root_assignments[0],
			automatic_acquisitions: true,
			activation_confirmed_at: 1761955200
		};

		fakeApi({
			...baseHandlers(initial),
			'POST /api/v3/settings/library-management/validate': {
				affected_root_ids: [],
				classification: 'harmless',
				current_settings_revision: 'set-rev-1',
				preview_required: false,
				proposed_settings_revision: 'prop-1',
				reasons: [],
				stale: false
			},
			'POST /api/v3/settings/library-management/impact': {
				affected_root_ids: [],
				classification: 'harmless',
				current_settings_revision: 'set-rev-1',
				preview_required: false,
				proposed_settings_revision: 'prop-1',
				reasons: [],
				stale: false
			},
			'PUT /api/v3/settings/library-management': () =>
				apiError(
					400,
					'ACTIVATION_CONFIRMATION_REQUIRED',
					'Confirm the sample check before saving.'
				),
			'POST /api/v3/settings/library-management/activation/preflight': {
				root_id: 'root-music',
				preflight_token: 'pf-tok-fallback',
				proposed_settings_revision: 'prop-1',
				profile_revision: 'prof-rev-1',
				naming_revision: 'nam-rev-1',
				root_policy_revision: 'rpol-1',
				expires_at: Date.now() / 1000 + 600,
				total_root_albums: 50,
				waiting_unorganized_albums: 0,
				sampled_albums: []
			}
		});

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		// Narrowing/harmless change on the form that passes validate+impact, then PUT refuses.
		await page.getByRole('checkbox', { name: 'Embed cover art' }).click();
		await page.getByRole('button', { name: 'Save rules' }).click();

		await expect.element(page.getByRole('heading', { name: 'Review and turn on' })).toBeVisible();
	});

	it('leaves a folder the library no longer has out of the Sample Check and saves', async () => {
		const initial = makeSettingsResponse();
		// Start with embedded art off so clicking the checkbox widens the default rule set.
		initial.profiles[1].artwork.embedded_enabled = false;
		const music = initial.root_assignments[0];
		// The leftover of a removed folder: automatic, with a dry run of its own.
		initial.root_assignments = [
			music,
			{
				...music,
				root_id: 'root-gone',
				automatic_acquisitions: true,
				activation_confirmed_at: 1761955200
			}
		];
		const impact = {
			affected_root_ids: ['root-gone'],
			classification: 'destructive',
			current_settings_revision: 'set-rev-1',
			preview_required: true,
			proposed_settings_revision: 'prop-1',
			reasons: [],
			stale: false
		};
		let saves = 0;

		fakeApi({
			...baseHandlers(initial),
			'POST /api/v3/settings/library-management/validate': impact,
			'POST /api/v3/settings/library-management/impact': impact,
			'PUT /api/v3/settings/library-management': (req) => {
				saves += 1;
				const body = req.body as { settings: LibraryManagementSettingsResponse };
				return { ...initial, ...body.settings, settings_revision: 'set-rev-2' };
			}
		});

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		await page.getByRole('checkbox', { name: 'Embed cover art' }).click();
		await page.getByRole('button', { name: 'Save rules' }).click();

		await expect.poll(() => saves).toBe(1);
		await expect
			.element(page.getByRole('heading', { name: 'Review and turn on' }))
			.not.toBeInTheDocument();
	});

	it('keeps Rules clean after importing a rule set when there were no unsaved edits', async () => {
		const initial = makeSettingsResponse();
		const importedProfile = makeProfile('prof-imported', 'Imported Lossless', null);

		fakeApi({
			...baseHandlers(initial),
			'POST /api/v3/settings/library-management/profile-imports/preview': {
				profile: importedProfile,
				naming_scripts: [],
				tagging_scripts: [],
				aspects: ['Rename files', 'Move into folders'],
				warnings: [],
				bundle_hash: 'hash-1',
				settings_revision: 'set-rev-1'
			},
			'POST /api/v3/settings/library-management/profile-imports': {
				profile: importedProfile,
				naming_scripts: [],
				tagging_scripts: [],
				settings_revision: 'set-rev-2'
			}
		});

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		const saveButton = page.getByRole('button', { name: 'Save rules' });
		await expect.element(saveButton).toBeDisabled();

		await page.getByLabelText('Rule set actions').click();
		await page.getByRole('menuitem', { name: 'Import rule set' }).click();

		await page.getByRole('textbox', { name: 'Or paste a text code' }).fill('DNLP2:sample');
		await page.getByRole('button', { name: 'Review rule set' }).click();
		await page.getByRole('button', { name: 'Import rule set' }).click();

		// Imported profile is selected, and SaveBar stays clean (not dirty).
		await expect.element(saveButton).toBeDisabled();
		expect(hasUnsavedSettings()).toBe(false);
	});
	it('puts back the chosen triggers when automatic organizing goes off and on in one edit', async () => {
		fakeApi(baseHandlers(makeSettingsResponse()));

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		const automatic = page.getByRole('switch', { name: 'Automatic organizing' });
		await expect.element(page.getByText('Off - organized only when you ask.')).toBeVisible();
		await automatic.click();

		await page.getByRole('checkbox', { name: 'New scanned albums' }).click();
		await page.getByRole('checkbox', { name: 'New downloads' }).click();
		await page.getByRole('checkbox', { name: 'Include custom editions' }).click();

		await automatic.click();
		await expect
			.element(page.getByRole('checkbox', { name: 'New scanned albums' }))
			.not.toBeInTheDocument();
		await automatic.click();

		await expect.element(page.getByRole('checkbox', { name: 'New downloads' })).not.toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Import folder and uploads' }))
			.toBeChecked();
		await expect.element(page.getByRole('checkbox', { name: 'New scanned albums' })).toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Include custom editions' }))
			.toBeChecked();
		await expect.element(page.getByRole('button', { name: 'Review and turn on' })).toBeVisible();

		const organize = page.getByRole('checkbox', { name: 'Let DroppedNeedle organize this folder' });
		await organize.click();
		await expect.element(automatic).toBeDisabled();
		await organize.click();
		await expect.element(automatic).toBeChecked();
		await expect.element(page.getByRole('checkbox', { name: 'New scanned albums' })).toBeChecked();
	});

	it('turns automatic organizing on and off for every organized folder and leaves hands-off ones alone', async () => {
		const roots: LibraryRootSettings[] = [
			testRoots[0],
			{
				id: 'root-classical',
				label: 'Classical',
				path: '/classical',
				policy: 'automatic',
				rules: []
			},
			{ id: 'root-archive', label: 'Archive', path: '/archive', policy: 'automatic', rules: [] }
		];
		const settings = makeSettingsResponse();
		const music = settings.root_assignments[0];
		settings.root_assignments = [
			music,
			{ ...music, root_id: 'root-classical' },
			{ ...music, root_id: 'root-archive', enabled: false }
		];
		fakeApi(baseHandlers(settings));

		await renderWithQuery(RulesTab, { roots, policyRevision: 'pol-1' });

		const automatic = page.getByRole('switch', { name: 'Automatic organizing' });
		await expect.element(page.getByText('Off - organized only when you ask.')).toBeVisible();
		await automatic.click();

		const musicSwitch = page.getByRole('checkbox', { name: 'Music', exact: true });
		const classicalSwitch = page.getByRole('checkbox', { name: 'Classical', exact: true });
		await expect.element(musicSwitch).toBeChecked();
		await expect.element(classicalSwitch).toBeChecked();
		await expect.element(page.getByText('Left alone: Archive')).toBeVisible();

		await classicalSwitch.click();
		await expect.element(page.getByText('1 of 2 folders')).toBeVisible();
		await expect.element(automatic).toBeChecked();
		await expect.element(musicSwitch).toBeDisabled();
		await expect
			.element(page.getByText('Keep one on, or turn automatic organizing off.'))
			.toBeVisible();

		await automatic.click();
		await expect.element(musicSwitch).not.toBeInTheDocument();
		await expect.element(page.getByText('Off - organized only when you ask.')).toBeVisible();

		await automatic.click();
		await expect.element(page.getByText('1 of 2 folders')).toBeVisible();
		await expect.element(musicSwitch).toBeChecked();
		await expect.element(classicalSwitch).not.toBeChecked();
	});

	it('keeps automatic organizing off for a folder organized again after it was turned off', async () => {
		const roots: LibraryRootSettings[] = [
			testRoots[0],
			{
				id: 'root-classical',
				label: 'Classical',
				path: '/classical',
				policy: 'automatic',
				rules: []
			}
		];
		const settings = makeSettingsResponse();
		const music = settings.root_assignments[0];
		settings.root_assignments = [music, { ...music, root_id: 'root-classical' }];
		fakeApi(baseHandlers(settings));

		await renderWithQuery(RulesTab, { roots, policyRevision: 'pol-1' });

		const automatic = page.getByRole('switch', { name: 'Automatic organizing' });
		await automatic.click();
		const organizeMusic = page
			.getByRole('article', { name: 'Music' })
			.getByRole('checkbox', { name: 'Let DroppedNeedle organize this folder' });
		await organizeMusic.click();
		await expect.element(automatic).toBeChecked();

		await automatic.click();
		await organizeMusic.click();

		await expect.element(organizeMusic).toBeChecked();
		await expect.element(automatic).not.toBeChecked();
		await expect.element(page.getByText('Off - organized only when you ask.')).toBeVisible();

		await automatic.click();
		await expect.element(page.getByRole('checkbox', { name: 'Music', exact: true })).toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Classical', exact: true }))
			.toBeChecked();
	});

	it('disables automatic organizing until a folder is organized', async () => {
		const settings = makeSettingsResponse();
		settings.root_assignments = [{ ...settings.root_assignments[0], enabled: false }];
		fakeApi(baseHandlers(settings));

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		const automatic = page.getByRole('switch', { name: 'Automatic organizing' });
		await expect.element(automatic).toBeDisabled();
		await expect.element(page.getByText('Turn on a folder above first.')).toBeVisible();

		await page.getByRole('checkbox', { name: 'Let DroppedNeedle organize this folder' }).click();
		await expect.element(automatic).toBeEnabled();
	});

	it('shows only connected media servers and disables refresh while none is connected', async () => {
		const statusKey = HomeQueryKeyFactory.integrationStatus(authStore.user?.id);
		onTestFinished(() => queryClient.removeQueries({ queryKey: statusKey }));
		setQueryDataWithPersister(statusKey, { plex: false, jellyfin: false, navidrome: false });
		fakeApi(baseHandlers(makeSettingsResponse()));

		await renderWithQuery(RulesTab, { roots: testRoots, policyRevision: 'pol-1' });

		const refresh = page.getByRole('switch', { name: 'Media server refresh' });
		await expect.element(refresh).toBeDisabled();
		await expect.element(page.getByText('Connect a media server first')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Settings', exact: true }))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=services#jellyfin'));

		setQueryDataWithPersister(statusKey, { plex: true, jellyfin: false, navidrome: false });
		await expect.element(refresh).toBeEnabled();
		await expect.element(page.getByText('Off - media servers stay quiet.')).toBeVisible();
		await refresh.click();
		await expect.element(page.getByRole('checkbox', { name: 'Plex' })).toBeVisible();
		await expect.element(page.getByRole('checkbox', { name: 'Jellyfin' })).not.toBeInTheDocument();
		await page.getByRole('checkbox', { name: 'Plex' }).click();
		await expect.element(page.getByText('On - refreshes Plex.')).toBeVisible();
	});
});

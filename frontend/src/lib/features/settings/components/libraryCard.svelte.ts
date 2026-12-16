import { ApiError } from '$lib/api/errors';
import {
	createPreviewLibraryPolicyImpactMutation,
	createSaveTargetLibrarySettingsMutation
} from '$lib/features/library-management/queries/LibraryPolicyMutations.svelte';
import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
import type {
	TargetLibrarySettingsResponse,
	TypedLibrarySettings
} from '$lib/features/library-management/queries/LibraryOperationsTypes';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import { createSettingsSection, readAgain } from '$lib/ui/settingsSection.svelte';
import type { SettingsBlockId } from '../state/settingsPages';

type LibraryPolicyImpact = components['schemas']['LibraryPolicyImpactResponse'];

function toForm(data: TargetLibrarySettingsResponse): TypedLibrarySettings {
	return {
		library_roots: data.library_roots.map((root) => ({
			...root,
			rules: root.rules.map((rule) => ({ ...rule }))
		})),
		staging_path: data.staging_path,
		naming_script: data.naming_script,
		acoustid_api_key: data.acoustid_api_key,
		acoustid_user_key: data.acoustid_user_key,
		enabled: data.enabled ?? true,
		import_write_tags: data.import_write_tags ?? true,
		import_embed_artwork: data.import_embed_artwork ?? false,
		import_external_cover: data.import_external_cover ?? false,
		import_move_sidecars: data.import_move_sidecars ?? true
	};
}

type Field = keyof TypedLibrarySettings;

/** The row that shows each field: on Settings > Library, or Metadata for AcoustID. */
const ROWS: Record<Field, SettingsBlockId> = {
	enabled: 'library-folders',
	library_roots: 'library-folders',
	staging_path: 'library-folders',
	naming_script: 'file-naming',
	import_write_tags: 'on-import',
	import_embed_artwork: 'on-import',
	import_external_cover: 'on-import',
	import_move_sidecars: 'on-import',
	acoustid_api_key: 'acoustid',
	acoustid_user_key: 'acoustid'
};

/** What Settings > Metadata edits of the library form; Settings > Library edits the rest. */
export const ACOUSTID_FIELDS: readonly Field[] = ['acoustid_api_key', 'acoustid_user_key'];
export const LIBRARY_FIELDS: readonly Field[] = (Object.keys(ROWS) as Field[]).filter(
	(field) => !ACOUSTID_FIELDS.includes(field)
);

/**
 * The library folders, naming, import and AcoustID form, and the check its
 * save goes through: a preview, which carries the revision the save needs,
 * and a question only when the preview says folders, files or queued work
 * are affected or warns. Settings > Library shows the form across three
 * rows and Metadata shows the AcoustID keys: given `edits`, a save sends only
 * those fields' changes over the record read again, so neither page undoes
 * the other. Call while a component initialises.
 */
export function createLibraryCard(edits?: readonly Field[]) {
	const settingsQuery = getTargetLibrarySettingsQuery(() => authStore.isAdmin);
	const impact = createPreviewLibraryPolicyImpactMutation();
	const save = createSaveTargetLibrarySettingsMutation();
	let savedSettings = $state<TargetLibrarySettingsResponse | null>(null);
	// The last preview, whose revision the save sends; the mutation's own
	// `data` lags a tick behind its answer.
	let preview = $state<LibraryPolicyImpact | null>(null);
	// The answer the save waits for while the dialog asks.
	let answer = $state<((go: boolean) => void) | null>(null);
	let opener: HTMLElement | null = null;

	async function check(): Promise<boolean> {
		const draft = section.draft;
		if (!draft) return false;
		opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
		let result: LibraryPolicyImpact;
		try {
			result = await impact.mutateAsync({
				settings: $state.snapshot(draft) as TypedLibrarySettings,
				expected_policy_revision: currentSettings?.policy_revision ?? null
			});
		} catch (error) {
			if (error instanceof ApiError && error.status > 0 && error.status < 500) throw error;
			throw new Error("Couldn't preview these settings, so nothing was saved. Try again.", {
				cause: error
			});
		}
		preview = result;
		if (result.stale) throw new Error('Library settings changed. Reload this page before saving.');
		const affects =
			result.affected_scope_ids.length > 0 ||
			result.content_will_become_unavailable ||
			result.queued_work_will_be_cancelled ||
			result.warnings.length > 0;
		if (!affects) return true;
		return new Promise((resolve) => (answer = resolve));
	}

	const section = createSettingsSection<TypedLibrarySettings>(
		{
			get data() {
				return settingsQuery.data ? toForm(settingsQuery.data) : undefined;
			},
			get isPending() {
				return settingsQuery.isPending;
			},
			get isError() {
				return settingsQuery.isError;
			},
			get error() {
				return settingsQuery.error;
			},
			refetch: () => settingsQuery.refetch()
		},
		{
			mutateAsync: async (form) => {
				savedSettings = await save.mutateAsync({
					settings: form,
					expected_policy_revision: preview?.current_policy_revision ?? ''
				});
				return toForm(savedSettings);
			},
			get isPending() {
				return save.isPending;
			}
		},
		{
			split: edits && {
				owns: (field) => edits.includes(field as Field),
				read: async () => toForm(await readAgain(() => settingsQuery.refetch()))
			},
			beforeSave: check,
			rowOf: (field) => ROWS[field as Field]
		}
	);
	const currentSettings = $derived(savedSettings ?? settingsQuery.data);

	return {
		settingsQuery,
		impact,
		save,
		section,
		/** The saved settings: a save's answer, else the query's. */
		get currentSettings() {
			return currentSettings;
		},
		/** The last preview: what the question shows. */
		get preview() {
			return preview;
		},
		/** Previews the draft; true when it may be saved, asking first when it affects files. */
		check,
		/** True while the save waits on the person's answer. */
		get asking() {
			return answer !== null;
		},
		/** The person's answer to the question. */
		answer(go: boolean) {
			answer?.(go);
			answer = null;
			if (!go) opener?.focus();
		}
	};
}

export type LibraryCard = ReturnType<typeof createLibraryCard>;

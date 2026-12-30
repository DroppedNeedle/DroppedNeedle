import {
	createSaveDownloadPolicyMutation,
	getDownloadPolicyQuery
} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
import type { DownloadPolicySettings as DownloadPolicyView } from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
import { createSettingsSection, pickQuery, readAgain } from '$lib/ui/settingsSection.svelte';
import type { SettingsBlockId } from '../state/settingsPages';
import {
	legacyRangeFromRecipe,
	recipeFromPolicy,
	recipeProblem,
	stripRecipeIds,
	type RecipeDraftEntry
} from './acquisition/qualityRecipeModel';

const LEGACY_TIER_RANK: Record<string, number> = {
	low: 0,
	mp3_192: 1,
	mp3_256: 2,
	mp3_320: 3,
	lossless: 4
};

function clampCutoff(cutoff: string, minimum: string, maximum: string): string {
	const cutoffRank = LEGACY_TIER_RANK[cutoff] ?? LEGACY_TIER_RANK[minimum];
	if (cutoffRank < LEGACY_TIER_RANK[minimum]) return minimum;
	if (cutoffRank > LEGACY_TIER_RANK[maximum]) return maximum;
	return cutoff;
}

// The stored policy plus the editable recipe. Fields this form does not
// edit, such as ignored terms, are sent back as stored.
export type PolicyDraft = DownloadPolicyView & { recipe: RecipeDraftEntry[] };

function toDraft(view: DownloadPolicyView): PolicyDraft {
	return {
		...view,
		search_review: view.search_review ?? 'when_unsure',
		recipe: recipeFromPolicy(view).recipe
	};
}

function toPolicy(draft: PolicyDraft): DownloadPolicyView {
	const { recipe, ...policy } = draft;
	const range = legacyRangeFromRecipe(recipe);
	const qualityMin = range?.quality_min ?? policy.quality_min;
	const qualityMax = range?.quality_max ?? policy.quality_max;
	return {
		...policy,
		quality_min: qualityMin,
		quality_max: qualityMax,
		quality_cutoff: clampCutoff(policy.quality_cutoff, qualityMin, qualityMax),
		quality_recipe: stripRecipeIds(recipe),
		quality_recipe_status: 'valid',
		quality_recipe_error: null
	};
}

/** The row of Settings > Download Client that shows each field; the rest show nowhere. */
const ROWS: Partial<Record<keyof PolicyDraft, SettingsBlockId>> = {
	recipe: 'quality',
	quality_recipe: 'quality',
	upgrade_allowed: 'upgrades',
	background_upgrade_scan_enabled: 'upgrades',
	background_upgrade_scan_interval_hours: 'upgrades',
	background_upgrade_max_per_run: 'upgrades',
	quality_cutoff: 'upgrades',
	lossless_transcode_check: 'audio-verification',
	flac_md5_check: 'audio-verification',
	protect_dynamic_range: 'audio-verification',
	dynamic_range_drop_threshold: 'audio-verification',
	search_review: 'picking-a-copy',
	preflight_score_auto_accept: 'download-behaviour',
	preflight_score_manual_min: 'download-behaviour',
	max_concurrent_downloads: 'download-behaviour',
	max_failover_attempts: 'download-behaviour',
	preferred_quality_wait_minutes: 'download-behaviour',
	auto_retry_enabled: 'download-behaviour',
	auto_retry_max_attempts: 'download-behaviour',
	usenet_retention_days: 'download-behaviour'
};

// The policy's fields edited on other pages: the storage cap on Library and
// the default limits on Users.
const ELSEWHERE: readonly (keyof PolicyDraft)[] = [
	'max_library_size_gb',
	'default_request_quota_count',
	'default_request_quota_days',
	'default_storage_quota_gb'
];

/**
 * The download policy form: quality, upgrades, picking a copy and download
 * behaviour, one stored record shown across four rows. A save reads the
 * policy again and sends only what changed here over it, so the storage cap
 * and default limits set elsewhere are kept. An order that is empty
 * or has a broken step holds the page's Save. Call while a component
 * initialises.
 */
export function createDownloadPolicy() {
	const policyQuery = getDownloadPolicyQuery();
	const save = createSaveDownloadPolicyMutation();
	const section = createSettingsSection<PolicyDraft>(
		pickQuery(policyQuery, toDraft),
		{
			mutateAsync: async (draft) => toDraft(await save.mutateAsync(toPolicy(draft))),
			get isPending() {
				return save.isPending;
			}
		},
		{
			split: {
				owns: (field) => !ELSEWHERE.includes(field as keyof PolicyDraft),
				read: async () => toDraft(await readAgain(() => policyQuery.refetch()))
			},
			rowOf: (field) => ROWS[field as keyof PolicyDraft],
			blocked: (draft) => {
				const reason = recipeProblem(draft.recipe);
				return reason ? { field: 'recipe', reason } : null;
			}
		}
	);
	// Keeps the upgrade cutoff inside the range the recipe covers.
	$effect(() => {
		const draft = section.draft;
		if (!draft) return;
		const range = legacyRangeFromRecipe(draft.recipe);
		if (!range) return;
		const clamped = clampCutoff(draft.quality_cutoff, range.quality_min, range.quality_max);
		if (clamped !== draft.quality_cutoff) draft.quality_cutoff = clamped;
	});
	return section;
}

export type DownloadPolicy = ReturnType<typeof createDownloadPolicy>;

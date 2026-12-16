// What on a Settings page waits on the person, from reads Settings makes
// anyway: the problems list (the shell reads it for admins every minute) and
// the library settings. Each problem counts once, on the page that fixes it,
// or on Health when no Settings page does. The rows say the same things.
import { describeProblem } from '$lib/features/health/components/problemText';
import { getAdminProblemsQuery } from '$lib/features/health/queries/problems.svelte';
import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
import type { TargetLibrarySettingsResponse } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import { authStore } from '$lib/stores/authStore.svelte';
import { settingsTarget, type SettingsPageId } from '../state/settingsPages';

/** What the AcoustID row asks for, or null. */
export function acoustidNeed(settings: TargetLibrarySettingsResponse): string | null {
	if (!settings.acoustid_api_key)
		return "No application key, so music with no tags isn't identified";
	if (!settings.acoustid_user_key) return 'Add your user key. Needed from 1 January 2027';
	return null;
}

/** What the Folders row asks for first, given how many removed folders are still in the catalog. */
export function foldersNeed(settings: TargetLibrarySettingsResponse, removed = 0): string | null {
	if (settings.reconciliation_required) return 'Changes waiting to be applied';
	if (removed > 0) {
		return removed === 1
			? 'A removed folder is still in the catalog'
			: `${removed} removed folders are still in the catalog`;
	}
	return settings.warnings[0] ?? null;
}

function fixPage(fixHref: string | null): SettingsPageId {
	if (!fixHref?.startsWith('/settings')) return 'health';
	const url = new URL(fixHref, 'http://settings.invalid');
	return settingsTarget(url.searchParams.get('tab'), url.hash.slice(1))?.page ?? 'health';
}

/** How many things wait on the person on each page. Call while a component initialises. */
export function createSettingsNeeds() {
	const problems = getAdminProblemsQuery();
	const library = getTargetLibrarySettingsQuery(() => authStore.isAdmin);

	const counts = $derived.by(() => {
		const counts: Partial<Record<SettingsPageId, number>> = {};
		const add = (page: SettingsPageId) => (counts[page] = (counts[page] ?? 0) + 1);
		for (const problem of problems.data?.problems ?? []) {
			if (problem.severity !== 'info') add(fixPage(describeProblem(problem).fixHref));
		}
		const settings = library.data;
		if (settings && foldersNeed(settings)) add('library');
		if (settings && acoustidNeed(settings)) add('metadata');
		return counts;
	});

	return (page: SettingsPageId): number => counts[page] ?? 0;
}

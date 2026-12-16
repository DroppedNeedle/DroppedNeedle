import {
	getSoundAnalysisSettingsQuery,
	getSoundAnalysisStatusQuery
} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
import { getSectionPrefsQuery } from '$lib/features/settings/queries/section-prefs.svelte';
import { duration } from '$lib/features/settings/components/soundAnalysisStatus';
import { authStore } from '$lib/stores/authStore.svelte';
import { settingsPath } from '$lib/features/settings/state/settingsPages';

/** Where both hints send an admin: Settings > Library, which holds the switch. */
export const SOUND_ANALYSIS_SETTINGS = settingsPath('sound-analysis');

/**
 * Whether to point an admin at sound analysis on Discover: they are an
 * admin, the setting reads off, and they keep By ear switched on. Hidden
 * while any of those reads loads or fails. Members make none of the admin
 * reads. `estimate` is the first pass's time and size, once the status says.
 */
export function soundAnalysisHint() {
	const admin = () => authStore.isAdmin;
	const prefs = getSectionPrefsQuery();
	const setting = getSoundAnalysisSettingsQuery(admin);
	const off = $derived(setting.data?.sound_analysis_enabled === false);
	const status = getSoundAnalysisStatusQuery(() => admin() && off);
	const benchOn = $derived(
		prefs.data?.pages?.discover?.find((item) => item.key === 'sound_bench')?.enabled === true
	);
	const show = $derived(admin() && off && benchOn);
	const estimate = $derived.by(() => {
		const read = status.data;
		if (!read || read.tracks <= 0) return null;
		return `About ${duration(read.library_seconds)} for ${read.tracks.toLocaleString()} tracks.`;
	});
	return {
		get show() {
			return show;
		},
		get estimate() {
			return estimate;
		}
	};
}

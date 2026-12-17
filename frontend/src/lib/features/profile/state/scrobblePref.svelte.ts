// One field of the person's scrobble preferences, which rows in two Profile
// sections share. Each save sends only its own field and the server keeps the
// rest, so rows in different sections, or an older tab, never undo each
// other. A change shows at once and goes back, with a message, when its save
// fails.
import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
import {
	createUpdateScrobblePreferencesMutation,
	getScrobblePreferencesQuery,
	type ScrobblePreferences,
	type ScrobblePreferencesUpdate
} from '$lib/features/profile/queries/scrobble-preferences.svelte';
import { toastStore } from '$lib/stores/toast';

type Field = keyof ScrobblePreferencesUpdate & keyof ScrobblePreferences;

/** Call while a component initialises. `fallback` shows before the first read. */
export function createScrobblePref<K extends Field>(
	field: K,
	fallback: NonNullable<ScrobblePreferences[K]>,
	failed: string
) {
	const prefs = getScrobblePreferencesQuery();
	const update = createUpdateScrobblePreferencesMutation();
	// The newest change while its save is out.
	let shown = $state<NonNullable<ScrobblePreferences[K]> | null>(null);
	let out = 0;

	async function set(next: NonNullable<ScrobblePreferences[K]>): Promise<void> {
		shown = next;
		out += 1;
		try {
			await update.mutateAsync({ [field]: next } as ScrobblePreferencesUpdate);
			await scrobbleManager.refreshSettings();
		} catch {
			toastStore.show({ message: failed, type: 'error' });
		} finally {
			out -= 1;
			if (out === 0) shown = null;
		}
	}

	return {
		/** The preferences, as last read. */
		get prefs() {
			return prefs.data;
		},
		get value(): NonNullable<ScrobblePreferences[K]> {
			return shown ?? prefs.data?.[field] ?? fallback;
		},
		set
	};
}

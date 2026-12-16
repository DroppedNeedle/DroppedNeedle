// One switch over the person's scrobble preferences, which rows in two
// Profile sections share. Each save sends only its own field and the server
// keeps the rest, so switches in different rows, or an older tab, never undo
// each other. A flip shows at once and goes back, with a message, when its
// save fails.
import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
import {
	createUpdateScrobblePreferencesMutation,
	getScrobblePreferencesQuery,
	type ScrobblePreferencesUpdate
} from '$lib/features/profile/queries/scrobble-preferences.svelte';
import { toastStore } from '$lib/stores/toast';

type SwitchField = {
	[K in keyof ScrobblePreferencesUpdate]-?: NonNullable<
		ScrobblePreferencesUpdate[K]
	> extends boolean
		? K
		: never;
}[keyof ScrobblePreferencesUpdate];

/** Call while a component initialises. */
export function createScrobbleSwitch(field: SwitchField, failed: string) {
	const prefs = getScrobblePreferencesQuery();
	const update = createUpdateScrobblePreferencesMutation();
	// The newest flip while its save is out.
	let shown = $state<boolean | null>(null);
	let out = 0;

	async function set(on: boolean): Promise<void> {
		shown = on;
		out += 1;
		try {
			await update.mutateAsync({ [field]: on });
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
		get on(): boolean {
			return shown ?? Boolean(prefs.data?.[field]);
		},
		set
	};
}

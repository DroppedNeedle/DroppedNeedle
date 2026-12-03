// Whether this person's year counts their imported ListenBrainz listens:
// their opt-in, off until they turn it on, remembered on this device for
// each person who signs in here.
import { authStore } from '$lib/stores/authStore.svelte';

const STORAGE_KEY = 'droppedneedle-year-listens';

function read(): string[] {
	try {
		const raw = localStorage.getItem(STORAGE_KEY);
		const ids: unknown = raw ? JSON.parse(raw) : [];
		return Array.isArray(ids) ? ids.filter((id) => typeof id === 'string') : [];
	} catch {
		return [];
	}
}

let people = $state<string[]>(read());

export const yearListens = {
	/** True when the signed-in person counts their listens in their year. */
	get on(): boolean {
		const id = authStore.user?.id;
		return id !== undefined && people.includes(id);
	},
	set(on: boolean) {
		const id = authStore.user?.id;
		if (!id) return;
		people = on ? [...people.filter((one) => one !== id), id] : people.filter((one) => one !== id);
		try {
			localStorage.setItem(STORAGE_KEY, JSON.stringify(people));
		} catch {
			// The choice still holds until the page is reloaded.
		}
	}
};

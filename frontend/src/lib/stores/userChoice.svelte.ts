// One browser-side choice kept per signed-in user in localStorage, read once
// per user and held for the visit when storage is unavailable.
import { authStore } from '$lib/stores/authStore.svelte';

export interface UserChoice<T> {
	readonly value: T;
	set(next: T): void;
}

interface Options<T> {
	/** Prefix before `:<userId>` in localStorage. */
	keyPrefix: string;
	fallback: T;
	/** Turns the stored string (or null when absent) into a valid value. */
	parse: (raw: string | null) => T;
	/** Turns a value into the string written to localStorage. Defaults to JSON.stringify. */
	serialize?: (value: T) => string;
}

export function createUserChoice<T>(options: Options<T>): UserChoice<T> {
	const { keyPrefix, fallback, parse, serialize = JSON.stringify } = options;
	const storageKey = (userId: string) => `${keyPrefix}:${userId}`;
	// Read once per user; hot paths (player ticks, queue rows) ask often.
	const stored: Record<string, T> = {};
	let setThisVisit = $state.raw<Record<string, T>>({});

	function readStored(userId: string): T {
		if (!(userId in stored)) {
			let raw: string | null = null;
			try {
				raw = localStorage.getItem(storageKey(userId));
			} catch {
				/* nothing stored uses fallback */
			}
			try {
				stored[userId] = parse(raw);
			} catch {
				stored[userId] = fallback;
			}
		}
		return stored[userId];
	}

	return {
		get value(): T {
			const userId = authStore.user?.id;
			if (!userId) return fallback;
			return userId in setThisVisit ? setThisVisit[userId] : readStored(userId);
		},

		set(next: T): void {
			const userId = authStore.user?.id;
			if (!userId) return;
			setThisVisit = { ...setThisVisit, [userId]: next };
			try {
				localStorage.setItem(storageKey(userId), serialize(next));
			} catch {
				/* the choice still holds for this visit */
			}
		}
	};
}

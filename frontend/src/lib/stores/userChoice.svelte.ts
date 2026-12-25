// One browser-side choice kept per signed-in user in localStorage, read once
// per user and held for the visit when storage is unavailable.
import { authStore } from '$lib/stores/authStore.svelte';

export interface UserChoice<T> {
	readonly value: T;
	set(next: T): void;
	/** Read the stored choice for a specific user id instead of the active session. */
	valueFor(userId: string | null | undefined): T;
	/** Save the choice for a specific user id instead of the active session. */
	setFor(userId: string | null | undefined, next: T): void;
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

	function valueFor(userId: string | null | undefined): T {
		if (!userId) return fallback;
		return userId in setThisVisit ? setThisVisit[userId] : readStored(userId);
	}

	function setFor(userId: string | null | undefined, next: T): void {
		if (!userId) return;
		setThisVisit = { ...setThisVisit, [userId]: next };
		try {
			localStorage.setItem(storageKey(userId), serialize(next));
		} catch {
			/* the choice still holds for this visit */
		}
	}

	return {
		get value(): T {
			return valueFor(authStore.user?.id);
		},

		set(next: T): void {
			setFor(authStore.user?.id, next);
		},

		valueFor,
		setFor
	};
}

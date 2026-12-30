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

/** Read a raw per-user localStorage string safely without mutating state. */
export function readRawUserChoice(
	keyPrefix: string,
	userId: string | null | undefined
): string | null {
	if (!userId || typeof localStorage === 'undefined') return null;
	try {
		return localStorage.getItem(`${keyPrefix}:${userId}`);
	} catch {
		return null;
	}
}

/** Read a raw legacy localStorage key safely without mutating state. */
export function readRawLegacyChoice(key: string): string | null {
	if (typeof localStorage === 'undefined') return null;
	try {
		return localStorage.getItem(key);
	} catch {
		return null;
	}
}

/**
 * Lightweight presence probe for lazy-loaded modules (such as playback DSP):
 * returns true only when at least one of the given per-user choice prefixes
 * (or legacy keys) has a non-empty, non-disabled stored value in localStorage.
 */
export function hasStoredUserChoice(
	keyPrefixes: readonly string[],
	legacyKeys: readonly string[] = []
): boolean {
	if (typeof localStorage === 'undefined') return false;
	const uid = authStore.user?.id;
	const keys = [...legacyKeys, ...(uid ? keyPrefixes.map((prefix) => `${prefix}:${uid}`) : [])];
	try {
		return keys.some((k) => {
			const v = localStorage.getItem(k);
			return Boolean(v && v !== 'null' && v !== '"off"');
		});
	} catch {
		return false;
	}
}

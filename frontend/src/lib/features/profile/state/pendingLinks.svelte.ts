// Sign-ins that wait on another site: Last.fm's token until Finish, and a
// Plex pin while it is polled. They live with the page, not with a row or a
// section, so folding the row, or opening another section and coming back,
// keeps them. A reload drops them, as it always has: the sign-in starts again.
import { authStore } from '$lib/stores/authStore.svelte';

interface Pending<T> {
	userId: string | undefined;
	value: T;
}

let lastfm = $state<Pending<string> | null>(null);
let plex = $state<Pending<number> | null>(null);

const mine = <T>(pending: Pending<T> | null): T | null =>
	pending && pending.userId === authStore.user?.id ? pending.value : null;

export const pendingLinks = {
	/** The Last.fm token waiting for Finish. */
	get lastfm(): string | null {
		return mine(lastfm);
	},
	setLastfm(token: string | null): void {
		lastfm = token === null ? null : { userId: authStore.user?.id, value: token };
	},
	/** The Plex pin waiting for approval. */
	get plex(): number | null {
		return mine(plex);
	},
	setPlex(pinId: number | null): void {
		plex = pinId === null ? null : { userId: authStore.user?.id, value: pinId };
	}
};

import { browser } from '$app/environment';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';

// This browser's copy, which paints the first frame. Once signed in, the
// account's sidebar state is written here.
export const SIDEBAR_STORAGE_KEY = 'droppedneedle_sidebar_expanded';
// The owner tag (see appearance.svelte.ts) of the account this copy was last
// applied or chosen for. Another account's copy is not shown once the user is
// known.
export const SIDEBAR_OWNER_STORAGE_KEY = 'droppedneedle_sidebar_owner';

export function parseSidebarExpanded(raw: string | null): boolean {
	return raw === 'true';
}

function readExpanded(): boolean {
	if (!browser) return false;
	try {
		return parseSidebarExpanded(localStorage.getItem(SIDEBAR_STORAGE_KEY));
	} catch {
		return false;
	}
}

/** The owner tag of this browser's sidebar copy, or null when no account has claimed it. */
export function sidebarOwner(): string | null {
	try {
		return localStorage.getItem(SIDEBAR_OWNER_STORAGE_KEY);
	} catch {
		return null;
	}
}

/** Record `tag` as the owner tag of this browser's sidebar copy. */
export function setSidebarOwner(tag: string): void {
	try {
		localStorage.setItem(SIDEBAR_OWNER_STORAGE_KEY, tag);
	} catch {
		// private mode: nothing is kept, so there is nothing to own
	}
}

function createSidebarStore() {
	let expanded = $state(readExpanded());

	/** Show `next` without keeping it as this browser's copy. */
	function show(next: boolean): void {
		expanded = next;
	}

	/** Show `next` and keep it as this browser's copy. Saving it to the account is the caller's. */
	function set(next: boolean): void {
		show(next);
		try {
			localStorage.setItem(SIDEBAR_STORAGE_KEY, String(next));
		} catch {
			// private mode: the choice lasts for this page only
		}
	}

	return {
		get expanded() {
			return expanded;
		},
		set,
		show
	};
}

export const sidebarStore = createSidebarStore();

// Signing out or switching accounts clears the browser's sidebar copy so the
// next person on this browser never inherits it. Normal reloads while signed
// in skip session cleanup and keep the copy for instant first-frame paint.
registerUserSessionReset(() => {
	sidebarStore.show(false);
	try {
		localStorage.removeItem(SIDEBAR_STORAGE_KEY);
		localStorage.removeItem(SIDEBAR_OWNER_STORAGE_KEY);
	} catch {
		// private mode: nothing to clear
	}
});

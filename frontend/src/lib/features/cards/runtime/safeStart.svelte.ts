// Safe start for Code Cards: mirrors `customCss.svelte.ts` (`?nocustomcards=1`
// escape hatch) plus a per-spot sessionStorage crash-loop breadcrumb so a
// misbehaving card that crashes the renderer while booting starts paused on
// the next load with a clear "Start" / "Start them" action. Active breadcrumbs
// are cleared on `pagehide` so an ordinary F5 refresh mid-boot never falsely
// flags a crash loop.

import { browser } from '$app/environment';
import { SvelteSet, SvelteURL } from 'svelte/reactivity';

const BOOT_KEY_PREFIX = 'dn:card-boot:';

function hasNoCustomCardsParam(href: string): boolean {
	try {
		return new SvelteURL(href).searchParams.get('nocustomcards') === '1';
	} catch {
		return false;
	}
}

/**
 * True when `?nocustomcards=1` was on the URL that opened the page or is on the
 * current URL, so a person can always recover Home if a card misbehaves.
 */
function detectEscapeHatch(): boolean {
	if (!browser) return false;
	const entry = performance.getEntriesByType?.('navigation')[0] as
		PerformanceNavigationTiming | undefined;
	if (entry?.name && hasNoCustomCardsParam(entry.name)) return true;
	return hasNoCustomCardsParam(window.location.href);
}

function readStorage(key: string): string | null {
	if (!browser) return null;
	try {
		return window.sessionStorage.getItem(key);
	} catch {
		return null;
	}
}

function writeStorage(key: string, value: string): void {
	if (!browser) return;
	try {
		window.sessionStorage.setItem(key, value);
	} catch {
		// Private browsing or quota-full storage; safe start simply falls back to in-memory state.
	}
}

function removeStorage(key: string): void {
	if (!browser) return;
	try {
		window.sessionStorage.removeItem(key);
	} catch {
		// ignore
	}
}

function createSafeStartStore() {
	let escapeHatchActive = $state(detectEscapeHatch());
	const pausedSpots = new SvelteSet<string>();
	// Non-reactive bookkeeping for boots in progress so reading/writing it inside
	// a component's `$effect` never creates a reactive self-triggering loop.
	const activeBoots: Record<string, true> = Object.create(null);

	if (browser) {
		window.addEventListener('pagehide', () => {
			for (const spotId of Object.keys(activeBoots)) {
				delete activeBoots[spotId];
				removeStorage(`${BOOT_KEY_PREFIX}${spotId}`);
			}
		});
	}

	return {
		/** True when `?nocustomcards=1` paused all code cards for this load. */
		get allPaused(): boolean {
			return escapeHatchActive;
		},

		/** Re-check URL escape hatch (used by tests or navigation changes). */
		refreshFromLocation(): void {
			escapeHatchActive = detectEscapeHatch();
		},

		/** True when this board spot should wait for an explicit "Start" click. */
		isPaused(spotId: string): boolean {
			if (escapeHatchActive) return true;
			if (pausedSpots.has(spotId)) return true;
			return !activeBoots[spotId] && readStorage(`${BOOT_KEY_PREFIX}${spotId}`) === '1';
		},

		/**
		 * Mark the start of a spot boot. Returns false if a leftover breadcrumb
		 * from a previous crashed load is present (pausing the spot instead).
		 */
		beginBoot(spotId: string): boolean {
			if (escapeHatchActive || pausedSpots.has(spotId)) return false;
			const key = `${BOOT_KEY_PREFIX}${spotId}`;
			if (!activeBoots[spotId] && readStorage(key) === '1') {
				pausedSpots.add(spotId);
				return false;
			}
			activeBoots[spotId] = true;
			writeStorage(key, '1');
			return true;
		},

		/** Clear the crash-loop breadcrumb once the spot finishes booting cleanly. */
		markReady(spotId: string): void {
			delete activeBoots[spotId];
			removeStorage(`${BOOT_KEY_PREFIX}${spotId}`);
		},

		/** Clear the breadcrumb on normal unmount (so leaving Home mid-boot never flags a crash). */
		cancelBoot(spotId: string): void {
			if (activeBoots[spotId]) {
				delete activeBoots[spotId];
				removeStorage(`${BOOT_KEY_PREFIX}${spotId}`);
			}
		},

		/** Resume one paused spot and clear its crash breadcrumb. */
		resumeSpot(spotId: string): void {
			pausedSpots.delete(spotId);
			delete activeBoots[spotId];
			removeStorage(`${BOOT_KEY_PREFIX}${spotId}`);
		},

		/** Resume all code cards paused by `?nocustomcards=1` or crash breadcrumbs. */
		resumeAll(): void {
			escapeHatchActive = false;
			for (const id of [...pausedSpots]) {
				removeStorage(`${BOOT_KEY_PREFIX}${id}`);
			}
			pausedSpots.clear();
		},

		/** Reset in-memory state (for tests). */
		reset(): void {
			escapeHatchActive = detectEscapeHatch();
			pausedSpots.clear();
			for (const key of Object.keys(activeBoots)) {
				delete activeBoots[key];
			}
		}
	};
}

export const cardSafeStart = createSafeStartStore();

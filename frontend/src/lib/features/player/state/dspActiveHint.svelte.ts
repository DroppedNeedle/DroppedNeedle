/**
 * Tiny zero-heavy-dep reactive hint tracking whether any Web Audio DSP stage
 * (10-band EQ, headphone AutoEQ, Warmth/Air tilt, headroom trim, or BS2B
 * crossfeed) is active for the currently signed-in user.
 *
 * Designed so shell surfaces like `Player.svelte` can light up their DSP dot
 * without statically importing `eqStore`, `autoEqStore`, `crossfeedStore`, or
 * `autoeqCatalog` into the Home bundle.
 */
import { authStore } from '$lib/stores/authStore.svelte';
import { readRawLegacyChoice, readRawUserChoice } from '$lib/stores/userChoice.svelte';

export interface DspFlags {
	eq?: boolean;
	autoEq?: boolean;
	crossfeed?: boolean;
}

function parseJson(raw: string | null): unknown {
	if (!raw) return null;
	try {
		return JSON.parse(raw) as unknown;
	} catch {
		return null;
	}
}

function isEqJsonActive(raw: string | null): boolean {
	const parsed = parseJson(raw);
	if (typeof parsed !== 'object' || parsed === null) return false;
	const obj = parsed as Record<string, unknown>;
	return (
		obj.enabled === true &&
		Array.isArray(obj.gains) &&
		obj.gains.some((g) => typeof g === 'number' && Number.isFinite(g) && Math.abs(g) > 0.01)
	);
}

function isAutoEqJsonActive(raw: string | null): boolean {
	const parsed = parseJson(raw);
	if (typeof parsed !== 'object' || parsed === null) return false;
	const obj = parsed as Record<string, unknown>;
	return obj.enabled === true && Array.isArray(obj.filters) && obj.filters.length > 0;
}

function isTiltJsonActive(raw: string | null): boolean {
	const parsed = parseJson(raw);
	if (typeof parsed !== 'object' || parsed === null) return false;
	const obj = parsed as Record<string, unknown>;
	const warmth =
		typeof obj.warmthDb === 'number' && Number.isFinite(obj.warmthDb) ? obj.warmthDb : 0;
	const air = typeof obj.airDb === 'number' && Number.isFinite(obj.airDb) ? obj.airDb : 0;
	const trim =
		typeof obj.headroomTrimDb === 'number' && Number.isFinite(obj.headroomTrimDb)
			? obj.headroomTrimDb
			: 0;
	return Math.abs(warmth) > 0.05 || Math.abs(air) > 0.05 || Math.abs(trim) > 0.05;
}

function isCrossfeedJsonActive(raw: string | null): boolean {
	if (!raw) return false;
	const parsed = parseJson(raw);
	const val = typeof parsed === 'string' ? parsed : raw;
	return val === 'default' || val === 'cmoy' || val === 'jmeier';
}

/**
 * Inspects persisted DSP choices strictly for `userId` without false positives
 * on saved-disabled, flat, or zeroed JSON blobs.
 */
export function hasActiveStoredDsp(userId: string | null | undefined): boolean {
	if (!userId) return false;
	const scopedEq = readRawUserChoice('droppedneedle_player_eq', userId);
	if (isEqJsonActive(scopedEq)) return true;
	if (scopedEq === null && isEqJsonActive(readRawLegacyChoice('droppedneedle_eq_settings'))) {
		return true;
	}
	if (isAutoEqJsonActive(readRawUserChoice('droppedneedle_player_autoeq', userId))) return true;
	if (isTiltJsonActive(readRawUserChoice('droppedneedle_player_tilt', userId))) return true;
	if (isCrossfeedJsonActive(readRawUserChoice('droppedneedle_player_crossfeed', userId))) {
		return true;
	}
	return false;
}

function createDspActiveHint() {
	let eq = $state(false);
	let autoEq = $state(false);
	let crossfeed = $state(false);
	let hydrated = $state(false);
	let hydratedUserId = $state<string | null>(null);

	function sync(flags: DspFlags): void {
		const uid = authStore.user?.id ?? null;
		if (!hydrated || hydratedUserId !== uid) {
			eq = false;
			autoEq = false;
			crossfeed = false;
			hydrated = true;
			hydratedUserId = uid;
		}
		if (flags.eq !== undefined) eq = flags.eq;
		if (flags.autoEq !== undefined) autoEq = flags.autoEq;
		if (flags.crossfeed !== undefined) crossfeed = flags.crossfeed;
	}

	function reset(): void {
		eq = false;
		autoEq = false;
		crossfeed = false;
		hydrated = false;
		hydratedUserId = null;
	}

	return {
		get active(): boolean {
			const uid = authStore.user?.id ?? null;
			if (hydrated && hydratedUserId === uid) {
				return eq || autoEq || crossfeed;
			}
			return hasActiveStoredDsp(uid);
		},
		get eq(): boolean {
			const uid = authStore.user?.id ?? null;
			return hydrated && hydratedUserId === uid ? eq : false;
		},
		get autoEq(): boolean {
			const uid = authStore.user?.id ?? null;
			return hydrated && hydratedUserId === uid ? autoEq : false;
		},
		get crossfeed(): boolean {
			const uid = authStore.user?.id ?? null;
			return hydrated && hydratedUserId === uid ? crossfeed : false;
		},
		sync,
		reset
	};
}

export const dspActiveHint = createDspActiveHint();

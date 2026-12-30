/**
 * Per-device 10-band graphic equalizer state, scoped per signed-in user via
 * `createUserChoice` (matching `autoEq` and `crossfeed`) so accounts on shared
 * browsers never leak EQ settings.
 *
 * Performs a lazy one-time migration from the legacy unscoped
 * `droppedneedle_eq_settings` key ONLY when a signed-in user has no scoped
 * setting yet: writes directly to that user's scoped localStorage key BEFORE
 * deleting the legacy key (preserving legacy data on quota errors) and keeps
 * all reactive getters 100% pure (zero `$state` writes inside reads).
 */
import {
	EQ_BAND_COUNT,
	EQ_MIN_GAIN,
	EQ_MAX_GAIN,
	EQ_PRESETS,
	type EqPresetName
} from '$lib/features/player/state/eqPresets';
import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
import { authStore } from '$lib/stores/authStore.svelte';
import { createUserChoice } from '$lib/stores/userChoice.svelte';
import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';
import { dspActiveHint } from './dspActiveHint.svelte';

const KEY_PREFIX = 'droppedneedle_player_eq';
const LEGACY_STORAGE_KEY = 'droppedneedle_eq_settings';
const PERSIST_DEBOUNCE_MS = 150;

export interface StoredEqSettings {
	readonly enabled: boolean;
	readonly gains: readonly number[];
	readonly activePreset: string | null;
}

const DEFAULT_SETTINGS: StoredEqSettings = {
	enabled: false,
	gains: Array.from({ length: EQ_BAND_COUNT }, () => 0),
	activePreset: 'Flat'
};

function clampGain(v: number): number {
	return Math.max(EQ_MIN_GAIN, Math.min(EQ_MAX_GAIN, v));
}

function parseStored(raw: string | null): StoredEqSettings | null {
	if (!raw) return null;
	try {
		const parsed = JSON.parse(raw) as unknown;
		if (typeof parsed !== 'object' || parsed === null) return null;
		const obj = parsed as Record<string, unknown>;
		if (
			typeof obj.enabled !== 'boolean' ||
			!Array.isArray(obj.gains) ||
			obj.gains.length !== EQ_BAND_COUNT ||
			!obj.gains.every((v: unknown) => typeof v === 'number' && Number.isFinite(v))
		) {
			return null;
		}
		return {
			enabled: obj.enabled,
			gains: (obj.gains as number[]).map(clampGain),
			activePreset: typeof obj.activePreset === 'string' ? obj.activePreset : null
		};
	} catch {
		return null;
	}
}

const choice = createUserChoice<StoredEqSettings>({
	keyPrefix: KEY_PREFIX,
	fallback: DEFAULT_SETTINGS,
	parse: (raw) => parseStored(raw) ?? DEFAULT_SETTINGS
});

function detectPresetFor(gains: readonly number[]): string | null {
	for (const [name, preset] of Object.entries(EQ_PRESETS)) {
		if (preset.every((v, i) => v === gains[i])) {
			return name;
		}
	}
	return null;
}

function hasNonFlatCurve(settings: StoredEqSettings): boolean {
	return settings.enabled && settings.gains.some((g) => Math.abs(g) > 0.01);
}

/**
 * Pure localStorage migration (zero `$state` mutations): moves legacy
 * `droppedneedle_eq_settings` into `${KEY_PREFIX}:${userId}` BEFORE
 * `choice.valueFor(userId)` caches that user. Deletes the legacy key ONLY if
 * `localStorage.setItem` succeeded so quota errors never drop user EQ data.
 */
function migrateLegacyToStorage(userId: string): void {
	if (typeof localStorage === 'undefined') return;
	try {
		const scopedKey = `${KEY_PREFIX}:${userId}`;
		if (localStorage.getItem(scopedKey) !== null) return;
		const legacyRaw = localStorage.getItem(LEGACY_STORAGE_KEY);
		if (!legacyRaw) return;
		const legacy = parseStored(legacyRaw);
		if (!legacy) {
			localStorage.removeItem(LEGACY_STORAGE_KEY);
			return;
		}
		localStorage.setItem(scopedKey, JSON.stringify(legacy));
		localStorage.removeItem(LEGACY_STORAGE_KEY);
	} catch {
		// Preserve legacy key untouched on quota or blocked-storage errors.
	}
}

function createEqStore() {
	let draft = $state.raw<{ readonly uid: string | null; readonly gains: readonly number[] } | null>(
		null
	);
	// Ephemeral session-only fallback when no user is signed in (e.g. unit tests);
	// signed-in users strictly read/write their per-user `createUserChoice` slot.
	let signedOutSettings = $state<StoredEqSettings>(DEFAULT_SETTINGS);
	let persistTimer: ReturnType<typeof setTimeout> | null = null;

	function cancelPendingDraft(): void {
		if (persistTimer) {
			clearTimeout(persistTimer);
			persistTimer = null;
		}
		draft = null;
	}

	registerUserSessionReset(cancelPendingDraft);

	// Pure read: never mutates `$state` so Svelte 5 `$derived` / templates are safe.
	function baseSettings(uid: string | null = authStore.user?.id ?? null): StoredEqSettings {
		if (!uid) return signedOutSettings;
		migrateLegacyToStorage(uid);
		return choice.valueFor(uid);
	}

	function activeDraftGains(
		uid: string | null = authStore.user?.id ?? null
	): readonly number[] | null {
		return draft && draft.uid === uid ? draft.gains : null;
	}

	function writeSettings(next: StoredEqSettings, targetUid: string | null): void {
		if (targetUid) {
			choice.setFor(targetUid, next);
		} else {
			signedOutSettings = next;
		}
		dspActiveHint.sync({ eq: hasNonFlatCurve(next) });
	}

	function currentSettings(uid: string | null = authStore.user?.id ?? null): StoredEqSettings {
		const base = baseSettings(uid);
		const liveDraft = activeDraftGains(uid);
		return liveDraft
			? { enabled: base.enabled, gains: liveDraft, activePreset: detectPresetFor(liveDraft) }
			: base;
	}

	function syncToEngine(settings: StoredEqSettings = currentSettings()): void {
		dspActiveHint.sync({ eq: hasNonFlatCurve(settings) });
		const engine = tryGetAudioEngine();
		if (!engine) return;
		if (settings.enabled) {
			engine.setAllGains(settings.gains);
		} else {
			engine.setEnabled(false, settings.gains);
		}
	}

	function flushPersist(next: StoredEqSettings): void {
		const uid = authStore.user?.id ?? null;
		cancelPendingDraft();
		writeSettings(next, uid);
	}

	function schedulePersist(next: StoredEqSettings, targetUid: string | null): void {
		if (persistTimer) clearTimeout(persistTimer);
		persistTimer = setTimeout(() => {
			persistTimer = null;
			const liveUid = authStore.user?.id ?? null;
			if (liveUid !== targetUid) {
				if (draft?.uid === targetUid) draft = null;
				return;
			}
			draft = null;
			writeSettings(next, targetUid);
		}, PERSIST_DEBOUNCE_MS);
	}

	function toggleEq(): void {
		const cur = currentSettings();
		const next: StoredEqSettings = { ...cur, enabled: !cur.enabled };
		flushPersist(next);
		syncToEngine(next);
	}

	function setBandGain(index: number, dB: number): void {
		if (index < 0 || index >= EQ_BAND_COUNT) return;
		const uid = authStore.user?.id ?? null;
		const cur = currentSettings(uid);
		const nextGains = [...cur.gains];
		nextGains[index] = clampGain(dB);
		draft = { uid, gains: nextGains };
		const next: StoredEqSettings = {
			enabled: cur.enabled,
			gains: nextGains,
			activePreset: detectPresetFor(nextGains)
		};
		syncToEngine(next);
		schedulePersist(next, uid);
	}

	function applyPreset(name: EqPresetName): void {
		const preset = EQ_PRESETS[name];
		if (!preset) return;
		const cur = currentSettings();
		const next: StoredEqSettings = {
			enabled: cur.enabled,
			gains: [...preset],
			activePreset: name
		};
		flushPersist(next);
		syncToEngine(next);
	}

	function applyState(next: StoredEqSettings): void {
		const normalized: StoredEqSettings = {
			enabled: Boolean(next.enabled),
			gains: Array.from({ length: EQ_BAND_COUNT }, (_, i) => clampGain(next.gains[i] ?? 0)),
			activePreset: next.activePreset ?? detectPresetFor(next.gains)
		};
		flushPersist(normalized);
		syncToEngine(normalized);
	}

	function resetToFlat(): void {
		applyPreset('Flat');
	}

	function replayToEngine(): void {
		cancelPendingDraft();
		syncToEngine(currentSettings());
	}

	syncToEngine();

	return {
		get enabled(): boolean {
			return baseSettings().enabled;
		},
		get gains(): readonly number[] {
			const uid = authStore.user?.id ?? null;
			return activeDraftGains(uid) ?? baseSettings(uid).gains;
		},
		get activePreset(): string | null {
			const uid = authStore.user?.id ?? null;
			const liveDraft = activeDraftGains(uid);
			return liveDraft ? detectPresetFor(liveDraft) : baseSettings(uid).activePreset;
		},
		toggleEq,
		setBandGain,
		applyPreset,
		applyState,
		resetToFlat,
		replayToEngine
	};
}

export const eqStore = createEqStore();

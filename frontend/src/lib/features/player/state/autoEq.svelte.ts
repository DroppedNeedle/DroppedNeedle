/**
 * Per-device headphone AutoEQ + Harman Warmth/Air tilt + standalone headroom
 * preamp trim state, scoped per signed-in user via `createUserChoice`. Stores
 * the active profile's full parametric bands so booting or replaying AutoEQ to
 * `AudioEngine` never imports the lazy catalog.
 */
import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
import type { AutoEqBand, AutoEqFilterType } from '$lib/features/player/playback/autoEqStage';
import { authStore } from '$lib/stores/authStore.svelte';
import { createUserChoice } from '$lib/stores/userChoice.svelte';
import { dspActiveHint } from './dspActiveHint.svelte';

const AUTOEQ_BAND_COUNT = 10;

export interface StoredAutoEqProfile {
	readonly enabled: boolean;
	readonly name: string;
	readonly source: string;
	readonly preampDb: number;
	readonly filters: readonly AutoEqBand[];
}

export interface StoredTilt {
	readonly warmthDb: number;
	readonly airDb: number;
	/** Standalone headroom trim (dB, -24..0) applied independently of AutoEQ profile enabled state. */
	readonly headroomTrimDb?: number;
}

const DEFAULT_TILT: StoredTilt = { warmthDb: 0, airDb: 0, headroomTrimDb: 0 };
const VALID_TYPES = new Set<AutoEqFilterType>(['peaking', 'lowshelf', 'highshelf']);

function clamp(v: number, min: number, max: number): number {
	return Math.max(min, Math.min(max, v));
}

function isBand(raw: unknown): raw is AutoEqBand {
	if (typeof raw !== 'object' || raw === null) return false;
	const b = raw as Record<string, unknown>;
	return (
		typeof b.type === 'string' &&
		VALID_TYPES.has(b.type as AutoEqFilterType) &&
		typeof b.frequency === 'number' &&
		Number.isFinite(b.frequency) &&
		typeof b.gain === 'number' &&
		Number.isFinite(b.gain) &&
		typeof b.q === 'number' &&
		Number.isFinite(b.q)
	);
}

function parseProfile(raw: string | null): StoredAutoEqProfile | null {
	if (!raw) return null;
	const parsed = JSON.parse(raw) as unknown;
	if (typeof parsed !== 'object' || parsed === null) return null;
	const obj = parsed as Record<string, unknown>;
	if (
		typeof obj.enabled !== 'boolean' ||
		typeof obj.name !== 'string' ||
		typeof obj.source !== 'string' ||
		typeof obj.preampDb !== 'number' ||
		!Number.isFinite(obj.preampDb) ||
		!Array.isArray(obj.filters)
	) {
		return null;
	}
	const filters = obj.filters.filter(isBand).slice(0, AUTOEQ_BAND_COUNT);
	if (filters.length === 0) return null;
	return {
		enabled: obj.enabled,
		name: obj.name,
		source: obj.source,
		preampDb: obj.preampDb,
		filters
	};
}

function parseTilt(raw: string | null): StoredTilt {
	if (!raw) return DEFAULT_TILT;
	try {
		const obj = JSON.parse(raw) as Record<string, unknown>;
		const warmth =
			typeof obj?.warmthDb === 'number' && Number.isFinite(obj.warmthDb)
				? clamp(obj.warmthDb, -6, 6)
				: 0;
		const air =
			typeof obj?.airDb === 'number' && Number.isFinite(obj.airDb) ? clamp(obj.airDb, -6, 6) : 0;
		const headroomTrim =
			typeof obj?.headroomTrimDb === 'number' && Number.isFinite(obj.headroomTrimDb)
				? clamp(obj.headroomTrimDb, -24, 0)
				: 0;
		return { warmthDb: warmth, airDb: air, headroomTrimDb: headroomTrim };
	} catch {
		return DEFAULT_TILT;
	}
}

const choice = createUserChoice<StoredAutoEqProfile | null>({
	keyPrefix: 'droppedneedle_player_autoeq',
	fallback: null,
	parse: parseProfile
});

const tiltChoice = createUserChoice<StoredTilt>({
	keyPrefix: 'droppedneedle_player_tilt',
	fallback: DEFAULT_TILT,
	parse: parseTilt
});

function createAutoEqStore() {
	let signedOutProfile = $state<StoredAutoEqProfile | null>(null);
	let signedOutTilt = $state<StoredTilt>(DEFAULT_TILT);

	function readProfile(): StoredAutoEqProfile | null {
		return authStore.user?.id ? choice.value : signedOutProfile;
	}

	function readTilt(): StoredTilt {
		return authStore.user?.id ? tiltChoice.value : signedOutTilt;
	}

	function writeProfile(next: StoredAutoEqProfile | null): void {
		if (authStore.user?.id) choice.set(next);
		else signedOutProfile = next;
	}

	function writeTilt(next: StoredTilt): void {
		if (authStore.user?.id) tiltChoice.set(next);
		else signedOutTilt = next;
	}

	function computeEffectivePreamp(profile: StoredAutoEqProfile | null, tilt: StoredTilt): number {
		const profilePreamp =
			profile && profile.enabled && profile.filters.length > 0 ? profile.preampDb : 0;
		const trim = tilt.headroomTrimDb ?? 0;
		return Math.round(clamp(profilePreamp + trim, -24, 12) * 10) / 10;
	}

	function pushToEngine(profile: StoredAutoEqProfile | null, tilt: StoredTilt): void {
		const profileActive = Boolean(profile && profile.enabled && profile.filters.length > 0);
		const effectivePreamp = computeEffectivePreamp(profile, tilt);
		const hasTilt = Math.abs(tilt.warmthDb) > 0.05 || Math.abs(tilt.airDb) > 0.05;
		const hasTrim = Math.abs(tilt.headroomTrimDb ?? 0) > 0.05;
		dspActiveHint.sync({ autoEq: profileActive || hasTilt || hasTrim });

		const engine = tryGetAudioEngine();
		if (!engine) return;
		engine.setAutoEq({
			enabled: profileActive,
			preampDb: effectivePreamp,
			filters: profileActive && profile ? profile.filters : [],
			warmthDb: tilt.warmthDb,
			airDb: tilt.airDb
		});
	}

	return {
		get profile(): StoredAutoEqProfile | null {
			return readProfile();
		},

		get enabled(): boolean {
			return readProfile()?.enabled ?? false;
		},

		get active(): boolean {
			const p = readProfile();
			return Boolean(p && p.enabled && p.filters.length > 0);
		},

		get warmthDb(): number {
			return readTilt().warmthDb;
		},

		get airDb(): number {
			return readTilt().airDb;
		},

		get headroomTrimDb(): number {
			return readTilt().headroomTrimDb ?? 0;
		},

		get effectivePreampDb(): number {
			return computeEffectivePreamp(readProfile(), readTilt());
		},

		get hasTilt(): boolean {
			const t = readTilt();
			return Math.abs(t.warmthDb) > 0.05 || Math.abs(t.airDb) > 0.05;
		},

		get hasHeadroomTrim(): boolean {
			return Math.abs(readTilt().headroomTrimDb ?? 0) > 0.05;
		},

		setEnabled(enabled: boolean): void {
			const current = readProfile();
			if (!current) return;
			const next: StoredAutoEqProfile = { ...current, enabled };
			writeProfile(next);
			pushToEngine(next, readTilt());
		},

		setPreampDb(preampDb: number): void {
			const current = readProfile();
			if (!current) return;
			const next: StoredAutoEqProfile = {
				...current,
				preampDb: Math.round(clamp(preampDb, -24, 12) * 10) / 10
			};
			writeProfile(next);
			pushToEngine(next, readTilt());
		},

		/** Sets standalone headroom trim (-24..0 dB) working with or without AutoEQ. */
		setHeadroomTrimDb(trimDb: number): void {
			const cur = readTilt();
			const next: StoredTilt = {
				...cur,
				headroomTrimDb: Math.round(clamp(trimDb, -24, 0) * 10) / 10
			};
			writeTilt(next);
			pushToEngine(readProfile(), next);
		},

		setTilt(warmthDb: number, airDb: number): void {
			const cur = readTilt();
			const next: StoredTilt = {
				...cur,
				warmthDb: Math.round(clamp(warmthDb, -6, 6) * 2) / 2,
				airDb: Math.round(clamp(airDb, -6, 6) * 2) / 2
			};
			writeTilt(next);
			pushToEngine(readProfile(), next);
		},

		applyProfile(profile: Omit<StoredAutoEqProfile, 'enabled'>, enabled = true): void {
			const next: StoredAutoEqProfile = {
				enabled,
				name: profile.name,
				source: profile.source,
				preampDb: profile.preampDb,
				filters: profile.filters.slice(0, AUTOEQ_BAND_COUNT)
			};
			writeProfile(next);
			pushToEngine(next, readTilt());
		},

		restoreState(profile: StoredAutoEqProfile | null, tilt: StoredTilt): void {
			writeProfile(profile);
			const normalizedTilt: StoredTilt = {
				warmthDb: clamp(tilt.warmthDb, -6, 6),
				airDb: clamp(tilt.airDb, -6, 6),
				headroomTrimDb: clamp(tilt.headroomTrimDb ?? 0, -24, 0)
			};
			writeTilt(normalizedTilt);
			pushToEngine(profile, normalizedTilt);
		},

		clear(): void {
			writeProfile(null);
			pushToEngine(null, readTilt());
		},

		replayToEngine(): void {
			pushToEngine(readProfile(), readTilt());
		}
	};
}

export const autoEqStore = createAutoEqStore();

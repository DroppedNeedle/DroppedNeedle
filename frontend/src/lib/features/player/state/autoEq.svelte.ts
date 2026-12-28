/**
 * Per-device headphone AutoEQ state, scoped per signed-in user via
 * `createUserChoice`. Stores the active profile's full parametric bands so
 * booting or replaying AutoEQ to `AudioEngine` never imports the lazy catalog.
 */
import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
import type { AutoEqBand, AutoEqFilterType } from '$lib/features/player/playback/autoEqStage';
import { createUserChoice } from '$lib/stores/userChoice.svelte';

const AUTOEQ_BAND_COUNT = 10;

export interface StoredAutoEqProfile {
	readonly enabled: boolean;
	readonly name: string;
	readonly source: string;
	readonly preampDb: number;
	readonly filters: readonly AutoEqBand[];
}

const VALID_TYPES = new Set<AutoEqFilterType>(['peaking', 'lowshelf', 'highshelf']);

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

const choice = createUserChoice<StoredAutoEqProfile | null>({
	keyPrefix: 'droppedneedle_player_autoeq',
	fallback: null,
	parse: parseProfile
});

function pushToEngine(profile: StoredAutoEqProfile | null): void {
	const engine = tryGetAudioEngine();
	if (!engine) return;
	if (!profile || !profile.enabled || profile.filters.length === 0) {
		engine.setAutoEq({ enabled: false, preampDb: 0, filters: [] });
		return;
	}
	engine.setAutoEq({
		enabled: true,
		preampDb: profile.preampDb,
		filters: profile.filters
	});
}

export const autoEqStore = {
	get profile(): StoredAutoEqProfile | null {
		return choice.value;
	},

	get enabled(): boolean {
		return choice.value?.enabled ?? false;
	},

	get active(): boolean {
		const p = choice.value;
		return Boolean(p && p.enabled && p.filters.length > 0);
	},

	setEnabled(enabled: boolean): void {
		const current = choice.value;
		if (!current) return;
		const next: StoredAutoEqProfile = { ...current, enabled };
		choice.set(next);
		pushToEngine(next);
	},

	applyProfile(profile: Omit<StoredAutoEqProfile, 'enabled'>, enabled = true): void {
		const next: StoredAutoEqProfile = {
			enabled,
			name: profile.name,
			source: profile.source,
			preampDb: profile.preampDb,
			filters: profile.filters.slice(0, AUTOEQ_BAND_COUNT)
		};
		choice.set(next);
		pushToEngine(next);
	},

	clear(): void {
		choice.set(null);
		pushToEngine(null);
	},

	replayToEngine(): void {
		pushToEngine(choice.value);
	}
};

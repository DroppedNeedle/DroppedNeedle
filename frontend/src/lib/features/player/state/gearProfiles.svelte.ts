/**
 * Per-user Multi-Rig Gear Profiles ("HD 650 Desk", "AirPods Commute",
 * "Nearfield Monitors") bundling AutoEQ, 10-band EQ, Harman Warmth/Air tilt,
 * and BS2B crossfeed into instant 1-click output presets, plus live DSP
 * hold-to-bypass (`A/B DSP`) coordination.
 */
import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
import type { Bs2bPreset } from '$lib/features/player/playback/bs2b';
import { createUserChoice } from '$lib/stores/userChoice.svelte';
import { autoEqStore, type StoredAutoEqProfile } from './autoEq.svelte';
import { crossfeedStore } from './crossfeed.svelte';
import { eqStore, type StoredEqSettings } from './eq.svelte';

export interface GearRigProfile {
	readonly id: string;
	readonly name: string;
	readonly autoEq: StoredAutoEqProfile | null;
	readonly eq: StoredEqSettings;
	readonly warmthDb: number;
	readonly airDb: number;
	readonly headroomTrimDb?: number;
	readonly crossfeed: Bs2bPreset;
}

interface StoredGearState {
	readonly activeId: string | null;
	readonly rigs: readonly GearRigProfile[];
}

const EMPTY_GEAR: StoredGearState = { activeId: null, rigs: [] };
const MAX_RIGS = 12;

function parseGearState(raw: string | null): StoredGearState {
	if (!raw) return EMPTY_GEAR;
	try {
		const parsed = JSON.parse(raw) as Record<string, unknown>;
		if (!parsed || !Array.isArray(parsed.rigs)) return EMPTY_GEAR;
		const rigs: GearRigProfile[] = [];
		for (const item of parsed.rigs) {
			if (typeof item !== 'object' || item === null) continue;
			const r = item as Record<string, unknown>;
			if (typeof r.id !== 'string' || typeof r.name !== 'string' || !r.name.trim()) continue;
			const eqObj = r.eq as StoredEqSettings | undefined;
			if (!eqObj || !Array.isArray(eqObj.gains)) continue;
			rigs.push({
				id: r.id,
				name: r.name.trim().slice(0, 48),
				autoEq: (r.autoEq as StoredAutoEqProfile | null) ?? null,
				eq: {
					enabled: Boolean(eqObj.enabled),
					gains: eqObj.gains.map((g) => (typeof g === 'number' && Number.isFinite(g) ? g : 0)),
					activePreset: typeof eqObj.activePreset === 'string' ? eqObj.activePreset : null
				},
				warmthDb: typeof r.warmthDb === 'number' && Number.isFinite(r.warmthDb) ? r.warmthDb : 0,
				airDb: typeof r.airDb === 'number' && Number.isFinite(r.airDb) ? r.airDb : 0,
				headroomTrimDb:
					typeof r.headroomTrimDb === 'number' && Number.isFinite(r.headroomTrimDb)
						? r.headroomTrimDb
						: 0,
				crossfeed:
					r.crossfeed === 'default' || r.crossfeed === 'cmoy' || r.crossfeed === 'jmeier'
						? r.crossfeed
						: 'off'
			});
		}
		const activeId =
			typeof parsed.activeId === 'string' && rigs.some((r) => r.id === parsed.activeId)
				? parsed.activeId
				: null;
		return { activeId, rigs: rigs.slice(0, MAX_RIGS) };
	} catch {
		return EMPTY_GEAR;
	}
}

const choice = createUserChoice<StoredGearState>({
	keyPrefix: 'droppedneedle_player_gear_rigs',
	fallback: EMPTY_GEAR,
	parse: parseGearState
});

let dspBypassed = $state(false);

export const gearProfilesStore = {
	get rigs(): readonly GearRigProfile[] {
		return choice.value.rigs;
	},

	get activeId(): string | null {
		return choice.value.activeId;
	},

	get activeRig(): GearRigProfile | null {
		const id = choice.value.activeId;
		return id ? (choice.value.rigs.find((r) => r.id === id) ?? null) : null;
	},

	get dspBypassed(): boolean {
		return dspBypassed;
	},

	setDspBypass(bypassed: boolean): void {
		dspBypassed = bypassed;
		tryGetAudioEngine()?.setDspBypass(bypassed);
	},

	saveCurrentRig(name: string): GearRigProfile | null {
		const trimmed = name.trim().slice(0, 48);
		if (!trimmed) return null;
		const existing = choice.value.rigs.find((r) => r.name.toLowerCase() === trimmed.toLowerCase());
		const id =
			existing?.id ?? `rig-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
		const rig: GearRigProfile = {
			id,
			name: trimmed,
			autoEq: autoEqStore.profile,
			eq: {
				enabled: eqStore.enabled,
				gains: [...eqStore.gains],
				activePreset: eqStore.activePreset
			},
			warmthDb: autoEqStore.warmthDb,
			airDb: autoEqStore.airDb,
			headroomTrimDb: autoEqStore.headroomTrimDb,
			crossfeed: crossfeedStore.preset
		};
		const rest = choice.value.rigs.filter((r) => r.id !== id);
		choice.set({
			activeId: id,
			rigs: [rig, ...rest].slice(0, MAX_RIGS)
		});
		return rig;
	},

	applyRig(id: string): void {
		const rig = choice.value.rigs.find((r) => r.id === id);
		if (!rig) return;
		choice.set({ activeId: rig.id, rigs: choice.value.rigs });
		autoEqStore.restoreState(rig.autoEq, {
			warmthDb: rig.warmthDb,
			airDb: rig.airDb,
			headroomTrimDb: rig.headroomTrimDb ?? 0
		});
		eqStore.applyState(rig.eq);
		crossfeedStore.setPreset(rig.crossfeed);
	},

	renameRig(id: string, nextName: string): void {
		const trimmed = nextName.trim().slice(0, 48);
		if (!trimmed) return;
		choice.set({
			activeId: choice.value.activeId,
			rigs: choice.value.rigs.map((r) => (r.id === id ? { ...r, name: trimmed } : r))
		});
	},

	deleteRig(id: string): void {
		const remaining = choice.value.rigs.filter((r) => r.id !== id);
		choice.set({
			activeId: choice.value.activeId === id ? null : choice.value.activeId,
			rigs: remaining
		});
	}
};

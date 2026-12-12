import { registerUserSessionReset } from '$lib/utils/userSessionCleanup';
import {
	EQ_BAND_COUNT,
	EQ_MIN_GAIN,
	EQ_MAX_GAIN,
	EQ_PRESETS,
	type EqPresetName
} from '$lib/features/player/state/eqPresets';
import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';

const STORAGE_KEY = 'droppedneedle_eq_settings';
const PERSIST_DEBOUNCE_MS = 150;
const MAX_OUTPUT_PROFILES = 20;
const MAX_OUTPUT_NAME = 80;

interface OutputCorrection {
	name: string;
	gains: number[];
}

interface StoredEqSettings {
	enabled: boolean;
	gains: number[];
	activePreset: string | null;
	mode?: 'manual' | 'adaptive';
	adaptive?: boolean;
	outputEnabled?: boolean;
	outputName?: string;
	outputProfiles?: OutputCorrection[];
}

function clampGain(v: number): number {
	return Math.max(EQ_MIN_GAIN, Math.min(EQ_MAX_GAIN, v));
}

function isCurve(value: unknown): value is number[] {
	return (
		Array.isArray(value) &&
		value.length === EQ_BAND_COUNT &&
		value.every((gain: unknown) => typeof gain === 'number' && Number.isFinite(gain))
	);
}

function storedOutputProfiles(value: unknown): OutputCorrection[] {
	if (!Array.isArray(value)) return [];
	const profiles: OutputCorrection[] = [];
	for (const profile of value.slice(0, MAX_OUTPUT_PROFILES)) {
		if (!profile || typeof profile.name !== 'string' || !isCurve(profile.gains)) continue;
		const name = profile.name.trim();
		if (!name || name.length > MAX_OUTPUT_NAME) continue;
		const correction = { name, gains: profile.gains.map(clampGain) };
		const index = profiles.findIndex((entry) => entry.name === name);
		if (index === -1) profiles.push(correction);
		else profiles[index] = correction;
	}
	return profiles;
}

function loadFromStorage(): StoredEqSettings | null {
	if (typeof window === 'undefined') return null;
	try {
		const raw = localStorage.getItem(STORAGE_KEY);
		if (!raw) return null;
		const parsed = JSON.parse(raw);
		if (
			typeof parsed !== 'object' ||
			parsed === null ||
			typeof parsed.enabled !== 'boolean' ||
			!isCurve(parsed.gains)
		) {
			return null;
		}
		return {
			enabled: parsed.enabled,
			gains: parsed.gains.map(clampGain),
			activePreset: typeof parsed.activePreset === 'string' ? parsed.activePreset : null,
			mode:
				parsed.mode === 'manual' || parsed.mode === 'adaptive'
					? parsed.mode
					: parsed.adaptive === true || parsed.outputEnabled === true
						? 'adaptive'
						: 'manual',
			adaptive: parsed.adaptive === true,
			outputEnabled: parsed.outputEnabled === true,
			outputName: typeof parsed.outputName === 'string' ? parsed.outputName : undefined,
			outputProfiles: storedOutputProfiles(parsed.outputProfiles)
		};
	} catch {
		return null;
	}
}

function createEqStore() {
	const stored = loadFromStorage();

	let enabled = $state(stored?.enabled ?? false);
	let gains = $state<number[]>(stored?.gains ?? Array.from({ length: EQ_BAND_COUNT }, () => 0));
	let activePreset = $state<string | null>(stored?.activePreset ?? 'Flat');
	let mode = $state(stored?.mode ?? 'manual');
	let musicEnabled = $state(stored?.adaptive ?? false);
	let adaptiveGains = $state<readonly number[]>(EQ_PRESETS.Flat);
	let adaptiveName = $state<string | null>(null);
	let outputEnabled = $state(stored?.outputEnabled ?? false);
	let outputName = $state(stored?.outputName ?? '');
	let outputProfiles = $state<OutputCorrection[]>(stored?.outputProfiles ?? []);
	const outputProfile = $derived(outputProfiles.find((profile) => profile.name === outputName));
	const musicGains = $derived(musicEnabled ? adaptiveGains : EQ_PRESETS.Flat);
	const appliedGains = $derived(
		mode === 'manual'
			? gains
			: outputEnabled && outputProfile
				? musicGains.map((gain, index) => clampGain(gain + outputProfile.gains[index]))
				: musicGains
	);
	let persistTimer: ReturnType<typeof setTimeout> | null = null;

	function syncToEngine(): void {
		const engine = tryGetAudioEngine();
		if (!engine) return;
		if (enabled) {
			engine.setAllGains(appliedGains, mode === 'adaptive');
		} else {
			engine.setEnabled(false, [...appliedGains]);
		}
	}

	function schedulePersist(): void {
		if (typeof window === 'undefined') return;
		if (persistTimer) clearTimeout(persistTimer);
		persistTimer = setTimeout(() => {
			persistTimer = null;
			localStorage.setItem(
				STORAGE_KEY,
				JSON.stringify({
					enabled,
					gains,
					activePreset,
					mode,
					adaptive: musicEnabled,
					outputEnabled,
					outputName,
					outputProfiles
				})
			);
		}, PERSIST_DEBOUNCE_MS);
	}

	function detectPreset(): void {
		for (const [name, preset] of Object.entries(EQ_PRESETS)) {
			if (preset.every((v, i) => v === gains[i])) {
				activePreset = name;
				return;
			}
		}
		activePreset = null;
	}

	function toggleEq(): void {
		enabled = !enabled;
		syncToEngine();
		schedulePersist();
	}

	function setBandGain(index: number, dB: number): void {
		if (index < 0 || index >= EQ_BAND_COUNT) return;
		gains[index] = clampGain(dB);
		detectPreset();
		syncToEngine();
		schedulePersist();
	}

	function applyPreset(name: EqPresetName): void {
		const preset = EQ_PRESETS[name];
		if (!preset) return;
		gains = [...preset];
		activePreset = name;
		syncToEngine();
		schedulePersist();
	}

	function applyGains(curve: readonly number[]): void {
		if (curve.length !== EQ_BAND_COUNT || !curve.every(Number.isFinite)) return;
		gains = curve.map(clampGain);
		detectPreset();
		syncToEngine();
		schedulePersist();
	}

	function setMode(value: 'manual' | 'adaptive'): void {
		mode = value;
		syncToEngine();
		schedulePersist();
	}

	function setMusicEnabled(enabled: boolean): void {
		musicEnabled = enabled;
		syncToEngine();
		schedulePersist();
	}

	function applyAdaptive(curve: readonly number[] | undefined, name: string | null): void {
		adaptiveGains = curve ?? EQ_PRESETS.Flat;
		adaptiveName = name;
		if (mode === 'adaptive' && musicEnabled) syncToEngine();
	}

	function setOutputEnabled(value: boolean): void {
		outputEnabled = value;
		syncToEngine();
		schedulePersist();
	}

	function selectOutput(name: string): void {
		outputName = name;
		syncToEngine();
		schedulePersist();
	}

	function addOutput(name: string): boolean {
		const trimmed = name.trim();
		if (
			!trimmed ||
			trimmed.length > MAX_OUTPUT_NAME ||
			outputProfiles.length >= MAX_OUTPUT_PROFILES ||
			outputProfiles.some((profile) => profile.name === trimmed)
		)
			return false;
		outputProfiles.push({ name: trimmed, gains: [...EQ_PRESETS.Flat] });
		selectOutput(trimmed);
		return true;
	}

	function removeOutput(name = outputName): void {
		outputProfiles = outputProfiles.filter((profile) => profile.name !== name);
		if (outputName === name) selectOutput('');
		else schedulePersist();
	}

	function setOutputBandGain(index: number, gain: number): void {
		if (!outputProfile || index < 0 || index >= EQ_BAND_COUNT || !Number.isFinite(gain)) return;
		outputProfile.gains[index] = clampGain(gain);
		syncToEngine();
		schedulePersist();
	}

	function resetToFlat(): void {
		applyPreset('Flat');
	}

	function replayToEngine(): void {
		syncToEngine();
	}

	// Apply initial state to engine if already connected
	syncToEngine();

	return {
		get enabled() {
			return enabled;
		},
		get gains(): readonly number[] {
			return gains;
		},
		get activePreset() {
			return activePreset;
		},
		get mode() {
			return mode;
		},
		get musicEnabled() {
			return musicEnabled;
		},
		get adaptive() {
			return mode === 'adaptive' && musicEnabled;
		},
		get adaptiveName() {
			return adaptiveName;
		},
		get appliedGains() {
			return appliedGains;
		},
		get outputEnabled() {
			return outputEnabled;
		},
		get outputProfile() {
			return outputProfile;
		},
		get outputNames() {
			return outputProfiles.map(({ name }) => name);
		},
		setOutputEnabled,
		selectOutput,
		addOutput,
		removeOutput,
		setOutputBandGain,
		setMode,
		setMusicEnabled,
		applyAdaptive,
		toggleEq,
		setBandGain,
		applyPreset,
		applyGains,
		resetToFlat,
		replayToEngine
	};
}

export const eqStore = createEqStore();
registerUserSessionReset(() => eqStore.applyAdaptive(undefined, null));

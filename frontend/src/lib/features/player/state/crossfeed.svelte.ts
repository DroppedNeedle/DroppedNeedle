/**
 * Per-device BS2B headphone crossfeed state, scoped per signed-in user via
 * `createUserChoice`. Reads mono-source status from `playbackTelemetry` so
 * `player.svelte.ts` never pulls this module into the Home bundle.
 */
import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
import type { Bs2bPreset } from '$lib/features/player/playback/bs2b';
import { createUserChoice } from '$lib/stores/userChoice.svelte';
import { dspActiveHint } from './dspActiveHint.svelte';
import { playbackTelemetry } from './playbackTelemetry.svelte';

const VALID_PRESETS = new Set<Bs2bPreset>(['off', 'default', 'cmoy', 'jmeier']);

function parsePreset(raw: string | null): Bs2bPreset {
	if (!raw) return 'off';
	try {
		const parsed = JSON.parse(raw) as unknown;
		if (typeof parsed === 'string' && VALID_PRESETS.has(parsed as Bs2bPreset)) {
			return parsed as Bs2bPreset;
		}
	} catch {
		if (VALID_PRESETS.has(raw as Bs2bPreset)) return raw as Bs2bPreset;
	}
	return 'off';
}

const choice = createUserChoice<Bs2bPreset>({
	keyPrefix: 'droppedneedle_player_crossfeed',
	fallback: 'off',
	parse: parsePreset
});

function pushToEngine(preset: Bs2bPreset): void {
	dspActiveHint.sync({
		crossfeed: preset !== 'off' && !playbackTelemetry.monoSource && crossfeedStore.supported
	});
	const engine = tryGetAudioEngine();
	if (!engine) return;
	engine.setMonoBypass(playbackTelemetry.monoSource);
	engine.setCrossfeed(preset);
}

export const crossfeedStore = {
	get preset(): Bs2bPreset {
		return choice.value;
	},

	get active(): boolean {
		return choice.value !== 'off' && !playbackTelemetry.monoSource && this.supported;
	},

	get monoBypass(): boolean {
		return playbackTelemetry.monoSource;
	},

	get supported(): boolean {
		const engine = tryGetAudioEngine();
		if (engine) return engine.supportsCrossfeed;
		return (
			typeof AudioContext !== 'undefined' &&
			typeof AudioContext.prototype?.createIIRFilter === 'function'
		);
	},

	setPreset(next: Bs2bPreset): void {
		choice.set(next);
		pushToEngine(next);
	},

	setMonoBypass(isMono: boolean): void {
		playbackTelemetry.setMonoSource(isMono);
		tryGetAudioEngine()?.setMonoBypass(isMono);
		dspActiveHint.sync({ crossfeed: crossfeedStore.active });
	},

	replayToEngine(): void {
		pushToEngine(choice.value);
	}
};

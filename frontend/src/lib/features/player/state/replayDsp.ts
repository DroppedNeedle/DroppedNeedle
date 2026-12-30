import { eqStore } from './eq.svelte';
import { autoEqStore } from './autoEq.svelte';
import { crossfeedStore } from './crossfeed.svelte';
import { dspActiveHint } from './dspActiveHint.svelte';

/** Replays persisted per-device EQ, AutoEQ, tilt/trim, and BS2B settings into the Web Audio engine. */
export function replayDsp(): void {
	eqStore.replayToEngine();
	autoEqStore.replayToEngine();
	crossfeedStore.replayToEngine();
	dspActiveHint.sync({
		eq: eqStore.enabled && eqStore.gains.some((g) => Math.abs(g) > 0.01),
		autoEq: autoEqStore.active || autoEqStore.hasTilt || autoEqStore.hasHeadroomTrim,
		crossfeed: crossfeedStore.active
	});
}

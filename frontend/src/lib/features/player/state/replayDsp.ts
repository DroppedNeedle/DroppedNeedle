import { eqStore } from './eq.svelte';
import { autoEqStore } from './autoEq.svelte';
import { crossfeedStore } from './crossfeed.svelte';

/** Replays persisted per-device EQ, AutoEQ, and BS2B settings into the Web Audio engine. */
export function replayDsp(): void {
	eqStore.replayToEngine();
	autoEqStore.replayToEngine();
	crossfeedStore.replayToEngine();
}

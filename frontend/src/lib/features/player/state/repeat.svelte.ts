// The player's Repeat: off, the whole queue again from the top, or the
// track playing again when it ends. Kept per user in this browser, so it
// stays on for the next queue.
import { createUserChoice } from '$lib/stores/userChoice.svelte';

export type RepeatMode = 'off' | 'queue' | 'one';

const MODES: readonly RepeatMode[] = ['off', 'queue', 'one'];

export const REPEAT_LABELS: Record<RepeatMode, string> = {
	off: 'Repeat: off',
	queue: 'Repeat: queue',
	one: 'Repeat: this track'
};

const choice = createUserChoice<RepeatMode>({
	keyPrefix: 'droppedneedle_player_repeat',
	fallback: 'off',
	parse: (raw) => MODES.find((mode) => mode === raw) ?? 'off',
	serialize: (mode) => mode
});

export const repeat = {
	set: (mode: RepeatMode) => choice.set(mode),
	get mode(): RepeatMode {
		return choice.value;
	},

	/** Off, then the queue, then this track, then off again. */
	cycle(): void {
		choice.set(MODES[(MODES.indexOf(choice.value) + 1) % MODES.length]);
	}
};

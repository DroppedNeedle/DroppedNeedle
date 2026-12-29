import type { QueueDjSelection } from '$lib/features/player/playback/types';
import { createUserChoice, type UserChoice } from '$lib/stores/userChoice.svelte';

export const QUEUE_DJ_MODE_KEY_PREFIX = 'droppedneedle_queue_dj_mode';

const MODE_LABELS: Record<QueueDjSelection, string> = {
	off: 'Off',
	bridge: 'Bridge',
	freeze: 'Freeze',
	deep_cut: 'Deep Cut',
	lineage: 'Lineage',
	arc: 'Arc',
	timepiece: 'Timepiece',
	scout: 'Scout'
};

export function isQueueDjMode(value: string): value is QueueDjSelection {
	return Object.prototype.hasOwnProperty.call(MODE_LABELS, value);
}

/**
 * Parses a stored Queue DJ mode string, stripping legacy JSON quotes
 * (e.g. `'"bridge"'` -> `'bridge'`, `'"off"'` -> `'off'`).
 */
export function parseQueueDjMode(raw: string | null | undefined): QueueDjSelection {
	if (!raw) return 'off';
	let cleaned = raw.trim();
	if (cleaned.startsWith('"') && cleaned.endsWith('"') && cleaned.length >= 2) {
		cleaned = cleaned.slice(1, -1).trim();
	}
	return isQueueDjMode(cleaned) ? cleaned : 'off';
}

export function queueDjLabel(mode: QueueDjSelection): string {
	return MODE_LABELS[mode] ?? 'Off';
}

export function createQueueDjModeChoice(): UserChoice<QueueDjSelection> {
	return createUserChoice<QueueDjSelection>({
		keyPrefix: QUEUE_DJ_MODE_KEY_PREFIX,
		fallback: 'off',
		parse: parseQueueDjMode,
		serialize: (v) => v
	});
}

/** Lightweight reactive mode choice so Player.svelte and Turntable.svelte stay off queueDj.svelte.ts. */
export const queueDjModeChoice = createQueueDjModeChoice();

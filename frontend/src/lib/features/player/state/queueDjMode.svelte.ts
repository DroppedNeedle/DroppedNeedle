import type { QueueDjSelection } from '$lib/features/player/playback/types';
import { createUserChoice, type UserChoice } from '$lib/stores/userChoice.svelte';

export const QUEUE_DJ_MODE_KEY_PREFIX = 'droppedneedle_queue_dj_mode';

export interface QueueDjOption {
	id: QueueDjSelection;
	label: string;
	hint: string;
}

export const QUEUE_DJ_MODES: readonly QueueDjOption[] = [
	{ id: 'off', label: 'Off', hint: 'Auto-steer Up Next by sound' },
	{ id: 'bridge', label: 'Bridge', hint: 'Smooths jumps between albums in your queue' },
	{ id: 'freeze', label: 'Freeze', hint: 'Holds the sonic mood of the locked track' },
	{ id: 'deep_cut', label: 'Deep Cut', hint: 'Finds unplayed tracks from your library' },
	{ id: 'lineage', label: 'Lineage', hint: 'Follows band members and collaborations' },
	{ id: 'scout', label: 'Scout', hint: 'Pulls nearby tracks from outside your library' }
] as const;

const VALID_MODES = new Set<string>(QUEUE_DJ_MODES.map((m) => m.id));

export function isQueueDjMode(value: string): value is QueueDjSelection {
	return VALID_MODES.has(value);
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
	return VALID_MODES.has(cleaned) ? (cleaned as QueueDjSelection) : 'off';
}

export function queueDjLabel(mode: QueueDjSelection): string {
	return QUEUE_DJ_MODES.find((m) => m.id === mode)?.label ?? 'Off';
}

export function createQueueDjModeChoice(): UserChoice<QueueDjSelection> {
	return createUserChoice<QueueDjSelection>({
		keyPrefix: QUEUE_DJ_MODE_KEY_PREFIX,
		fallback: 'off',
		parse: parseQueueDjMode,
		serialize: (v) => v
	});
}

/** Shared lightweight reactive mode choice so Player.svelte can show the active DJ beacon without importing queueDj.svelte.ts. */
export const queueDjModeChoice = createQueueDjModeChoice();

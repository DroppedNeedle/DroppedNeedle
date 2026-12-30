import type { components } from '$lib/api/v3/openapi';
import type { QueueDjSelection } from '$lib/features/player/playback/types';
import { createUserChoice, type UserChoice } from '$lib/stores/userChoice.svelte';
export { djTraceHref } from './djTraceHref';

export type DjDrift = components['schemas']['DjDrift'];
export type DjFamiliarity = components['schemas']['DjFamiliarity'];
export type ArcDirection = components['schemas']['ArcDirection'];

export const QUEUE_DJ_DRIFT_KEY_PREFIX = 'droppedneedle_queue_dj_drift';
export const QUEUE_DJ_FAMILIARITY_KEY_PREFIX = 'droppedneedle_queue_dj_familiarity';
export const QUEUE_DJ_ARC_DIR_KEY_PREFIX = 'droppedneedle_queue_dj_arc_dir';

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
	{ id: 'arc', label: 'Arc', hint: 'Gently ramps energy up or down over upcoming picks' },
	{ id: 'timepiece', label: 'Timepiece', hint: 'Stays close in sound and release era' },
	{ id: 'scout', label: 'Scout', hint: 'Pulls nearby tracks from outside your library' }
] as const;

export const DJ_DRIFT_OPTIONS: { value: DjDrift; label: string }[] = [
	{ value: 'tight', label: 'Tight' },
	{ value: 'balanced', label: 'Balanced' },
	{ value: 'adventurous', label: 'Wide' }
];

export const DJ_FAMILIARITY_OPTIONS: { value: DjFamiliarity; label: string }[] = [
	{ value: 'favorites', label: 'Favorites' },
	{ value: 'mixed', label: 'Mixed' },
	{ value: 'deep_cuts', label: 'Deep cuts' }
];

export const DJ_ARC_DIRECTION_OPTIONS: { value: ArcDirection; label: string }[] = [
	{ value: 'rise', label: 'Energy rise' },
	{ value: 'wind_down', label: 'Wind down' }
];

const VALID_DRIFTS = new Set<string>(DJ_DRIFT_OPTIONS.map((o) => o.value));
const VALID_FAMILIARITIES = new Set<string>(DJ_FAMILIARITY_OPTIONS.map((o) => o.value));
const VALID_ARC_DIRS = new Set<string>(DJ_ARC_DIRECTION_OPTIONS.map((o) => o.value));

export function createQueueDjDriftChoice(): UserChoice<DjDrift> {
	return createUserChoice<DjDrift>({
		keyPrefix: QUEUE_DJ_DRIFT_KEY_PREFIX,
		fallback: 'balanced',
		parse: (raw) => (raw && VALID_DRIFTS.has(raw.trim()) ? (raw.trim() as DjDrift) : 'balanced'),
		serialize: (v) => v
	});
}

export function createQueueDjFamiliarityChoice(): UserChoice<DjFamiliarity> {
	return createUserChoice<DjFamiliarity>({
		keyPrefix: QUEUE_DJ_FAMILIARITY_KEY_PREFIX,
		fallback: 'mixed',
		parse: (raw) =>
			raw && VALID_FAMILIARITIES.has(raw.trim()) ? (raw.trim() as DjFamiliarity) : 'mixed',
		serialize: (v) => v
	});
}

export function createQueueDjArcDirectionChoice(): UserChoice<ArcDirection> {
	return createUserChoice<ArcDirection>({
		keyPrefix: QUEUE_DJ_ARC_DIR_KEY_PREFIX,
		fallback: 'rise',
		parse: (raw) => (raw && VALID_ARC_DIRS.has(raw.trim()) ? (raw.trim() as ArcDirection) : 'rise'),
		serialize: (v) => v
	});
}

export const queueDjDriftChoice = createQueueDjDriftChoice();
export const queueDjFamiliarityChoice = createQueueDjFamiliarityChoice();
export const queueDjArcDirectionChoice = createQueueDjArcDirectionChoice();

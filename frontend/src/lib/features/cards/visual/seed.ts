// A shuffle that holds still: a source that "changes each day" or "each
// week" reads its list with a seed made from the date, so every visit that
// day (or week) draws the same albums, and the next day draws new ones.
import type { CardSettingValue, VisualSource } from '../queries/cards.svelte';

/** FNV-1a over the text's UTF-8 bytes, as an unsigned 32-bit number. */
export function fnv1a32(text: string): number {
	let hash = 0x811c9dc5;
	for (const byte of new TextEncoder().encode(text)) {
		hash ^= byte;
		hash = Math.imul(hash, 0x01000193) >>> 0;
	}
	return hash >>> 0;
}

const pad = (value: number) => String(value).padStart(2, '0');

/** The local date: "2026-12-06". */
export function dayKey(date: Date): string {
	return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** The ISO week of the local date: "2026-W49". */
export function weekKey(date: Date): string {
	const day = new Date(date.getFullYear(), date.getMonth(), date.getDate());
	// Thursday of this week decides its year
	const weekday = (day.getDay() + 6) % 7;
	day.setDate(day.getDate() - weekday + 3);
	const firstThursday = new Date(day.getFullYear(), 0, 4);
	const week =
		1 +
		Math.round(
			((day.getTime() - firstThursday.getTime()) / 86_400_000 -
				3 +
				((firstThursday.getDay() + 6) % 7)) /
				7
		);
	return `${day.getFullYear()}-W${pad(week)}`;
}

// one shuffle for the whole visit: a new page load draws again
const VISIT_SEED = (() => {
	const bytes = new Uint32Array(1);
	globalThis.crypto?.getRandomValues?.(bytes);
	return bytes[0] ?? 0;
})();

/** The seed a "changes" setting reads with; none for any other value. */
export function seedFor(changes: unknown, now: Date = new Date()): number | undefined {
	if (changes === 'day') return fnv1a32(dayKey(now));
	if (changes === 'week') return fnv1a32(weekKey(now));
	if (changes === 'visit') return VISIT_SEED;
	return undefined;
}

/** The parameters a source reads with: its own, the shuffle's seed in place of `changes`. */
export function readParams(
	source: Pick<VisualSource, 'params'>,
	now: Date = new Date()
): Record<string, CardSettingValue> {
	const params: Record<string, CardSettingValue> = { ...(source.params ?? {}) };
	const changes = params.changes;
	delete params.changes;
	if (params.sort === 'random') {
		const seed = seedFor(changes, now);
		if (seed !== undefined) params.seed = seed;
	}
	return params;
}

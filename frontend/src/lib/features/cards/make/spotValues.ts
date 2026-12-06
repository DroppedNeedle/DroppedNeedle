// One spot's settings as they are saved: only the card's own settings, each
// in its declared type, a number whole and inside its bounds. A value that
// does not fit is left out, so the spot falls back to the card's default.
import type { CardSettingSpec, CardSettingValue } from '../queries/cards.svelte';

export function cleanSpotSettings(
	specs: readonly CardSettingSpec[],
	values: Record<string, CardSettingValue | null | undefined>
): Record<string, CardSettingValue> {
	const kept: Record<string, CardSettingValue> = {};
	for (const spec of specs) {
		const value = values[spec.id];
		if (value === undefined || value === null) continue;
		switch (spec.type) {
			case 'number': {
				// an empty string would read as 0
				if (typeof value === 'string' && value.trim() === '') break;
				const number = typeof value === 'number' ? value : Number(value);
				if (typeof value === 'boolean' || !Number.isFinite(number)) break;
				let whole = Math.trunc(number);
				if (spec.min !== undefined && spec.min !== null) whole = Math.max(spec.min, whole);
				if (spec.max !== undefined && spec.max !== null) whole = Math.min(spec.max, whole);
				kept[spec.id] = whole;
				break;
			}
			case 'switch':
				if (typeof value === 'boolean') kept[spec.id] = value;
				break;
			case 'choice':
				if (typeof value === 'string' && (spec.options ?? []).includes(value)) {
					kept[spec.id] = value;
				}
				break;
			case 'text':
				if (typeof value === 'string') kept[spec.id] = value.slice(0, spec.max_length ?? 140);
				break;
			default:
				if (typeof value === 'string' && value !== '') kept[spec.id] = value;
		}
	}
	return kept;
}

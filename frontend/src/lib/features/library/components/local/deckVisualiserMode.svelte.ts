/**
 * Per-user visualiser mode for the Listening Room deck:
 * - `'spectrum'`: 32-bar frequency analyser
 * - `'vu'`: dual-channel stereo LED bar VU meter
 * - `'analog_vu'`: cream-paper analog twin-needle VU dials (-20..+3 dB)
 * - `'phase'`: stereo Lissajous goniometer phase scope + correlation bar
 */
import { createUserChoice } from '$lib/stores/userChoice.svelte';

export type DeckVisualiserMode = 'spectrum' | 'vu' | 'analog_vu' | 'phase';

const VALID_MODES = new Set<DeckVisualiserMode>(['spectrum', 'vu', 'analog_vu', 'phase']);

function parseMode(raw: string | null): DeckVisualiserMode {
	if (!raw) return 'spectrum';
	try {
		const parsed = JSON.parse(raw) as unknown;
		if (typeof parsed === 'string' && VALID_MODES.has(parsed as DeckVisualiserMode)) {
			return parsed as DeckVisualiserMode;
		}
	} catch {
		if (VALID_MODES.has(raw as DeckVisualiserMode)) return raw as DeckVisualiserMode;
	}
	return 'spectrum';
}

export const deckVisualiserMode = createUserChoice<DeckVisualiserMode>({
	keyPrefix: 'droppedneedle_deck_visualiser',
	fallback: 'spectrum',
	parse: parseMode
});

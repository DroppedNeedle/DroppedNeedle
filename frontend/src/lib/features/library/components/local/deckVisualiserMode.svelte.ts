/**
 * Per-user visualiser mode for the Listening Room deck: `'spectrum'` (classic
 * 32-bar frequency analyser) or `'vu'` (dual-channel stereo RMS/peak-hold VU).
 */
import { createUserChoice } from '$lib/stores/userChoice.svelte';

export type DeckVisualiserMode = 'spectrum' | 'vu';

export const deckVisualiserMode = createUserChoice<DeckVisualiserMode>({
	keyPrefix: 'droppedneedle_deck_visualiser',
	fallback: 'spectrum',
	parse: (raw) => {
		if (!raw) return 'spectrum';
		try {
			const parsed = JSON.parse(raw) as unknown;
			if (parsed === 'vu' || parsed === 'spectrum') return parsed;
		} catch {
			if (raw === 'vu' || raw === 'spectrum') return raw;
		}
		return 'spectrum';
	}
});

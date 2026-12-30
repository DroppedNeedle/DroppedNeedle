import { createUserChoice } from '$lib/stores/userChoice.svelte';
import type { LyricLayer, LyricLine, LyricWord } from '$lib/features/player/queries/types';

/**
 * Per-user preference for optional translation/pronunciation sub-lines in
 * `LyricsView`. `'off'` hides secondary layers; any other string names the
 * chosen `<kind>:<lang>` layer so turning translations on persists across tracks.
 */
export const lyricsLayerChoice = createUserChoice<string>({
	keyPrefix: 'dn_lyrics_layer',
	fallback: 'off',
	parse: (raw) => {
		if (!raw) return 'off';
		try {
			const parsed: unknown = JSON.parse(raw);
			return typeof parsed === 'string' && parsed.length > 0 ? parsed : 'off';
		} catch {
			return raw.length > 0 ? raw : 'off';
		}
	}
});

/** Stable key identifying a secondary lyric layer. */
export function layerKey(layer: Pick<LyricLayer, 'kind' | 'lang'>): string {
	return `${layer.kind}:${layer.lang ?? 'und'}`;
}

/** Compact label for the footer toggle button (plain hyphens, no em-dashes). */
export function layerLabel(layer: Pick<LyricLayer, 'kind' | 'lang'>): string {
	const kindLabel = layer.kind === 'pronunciation' ? 'Pronunciation' : 'Translation';
	const lang = layer.lang?.trim();
	if (!lang || lang.toLowerCase() === 'und') return kindLabel;
	return `${kindLabel}: ${lang.toUpperCase()}`;
}

/** Resolve the active layer from available layers and the user's saved choice. */
export function resolveActiveLayer(
	layers: readonly LyricLayer[],
	preference: string
): LyricLayer | null {
	if (layers.length === 0 || preference === 'off') return null;
	const exact = layers.find((layer) => layerKey(layer) === preference);
	if (exact) return exact;
	const preferredKind = preference.split(':')[0];
	const sameKind = layers.find((layer) => layer.kind === preferredKind);
	return sameKind ?? layers[0];
}

/** Cycle through `off -> layer[0] -> ... -> off`. */
export function nextLayerPreference(
	layers: readonly LyricLayer[],
	active: LyricLayer | null
): string {
	if (layers.length === 0) return 'off';
	if (!active) return layerKey(layers[0]);
	const idx = layers.indexOf(active);
	if (idx < 0 || idx + 1 >= layers.length) return 'off';
	return layerKey(layers[idx + 1]);
}

/**
 * Align a translation/pronunciation layer's lines to the main timed lines.
 * Uses 1-to-1 index mapping when counts and timestamps align, otherwise
 * matches each main line to the layer line at the same start timestamp (+/- 50ms).
 */
export function alignLayerLines(
	mainLines: readonly LyricLine[],
	layer: LyricLayer | null
): (string | null)[] {
	if (!layer || mainLines.length === 0) return mainLines.map(() => null);

	const layerLines = layer.lines;
	if (layerLines.length === mainLines.length) {
		const indexAligned = mainLines.every((main, i) => {
			const a = main.start_seconds;
			const b = layerLines[i].start_seconds;
			if (a == null || b == null) return true;
			return Math.abs(a - b) <= 0.05;
		});
		if (indexAligned) {
			return layerLines.map((l) => (l.text.trim().length > 0 ? l.text : null));
		}
	}

	const used = new Array<boolean>(layerLines.length).fill(false);
	return mainLines.map((main) => {
		const target = main.start_seconds;
		if (target == null) return null;
		let bestIdx = -1;
		let bestDelta = 0.051;
		for (let j = 0; j < layerLines.length; j++) {
			if (used[j]) continue;
			const candidate = layerLines[j].start_seconds;
			if (candidate == null) continue;
			const delta = Math.abs(candidate - target);
			if (delta < bestDelta) {
				bestDelta = delta;
				bestIdx = j;
			}
		}
		if (bestIdx < 0) return null;
		used[bestIdx] = true;
		const text = layerLines[bestIdx].text;
		return text.trim().length > 0 ? text : null;
	});
}

export type WordCueState = 'upcoming' | 'active' | 'sung';

/** Compute a single word segment's state and normalized progress [0, 1]. */
export function evaluateWordCue(
	word: Pick<LyricWord, 'start_seconds' | 'end_seconds'>,
	time: number
): { state: WordCueState; progress: number } {
	const duration = word.end_seconds - word.start_seconds;
	if (duration <= 0) {
		return time >= word.start_seconds
			? { state: 'sung', progress: 1 }
			: { state: 'upcoming', progress: 0 };
	}
	if (time < word.start_seconds) return { state: 'upcoming', progress: 0 };
	if (time >= word.end_seconds) return { state: 'sung', progress: 1 };
	return {
		state: 'active',
		progress: Math.min(1, Math.max(0, (time - word.start_seconds) / duration))
	};
}

/** Compact mono timestamp `m:ss` for lyric line seek hints. */
export function formatLyricTimestamp(seconds: number): string {
	const total = Math.max(0, Math.floor(seconds));
	const mins = Math.floor(total / 60);
	const secs = total % 60;
	return `${mins}:${secs.toString().padStart(2, '0')}`;
}

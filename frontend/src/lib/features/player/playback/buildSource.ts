import { createPlaybackSource, ensureSourceModule } from './createSource';
import { askWhyRefused } from './streamRefusal';
import { streamUrlFor } from './streamUrl';
import { browserPlays, transcodeTarget, type TranscodeFormat } from './transcodeTarget';
import type { PlaybackSource, QueueItem, SourceType } from './types';

/** Why a track cannot play here: the note the player shows and the queue marks it with. */
export type UnplayableReason = 'converting_off' | 'cannot_convert' | 'conversion_failed';

/** Stable key identifying a track under its current playback source. */
export function itemSourceKey(item: QueueItem): string {
	return `${item.sourceType}:${item.trackSourceId}`;
}

/** Next alternate source available for `item`, or null when none can take over. */
export function nextFallbackSource(item: QueueItem): SourceType | null {
	const alternates = (item.availableSources ?? []).filter(
		(s) => s !== item.sourceType && item.sourceIds?.[s]
	);
	return alternates[0] ?? null;
}

/**
 * Why this item cannot play here, or null: it failed already, or the browser
 * cannot play its format, the server is not converting and no other source has it.
 */
export function resolveUnplayableReason(
	item: QueueItem,
	knownMap: Record<string, UnplayableReason>,
	conversion: string | null
): UnplayableReason | null {
	const known = knownMap[itemSourceKey(item)];
	if (known) return known;
	if (!needsConversion(item) || nextFallbackSource(item)) return null;
	if (conversion === 'off') return 'converting_off';
	if (conversion === 'unavailable') return 'cannot_convert';
	return null;
}

/** A track's source as built, before any of it is the player's. */
export interface BuiltSource {
	source: PlaybackSource;
	url: string | undefined;
	format: TranscodeFormat | null;
	seekable: boolean;
	/** Where it plays from without a seek, in seconds: only a conversion starts past 0. */
	start: number;
}

/** The browser cannot play this item's original, so it plays only as a conversion. */
export function needsConversion(item: QueueItem): boolean {
	return (
		item.sourceType !== 'youtube' && item.sourceType !== 'preview' && !browserPlays(item.format)
	);
}

export { ensureSourceModule };

/**
 * Builds the playback source for `item` on a free deck, touching none of the
 * player's state: the load that plays it applies what it says. Call
 * `ensureSourceModule(item.sourceType)` ahead of `youtube` or `preview` loads.
 */
export function buildPlaybackSource(
	item: QueueItem,
	directFailed: boolean,
	start = 0,
	onNotConverting?: () => Promise<unknown>
): BuiltSource {
	if (item.sourceType === 'youtube') {
		return {
			source: createPlaybackSource('youtube'),
			url: undefined,
			format: null,
			seekable: true,
			start: 0
		};
	}

	if (item.sourceType === 'preview') {
		const query = item.discoverPreviewQuery ?? {
			artist: item.artistName,
			title: item.trackName
		};
		return {
			source: createPlaybackSource('preview', { query }),
			url: undefined,
			format: null,
			seekable: true,
			start: 0
		};
	}

	const sourceType = item.sourceType;
	const format = transcodeTarget(item.format, directFailed);
	const url = streamUrlFor(item, format ? { format } : undefined);
	const source = createPlaybackSource(sourceType, {
		url: url!,
		seekable: true,
		whyRefused: async (failed) => {
			const why = await askWhyRefused(failed, sourceType !== 'local');
			// Converting stopped since it was read: whether it is off or cannot is read again.
			if (why === 'not_converting') await onNotConverting?.();
			return why;
		},
		transcode: format
			? {
					duration: item.duration ?? 0,
					start,
					urlAt: (seconds) =>
						streamUrlFor(
							{ sourceType, trackSourceId: item.trackSourceId },
							{ format, start_seconds: seconds }
						)
				}
			: undefined
	});
	return {
		source,
		url,
		format,
		seekable: source.isSeekable?.() ?? true,
		start: format ? start : 0
	};
}

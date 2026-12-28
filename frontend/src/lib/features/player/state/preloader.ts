/**
 * Next-track idle-deck preloader for `player.svelte.ts`.
 *
 * Preloads the upcoming track ahead of track end or Smart Fade start on the
 * idle `<audio>` deck so transitions wait on nothing, and drops the preload
 * when the listener seeks back or changes what plays next.
 */
import {
	buildPlaybackSource,
	needsConversion,
	type BuiltSource,
	type UnplayableReason
} from '$lib/features/player/playback/buildSource';
import { edgesOf } from '$lib/features/player/playback/fadeWindow';
import type { LevelDecision } from '$lib/features/player/playback/levelling';
import { NativeAudioSource } from '$lib/features/player/playback/NativeAudioSource';
import type { Preload } from '$lib/features/player/playback/transition';
import type { PlaybackSource, QueueItem } from '$lib/features/player/playback/types';
import type { Conversion } from '$lib/features/player/queries/conversion';
import type { TrackLoudness } from '$lib/features/player/queries/loudness';
import type { Step } from './playerQueueOps';

// The next track loads this long before the current one ends, or this long
// before a crossfade that starts earlier.
const PRELOAD_LEAD_S = 30;
const PRELOAD_BEFORE_FADE_S = 15;
// Sought back this far past the preload's time, the preload is dropped.
const PRELOAD_RELEASE_S = 15;

export interface PreloaderDeps {
	isCurrent(gen: number): boolean;
	getGeneration(): number;
	getCurrentSource(): PlaybackSource | null;
	getQueue(): QueueItem[];
	getCurrentIndex(): number;
	getDuration(): number;
	getProgress(): number;
	getVolume(): number;
	getUpcoming(): QueueItem | null;
	pickEnd(cb: (result: { step: Step | null }) => void): void;
	unplayableReasonFor(item: QueueItem): UnplayableReason | null;
	readConversion(fresh?: boolean): Promise<Conversion | null>;
	sharedPasses(): number | undefined;
	levels: {
		ahead(
			item: QueueItem,
			previous: QueueItem | null
		): Promise<{ factor: number; decision: LevelDecision; loudness: TrackLoudness | null }>;
		set(source: PlaybackSource, decision: LevelDecision): void;
	};
	transition: {
		readonly preload: Preload | null;
		hasTail(): boolean;
		earliestStart(length: number): number;
		drop(): void;
		prepare(preload: Preload): void;
	};
}

export function createPreloader(deps: PreloaderDeps) {
	// The load whose next track was asked for, so each play preloads once;
	// null lets the next position ask again.
	let preloadFor: number | null = null;

	function reset(): void {
		preloadFor = null;
	}

	function leadFor(length: number): number {
		return Math.max(
			PRELOAD_LEAD_S,
			length - deps.transition.earliestStart(length) + PRELOAD_BEFORE_FADE_S
		);
	}

	async function preload(item: QueueItem, gen: number): Promise<void> {
		if (needsConversion(item)) {
			const state = await deps.readConversion();
			if (state === 'off' || state === 'unavailable') return;
			if (!deps.isCurrent(gen) || preloadFor !== gen || deps.getUpcoming() !== item) return;
		}
		const queue = deps.getQueue();
		const { decision, loudness } = await deps.levels.ahead(
			item,
			queue[deps.getCurrentIndex()] ?? null
		);
		if (!deps.isCurrent(gen) || preloadFor !== gen || deps.getUpcoming() !== item) return;
		let built: BuiltSource;
		try {
			built = buildPlaybackSource(item, false, deps.sharedPasses(), () =>
				deps.readConversion(true)
			);
		} catch (e) {
			console.warn('The next track could not be loaded ahead', e);
			return;
		}
		const { source } = built;
		if (!(source instanceof NativeAudioSource)) {
			source.destroy();
			return;
		}
		source.setVolume(deps.getVolume());
		deps.transition.prepare({
			item,
			source,
			format: built.format,
			seekable: built.seekable,
			edges: edgesOf(loudness),
			loudness
		});
		// After prepare, which takes the deck: the level is in place before it plays.
		deps.levels.set(source, decision);
		// A failure reaches the transition, which drops the preload.
		source
			.load({ trackSourceId: item.trackSourceId, url: built.url, format: item.format })
			.catch(() => {});
	}

	function preloadNext(gen: number): void {
		// A fading song holds the other deck until it ends.
		if (preloadFor === gen || deps.transition.hasTail()) return;
		if (!(deps.getCurrentSource() instanceof NativeAudioSource)) return;
		preloadFor = gen;
		deps.pickEnd(({ step }) => {
			if (!deps.isCurrent(gen) || preloadFor !== gen || step === null) return;
			const item = deps.getQueue()[step.index];
			if (
				!item ||
				item.sourceType === 'youtube' ||
				item.sourceType === 'preview' ||
				deps.unplayableReasonFor(item)
			) {
				return;
			}
			void preload(item, gen);
		});
	}

	function onProgress(t: number, d: number, gen: number): void {
		const lead = leadFor(d);
		if (d > 0 && d - t <= lead) {
			preloadNext(gen);
		} else if (d - t > lead + PRELOAD_RELEASE_S && deps.transition.preload) {
			// Sought back well before the preload's time: B's stream (or transcode) waits for it.
			deps.transition.drop();
			preloadFor = null;
		}
	}

	function onUpcomingChanged(next: QueueItem | null): void {
		if (deps.transition.preload?.item === next) return;
		deps.transition.drop();
		preloadFor = null;
		const duration = deps.getDuration();
		if (next && duration > 0 && deps.getCurrentSource() instanceof NativeAudioSource) {
			if (duration - deps.getProgress() <= leadFor(duration)) {
				preloadNext(deps.getGeneration());
			}
		}
	}

	return {
		reset,
		preloadNext,
		onProgress,
		onUpcomingChanged
	};
}

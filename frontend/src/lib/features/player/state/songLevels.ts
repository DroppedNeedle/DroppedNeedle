/**
 * The level each song plays at with "Even out volume" on: worked out from
 * its loudness and its neighbours in the queue, set on its deck before it
 * is heard, and kept for as long as that play goes on. Loudness still reads
 * for local tracks even before `AudioEngine` mounts so waveform peaks and
 * Signal Path telemetry are always ready.
 */
import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
import {
	inAlbumOrder,
	levelDecisionFor,
	type LevelDecision
} from '$lib/features/player/playback/levelling';
import { NativeAudioSource } from '$lib/features/player/playback/NativeAudioSource';
import type { PlaybackSource, QueueItem } from '$lib/features/player/playback/types';
import {
	getTrackLoudnessQueryOptions,
	type TrackLoudness
} from '$lib/features/player/queries/loudness';
import { queryClient } from '$lib/queries/QueryClient';
import { crossfade } from './crossfade.svelte';

// A song loaded now waits this long for its loudness, a song loaded ahead
// this long, else it plays unlevelled.
const LOUDNESS_WAIT_MS = 1000;
const PRELOAD_LOUDNESS_WAIT_MS = 5000;
// How fast a switch of "Even out volume" moves the songs heard now.
const LEVEL_RAMP_S = 0.25;

/** The queue the songs are in, as it is at each call. */
interface Queue {
	/** Where a song is now, -1 once it left: played songs tidied away move every index. */
	placeOf(item: QueueItem): number;
	/** The song after the one at `index`, in play order. */
	after(index: number): QueueItem | null;
}

const delay = (ms: number) => new Promise<null>((resolve) => setTimeout(() => resolve(null), ms));

const UNITY_DECISION: LevelDecision = {
	factor: 1,
	mode: 'none',
	appliedDb: 0,
	peakLimited: false,
	source: 'none'
};

export function createSongLevels({ placeOf, after }: Queue) {
	// Each deck's level decision, and the one of the song playing, by its play, which a reload keeps.
	const deckDecisions: LevelDecision[] = [];
	let current: { playId: number; decision: LevelDecision } | null = null;

	/** Sets a deck's level before its song plays, or ramps it while it plays. */
	function setDeck(deck: number, decision: LevelDecision, rampSeconds = 0): void {
		deckDecisions[deck] = decision;
		tryGetAudioEngine()?.setLevel(deck, crossfade.evenOutVolume ? decision.factor : 1, rampSeconds);
	}

	/** The level decision `item` plays at, between `previous` (played before it) and what follows it. */
	function decisionOf(
		item: QueueItem,
		previous: QueueItem | null,
		loudness: TrackLoudness | null
	): LevelDecision {
		return levelDecisionFor(item, loudness, inAlbumOrder(previous, item, after(placeOf(item))));
	}

	/** A library song's loudness; null for any other, or when it cannot be read. */
	async function read(item: QueueItem): Promise<TrackLoudness | null> {
		if (item.isPreview || item.sourceType !== 'local' || !item.trackSourceId) {
			return null;
		}
		try {
			return await queryClient.fetchQuery(getTrackLoudnessQueryOptions(item.trackSourceId));
		} catch (e) {
			console.warn('A track plays unlevelled: its loudness could not be read', e);
			return null;
		}
	}

	return {
		read,

		/** The level decision for a load of play `playId`: the one it started at, else by its loudness, `reading`. */
		async forPlay(
			playId: number,
			item: QueueItem,
			previous: QueueItem | null,
			reading: Promise<TrackLoudness | null>
		): Promise<LevelDecision> {
			if (current?.playId === playId) return current.decision;
			return decisionOf(item, previous, await Promise.race([reading, delay(LOUDNESS_WAIT_MS)]));
		},

		/** The level decision for a song loaded ahead, with the loudness it came from. */
		async ahead(
			item: QueueItem,
			previous: QueueItem | null
		): Promise<{ factor: number; decision: LevelDecision; loudness: TrackLoudness | null }> {
			const loudness = await Promise.race([read(item), delay(PRELOAD_LOUDNESS_WAIT_MS)]);
			const decision = decisionOf(item, previous, loudness);
			return { factor: decision.factor, decision, loudness };
		},

		/** Sets the level of the song a source is about to play. */
		set(source: PlaybackSource, decision: LevelDecision): void {
			if (source instanceof NativeAudioSource) setDeck(source.lease.deck, decision);
		},

		/** Play `playId` is this source's, at the level its deck was given; YouTube has none. */
		started(playId: number, source: PlaybackSource): LevelDecision {
			const decision =
				source instanceof NativeAudioSource
					? (deckDecisions[source.lease.deck] ?? UNITY_DECISION)
					: UNITY_DECISION;
			current = { playId, decision };
			return decision;
		},

		/** Turns "Even out volume" on or off; the songs heard now move to it over a moment. */
		evenOut(on: boolean): void {
			crossfade.setEvenOutVolume(on);
			deckDecisions.forEach((decision, deck) => setDeck(deck, decision, LEVEL_RAMP_S));
		}
	};
}

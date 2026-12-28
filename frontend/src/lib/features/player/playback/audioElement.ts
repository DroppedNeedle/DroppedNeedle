import { AudioEngine } from './audioEngine';
import { playbackTelemetry } from '../state/playbackTelemetry.svelte';

// A clip of silence, played once on each deck at the first click or key so
// Safari lets that element play later without one.
const SILENT_CLIP =
	'data:audio/wav;base64,UklGRjQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YRAAAAAAAAAAAAAAAAAAAAAAAAAA';

/**
 * One of the player's two `<audio>` decks, held by one source at a time. A
 * lease from before the deck was released or claimed again no longer holds
 * it, so a stale source can never blank the deck another one plays on.
 */
export interface DeckLease {
	readonly element: HTMLAudioElement;
	/** The deck's place in the audio engine. */
	readonly deck: number;
	held(): boolean;
	/** The element played: the browser lets this deck play again without a click. */
	played(): void;
	release(): void;
}

/**
 * The player's single unrouted `<audio>` element for cross-origin 30s previews
 * (never wired into `MediaElementAudioSourceNode`, which would mute cross-origin
 * media without CORS headers).
 */
export interface PreviewLease {
	readonly element: HTMLAudioElement;
	held(): boolean;
	release(): void;
}

interface Deck {
	element: HTMLAudioElement;
	generation: number;
	held: boolean;
	// When the deck last started playing, by a counter; 0 before it ever has.
	playedAt: number;
}

interface PreviewDeck {
	element: HTMLAudioElement;
	generation: number;
	held: boolean;
}

let decks: Deck[] = [];
let previewDeck: PreviewDeck | null = null;
let plays = 0;
let engine: AudioEngine | null = null;

// Lock screen Play after a call reaches the element, not the player: a deck
// that starts while the engine is stopped wakes it.
function onDeckPlaying(): void {
	if (engine && !engine.running) void resumeAudioEngine();
}

/** Mounts the decks and wires them through the audio engine. */
export function setAudioDecks(elements: readonly HTMLAudioElement[]): void {
	const same =
		elements.length === decks.length && elements.every((el, i) => decks[i].element === el);
	if (same && engine) return;
	engine?.destroy();
	engine = null;
	playbackTelemetry.attachEngine(null);
	for (const deck of decks) deck.element.removeEventListener('playing', onDeckPlaying);
	for (const element of elements) element.addEventListener('playing', onDeckPlaying);
	decks = elements.map((element) => ({ element, generation: 0, held: false, playedAt: 0 }));
	plays = 0;
	try {
		const newEngine = new AudioEngine();
		newEngine.connect(elements);
		engine = newEngine;
		playbackTelemetry.attachEngine(newEngine);
	} catch {
		// connect() can throw (InvalidStateError, SecurityError).
		// The decks still play without EQ or fades - engine stays null.
	}
}

/**
 * Claims a free deck: the one that played last, which the browser already
 * lets play, else the first. Throws while none is mounted or free.
 */
export function claimDeck(): DeckLease {
	if (decks.length === 0) {
		throw new Error('Audio decks not mounted: setAudioDecks() must be called before playback');
	}
	const free = decks.filter((d) => !d.held);
	if (free.length === 0) throw new Error('No free audio deck');
	const deck = free.reduce((best, d) => (d.playedAt > best.playedAt ? d : best));
	deck.held = true;
	const generation = ++deck.generation;
	const held = () => deck.held && deck.generation === generation;
	return {
		element: deck.element,
		deck: decks.indexOf(deck),
		held,
		played: () => {
			if (held()) deck.playedAt = ++plays;
		},
		release: () => {
			if (!held()) return;
			deck.held = false;
			deck.generation++;
		}
	};
}

/**
 * Mounts (or clears) the unrouted `<audio>` slot reserved for 30s previews.
 * Kept off `AudioEngine` so cross-origin preview CDN streams play audibly.
 */
export function setPreviewDeck(element: HTMLAudioElement | null): void {
	if (!element) {
		if (previewDeck) {
			previewDeck.held = false;
			previewDeck.generation++;
		}
		previewDeck = null;
		return;
	}
	if (previewDeck?.element === element) return;
	previewDeck = { element, generation: 0, held: false };
}

/**
 * Claims the unrouted preview `<audio>` element. Invalidates any prior stale
 * lease on the slot since only one preview plays at a time.
 */
export function claimPreviewElement(): PreviewLease {
	if (!previewDeck) {
		throw new Error(
			'Preview audio element not mounted: setPreviewDeck() must be called before playback'
		);
	}
	const slot = previewDeck;
	slot.held = true;
	const generation = ++slot.generation;
	const held = () => previewDeck === slot && slot.held && slot.generation === generation;
	return {
		element: slot.element,
		held,
		release: () => {
			if (!held()) return;
			slot.held = false;
			slot.generation++;
		}
	};
}

/**
 * Detaches the current media source from an `<audio>` element cleanly.
 * Assigning `src = ''` resolves to the document URL and fires a spurious
 * `MEDIA_ERR_SRC_NOT_SUPPORTED` onto a recycled deck.
 */
export function clearAudioElement(audio: HTMLAudioElement): void {
	audio.removeAttribute('src');
	audio.load();
}

function unlockElement(slot: {
	element: HTMLAudioElement;
	generation: number;
	held: boolean;
}): void {
	if (slot.held) return;
	const generation = slot.generation;
	const el = slot.element;
	const settle = () => {
		el.muted = false;
		if (slot.held || slot.generation !== generation) return;
		el.pause();
		clearAudioElement(el);
	};
	el.muted = true;
	el.src = SILENT_CLIP;
	try {
		void el.play().then(settle, settle);
	} catch {
		settle();
	}
}

/**
 * Plays the silent clip on every deck no source holds (including the unrouted
 * preview slot), inside the first click or key, so each may play later without
 * one. A deck claimed meanwhile is left to its new owner.
 */
export function unlockIdleDecks(): void {
	for (const deck of decks) unlockElement(deck);
	if (previewDeck) unlockElement(previewDeck);
}

export function tryGetAudioEngine(): AudioEngine | null {
	return engine;
}

export async function resumeAudioEngine(): Promise<void> {
	try {
		await engine?.resume();
	} catch {
		// Browsers can reject resume() outside a user activation. Native audio
		// playback should still continue; the next user gesture can retry.
	}
}

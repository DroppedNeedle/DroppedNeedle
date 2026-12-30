// rAF auto-advance timer, pointer tap/hold/swipe gestures, and keyboard
// navigation for YearStory.
import { untrack } from 'svelte';
import { prefersReducedMotion } from 'svelte/motion';
import {
	hasShortcutModifier,
	isSpaceInteractiveTarget,
	isTypingOrScopedTarget,
	resolveEventTarget
} from '$lib/utils/keyboard';
import type { StoryCard } from './storyCards';

/** How long a card shows before the next, in milliseconds. */
const CARD_MS = 6000;
/** A press held this long pauses instead of moving on. */
const HOLD_MS = 220;
const SWIPE_PX = 48;
/** Cap per-frame delta so returning from a suspended tab never skips cards. */
const MAX_FRAME_MS = 100;

interface StoryPlaybackOptions {
	readonly open: () => boolean;
	readonly close: () => void;
	readonly cards: () => readonly StoryCard[];
}

function isInteractive(target: EventTarget | null): boolean {
	return (
		target instanceof Element &&
		target.closest('button, a, input, select, textarea, [role="button"], [data-story-control]') !==
			null
	);
}

export function createStoryPlayback(options: StoryPlaybackOptions) {
	let index = $state(0);
	let progress = $state(0);
	let held = $state(false);
	let stopped = $state(false);
	let hidden = $state(typeof document !== 'undefined' && document.hidden);
	let announcement = $state('');

	const activeIndex = $derived.by(() => {
		const list = options.cards();
		return list.length > 0 ? Math.min(index, list.length - 1) : 0;
	});
	const card = $derived(options.cards()[activeIndex]);
	const last = $derived.by(() => {
		const list = options.cards();
		return list.length === 0 || activeIndex === list.length - 1;
	});

	const reduced = $derived(prefersReducedMotion.current);
	const paused = $derived(held || stopped || reduced || hidden || card?.key === 'playlist');

	function go(to: number, announce = true) {
		const list = options.cards();
		if (to < 0 || to >= list.length) return;
		index = to;
		progress = 0;
		if (announce) {
			const nextCard = list[to];
			if (nextCard) {
				announcement = `Card ${to + 1} of ${list.length}: ${nextCard.kicker}, ${nextCard.headline}`;
			}
		}
	}

	const next = () => go(activeIndex + 1);
	const back = () => go(activeIndex - 1);

	// Clamp stored index if a background refetch shrinks the card deck.
	$effect(() => {
		const len = options.cards().length;
		if (len > 0 && index >= len) {
			index = len - 1;
			progress = 0;
		}
	});

	function toggleStopped() {
		stopped = !stopped;
		announcement = stopped ? 'Story paused' : 'Story playing';
	}

	function pause() {
		stopped = true;
	}

	// Open at the first card.
	$effect(() => {
		if (options.open()) {
			untrack(() => {
				index = 0;
				progress = 0;
				stopped = false;
				announcement = '';
			});
		}
	});

	// Pause auto-advance while the tab is hidden.
	$effect(() => {
		if (typeof document === 'undefined') return;
		const onVisibility = () => {
			hidden = document.hidden;
		};
		document.addEventListener('visibilitychange', onVisibility);
		return () => document.removeEventListener('visibilitychange', onVisibility);
	});

	// The clock that fills the bar and moves on.
	$effect(() => {
		if (!options.open() || paused) return;
		let frame = 0;
		let then = performance.now();
		const tick = (now: number) => {
			const dt = Math.min(Math.max(0, now - then), MAX_FRAME_MS);
			then = now;
			const filled = untrack(() => progress) + dt / CARD_MS;
			if (filled >= 1) {
				if (untrack(() => last)) {
					progress = 1;
					return;
				}
				untrack(() => go(activeIndex + 1, false));
			} else {
				progress = filled;
			}
			frame = requestAnimationFrame(tick);
		};
		frame = requestAnimationFrame(tick);
		return () => cancelAnimationFrame(frame);
	});

	let press: { x: number; y: number; at: number; timer: number } | null = null;

	// Clear any pending hold timer on unmount.
	$effect(() => {
		return () => {
			if (press) window.clearTimeout(press.timer);
			press = null;
		};
	});

	function onPointerDown(event: PointerEvent) {
		// A button or action control on the card does its own thing; the card doesn't move on.
		if (event.button !== 0 || isInteractive(event.target)) return;
		// Keep the finger's moves and its lift here, even past the card's edge.
		(event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
		press = {
			x: event.clientX,
			y: event.clientY,
			at: performance.now(),
			timer: window.setTimeout(() => (held = true), HOLD_MS)
		};
	}

	function onPointerUp(event: PointerEvent) {
		if (!press) return;
		window.clearTimeout(press.timer);
		const dx = event.clientX - press.x;
		const dy = event.clientY - press.y;
		const quick = performance.now() - press.at < HOLD_MS;
		press = null;
		held = false;
		if (dy > SWIPE_PX * 2 && Math.abs(dy) > Math.abs(dx)) {
			options.close();
		} else if (Math.abs(dx) > SWIPE_PX) {
			if (dx < 0) next();
			else back();
		} else if (quick) {
			const box = (event.currentTarget as HTMLElement).getBoundingClientRect();
			if (event.clientX - box.left < box.width / 3) back();
			else next();
		}
	}

	function onPointerCancel() {
		if (press) window.clearTimeout(press.timer);
		press = null;
		held = false;
	}

	function onKeyDown(event: KeyboardEvent) {
		if (!options.open() || event.defaultPrevented || hasShortcutModifier(event)) return;
		const target = resolveEventTarget(event);
		if (isTypingOrScopedTarget(target)) return;
		if (event.key === 'ArrowRight') next();
		else if (event.key === 'ArrowLeft') back();
		else if (event.key === ' ') {
			if (reduced || event.repeat || isSpaceInteractiveTarget(target) || isInteractive(target)) {
				return;
			}
			toggleStopped();
		} else if (event.key === 'Enter') {
			return;
		} else return;
		event.preventDefault();
		event.stopPropagation();
	}

	return {
		get activeIndex() {
			return activeIndex;
		},
		get card() {
			return card;
		},
		get last() {
			return last;
		},
		get progress() {
			return progress;
		},
		get stopped() {
			return stopped;
		},
		get reduced() {
			return reduced;
		},
		get announcement() {
			return announcement;
		},
		next,
		back,
		toggleStopped,
		pause,
		onPointerDown,
		onPointerUp,
		onPointerCancel,
		onKeyDown
	};
}

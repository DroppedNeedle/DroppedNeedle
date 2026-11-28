import { prefersReducedMotion } from 'svelte/motion';

/**
 * The heartbeat that turns a deck of pictures: a count that goes up every
 * 4.2 seconds and holds still while the viewer asks for less motion. Call it
 * while a component starts; decks that share one stagger by an offset.
 */
export function createDeckBeat() {
	let cycle = $state(0);

	$effect(() => {
		if (prefersReducedMotion.current) return;
		let id: ReturnType<typeof setInterval> | null = null;
		const start = () => {
			if (id !== null) return;
			if (typeof document !== 'undefined' && document.hidden) return;
			id = setInterval(() => (cycle += 1), 4200);
		};
		const stop = () => {
			if (id !== null) {
				clearInterval(id);
				id = null;
			}
		};
		const onVisibility = () => {
			if (document.hidden) {
				stop();
			} else {
				cycle += 1;
				start();
			}
		};
		start();
		if (typeof document !== 'undefined') {
			document.addEventListener('visibilitychange', onVisibility);
		}
		return () => {
			stop();
			if (typeof document !== 'undefined') {
				document.removeEventListener('visibilitychange', onVisibility);
			}
		};
	});

	return {
		get cycle() {
			return cycle;
		}
	};
}

/**
 * The `size` items a deck shows at `cycle`, back to front. The deck holds
 * still unless the pool outnumbers it, else pictures shuffle with nothing new
 * to show.
 */
export function deckSlots<T>(items: T[], cycle: number, size: number) {
	const n = items.length;
	const win = Math.min(size, n);
	const start = n <= size ? 0 : ((cycle % n) + n) % n;
	return Array.from({ length: win }, (_, position) => ({
		item: items[(start + position) % n]!,
		position
	}));
}

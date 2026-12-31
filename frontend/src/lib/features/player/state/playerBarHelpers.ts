import { formatDurationSec } from '$lib/utils/formatting';
import { formatLabel } from './failureNotes';
import type { UnplayableReason } from './player.svelte';

/** Formats a playback position or duration in seconds for player timestamps. */
export function formatPlayerTime(seconds: number): string {
	return formatDurationSec(seconds, '0:00');
}

/** Full and compact copy explaining why the current track cannot play. */
export function unplayableCopy(
	reason: UnplayableReason | null,
	format: string | undefined
): { note: string; short: string | null } {
	const label = formatLabel(format);
	let note: string;
	switch (reason) {
		case 'converting_off':
			note = `This browser can't play ${label}, and transcoding is off.`;
			break;
		case 'cannot_convert':
			note = `This browser can't play ${label}, and this server can't convert it.`;
			break;
		case 'conversion_failed':
			note = "This track couldn't be converted for this browser.";
			break;
		default:
			note = "This track isn't available right now.";
			break;
	}
	const short = !reason
		? null
		: reason === 'conversion_failed'
			? "Couldn't convert it"
			: `Can't play ${label} here`;
	return { note, short };
}

/** Opens the current YouTube video in a new tab with safe window features. */
export function openInYouTube(trackSourceId: string | undefined): void {
	if (!trackSourceId) return;
	window.open(
		`https://www.youtube.com/watch?v=${encodeURIComponent(trackSourceId)}`,
		'_blank',
		'noopener,noreferrer'
	);
}

/** Honest header context label for the mobile Now Playing sheet. */
export function mobileContextLabel(options: {
	sharedName?: string | null;
	onStation: boolean;
	isScout: boolean;
	isPreview: boolean;
}): string {
	if (options.sharedName) return options.sharedName;
	if (options.onStation) return 'Radio station';
	if (options.isScout) return 'Queue DJ · Scout';
	if (options.isPreview) return '30s preview';
	return 'Now playing';
}

/** Label for station and Scout keep/add buttons across desktop and mobile. */
export function keepButtonLabel(
	addLocalAlbum: boolean,
	kept: boolean,
	restricted: boolean
): string {
	if (addLocalAlbum) {
		if (kept) return restricted ? 'Requested' : 'Added';
		return restricted ? 'Ask to add' : 'Add to my library';
	}
	return kept ? 'Requested' : 'Keep';
}

const META_GENRE_HIDDEN = 'dn-player__meta--genre-hidden';
const META_GENRE_MAX = '--dn-player-genre-max';
const GENRE_MIN_REM = 3.5;
const GENRE_MAX_REM = 10;

/**
 * Keep the player bar's meta row from squeezing the genre pill to an empty
 * shell or overflowing into the track count. Measures the space left after
 * the queue text and the fixed marks, hides the genre when there is too little
 * for readable text, and caps it to the space that remains.
 */
export function fitMetaRow(node: HTMLElement) {
	let frame = 0;
	let observer: ResizeObserver | null = null;
	let observedMarks: HTMLElement | null = null;
	let observedQueue: HTMLElement | null = null;

	const releaseObserved = (): void => {
		if (observedMarks) observer?.unobserve(observedMarks);
		if (observedQueue) observer?.unobserve(observedQueue);
		observedMarks = null;
		observedQueue = null;
	};

	const measure = (): void => {
		frame = 0;
		const marks = node.querySelector<HTMLElement>('.dn-player__marks');
		const queue = node.querySelector<HTMLElement>('.dn-player__queue');
		const genre = node.querySelector<HTMLElement>('.dn-player__genre');
		if (!marks || !queue || !genre || getComputedStyle(marks).display === 'none') {
			releaseObserved();
			node.classList.remove(META_GENRE_HIDDEN);
			node.style.removeProperty(META_GENRE_MAX);
			return;
		}
		if (observer && observedMarks !== marks) {
			if (observedMarks) observer.unobserve(observedMarks);
			observer.observe(marks);
			observedMarks = marks;
		}
		if (observer && observedQueue !== queue) {
			if (observedQueue) observer.unobserve(observedQueue);
			observer.observe(queue);
			observedQueue = queue;
		}
		const metaStyle = getComputedStyle(node);
		const marksStyle = getComputedStyle(marks);
		const contentWidth =
			node.clientWidth -
			(parseFloat(metaStyle.paddingLeft) || 0) -
			(parseFloat(metaStyle.paddingRight) || 0);
		const metaGap = parseFloat(metaStyle.columnGap) || 0;
		const marksGap = parseFloat(marksStyle.columnGap) || 0;
		const fixed = Array.from(marks.children).filter(
			(child): child is HTMLElement =>
				child !== genre &&
				child instanceof HTMLElement &&
				getComputedStyle(child).display !== 'none'
		);
		const fixedWidth = fixed.reduce((total, child) => {
			const style = getComputedStyle(child);
			return (
				total +
				child.getBoundingClientRect().width +
				(parseFloat(style.marginLeft) || 0) +
				(parseFloat(style.marginRight) || 0)
			);
		}, 0);
		const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
		// One more gap than the fixed children have now, for placing the genre beside them.
		const available =
			contentWidth - metaGap - queue.scrollWidth - fixedWidth - marksGap * fixed.length;
		const minWidth = GENRE_MIN_REM * rem;
		const hidden = available < minWidth;
		node.classList.toggle(META_GENRE_HIDDEN, hidden);
		if (hidden) node.style.removeProperty(META_GENRE_MAX);
		else node.style.setProperty(META_GENRE_MAX, `${Math.min(available, GENRE_MAX_REM * rem)}px`);
	};

	const schedule = (): void => {
		if (frame || typeof requestAnimationFrame !== 'function') return;
		frame = requestAnimationFrame(() => measure());
	};

	observer = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(schedule) : null;
	const mutations = typeof MutationObserver !== 'undefined' ? new MutationObserver(schedule) : null;
	observer?.observe(node);
	mutations?.observe(node, { childList: true, subtree: true, characterData: true });
	measure();

	return {
		destroy() {
			if (frame && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(frame);
			observer?.disconnect();
			mutations?.disconnect();
			node.classList.remove(META_GENRE_HIDDEN);
			node.style.removeProperty(META_GENRE_MAX);
		}
	};
}

export interface VerticalSwipeOptions {
	direction: 'up' | 'down';
	threshold: number;
	ignoreClosest?: string;
	onSwipe: () => void;
}

/**
 * Passive touch-swipe action for mobile mini-bar expand (up) and sheet header
 * collapse (down). Runs alongside accessible button controls.
 */
export function verticalSwipe(node: HTMLElement, initial: VerticalSwipeOptions) {
	let options = initial;
	let start: { x: number; y: number } | null = null;

	function onTouchStart(event: TouchEvent): void {
		if (event.touches.length !== 1) {
			start = null;
			return;
		}
		if (options.ignoreClosest && event.target instanceof Element) {
			if (event.target.closest(options.ignoreClosest)) {
				start = null;
				return;
			}
		}
		const touch = event.touches[0];
		start = touch ? { x: touch.clientX, y: touch.clientY } : null;
	}

	function onTouchEnd(event: TouchEvent): void {
		if (!start) return;
		const touch = event.changedTouches[0];
		const origin = start;
		start = null;
		if (!touch) return;
		const dx = touch.clientX - origin.x;
		const dy = touch.clientY - origin.y;
		if (Math.abs(dy) <= Math.abs(dx) * 1.5) return;
		if (options.direction === 'up' && dy <= -options.threshold) options.onSwipe();
		if (options.direction === 'down' && dy >= options.threshold) options.onSwipe();
	}

	function onTouchCancel(): void {
		start = null;
	}

	node.addEventListener('touchstart', onTouchStart, { passive: true });
	node.addEventListener('touchend', onTouchEnd, { passive: true });
	node.addEventListener('touchcancel', onTouchCancel, { passive: true });

	return {
		update(next: VerticalSwipeOptions) {
			options = next;
		},
		destroy() {
			node.removeEventListener('touchstart', onTouchStart);
			node.removeEventListener('touchend', onTouchEnd);
			node.removeEventListener('touchcancel', onTouchCancel);
		}
	};
}

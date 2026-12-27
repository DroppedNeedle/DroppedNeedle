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

import type { QueueItem } from '$lib/features/player/playback/types';
import type { KitIcon } from '$lib/ui/Button.svelte';

/** One more place songs can go, beside the queue. */
export interface QueueMenuExtra {
	label: string;
	/** The words for a whole album or list. */
	allLabel: string;
	icon: KitIcon;
	/** Takes the songs, and says what became of them. */
	take(items: QueueItem[]): unknown;
}

/** What the library's menus show after the queue's own two, set from outside the player; null for none. */
export const queueMenuExtra = $state<{ item: QueueMenuExtra | null }>({ item: null });

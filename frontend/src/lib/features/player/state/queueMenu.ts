/**
 * "Add to Queue" and "Play Next", for every menu that has them. A menu gives
 * the songs and how it words them; what a pick does is the same everywhere.
 */
import { ListPlus, ListStart } from 'lucide-svelte';
import type { QueueItem } from '$lib/features/player/playback/types';
import { toastStore } from '$lib/stores/toast';
import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
import { playerStore } from './player.svelte';
import { queueMenuExtra } from './queueMenuExtra.svelte';

interface QueueMenuOptions {
	/** The words for a whole album or list: "Add All to Queue", "Play All Next". */
	all?: boolean;
	disabled?: boolean;
	/** Play Next first, where a menu reads Play, Play Next, Add to Queue. */
	nextFirst?: boolean;
	/** Leaves Play Next out. */
	endOnly?: boolean;
	/** The library has the songs, so they can also go where `queueMenuExtra` takes them. */
	library?: boolean;
	/** Said in place of the player's own toast. */
	say?: (next: boolean, count: number) => Parameters<typeof toastStore.show>[0];
}

/**
 * A song's or an album's queue items. `take` gives the songs when one is
 * picked. When it gives none, nothing happens: `take` has said why, or there
 * was nothing to say.
 */
export function queueMenuItems(
	take: () => QueueItem[] | Promise<QueueItem[]>,
	{ all, disabled, nextFirst, endOnly, library, say }: QueueMenuOptions = {}
): MenuItem[] {
	const pick = async (next: boolean) => {
		const items = await take();
		if (items.length === 0) return;
		// A shared queue says itself what became of them.
		const { shared } = playerStore;
		if (next) playerStore.playMultipleNext(items);
		else playerStore.addMultipleToQueue(items);
		if (say && !shared) toastStore.show(say(next, items.length));
	};
	const atEnd: MenuItem = {
		label: all ? 'Add All to Queue' : 'Add to Queue',
		icon: ListPlus,
		onclick: () => void pick(false),
		disabled
	};
	const next: MenuItem = {
		label: all ? 'Play All Next' : 'Play Next',
		icon: ListStart,
		onclick: () => void pick(true),
		disabled
	};
	const { shared } = playerStore;
	const noNext = endOnly || shared?.takesNext === false;
	const own = noNext ? [atEnd] : nextFirst ? [next, atEnd] : [atEnd, next];
	// While a shared queue has the player, its own two already add there.
	const extra = library && !shared ? queueMenuExtra.item : null;
	if (!extra) return own;
	const also = async () => {
		const items = await take();
		if (items.length > 0) await extra.take(items);
	};
	return [
		...own,
		{
			label: all ? extra.allLabel : extra.label,
			icon: extra.icon,
			onclick: () => void also(),
			disabled
		}
	];
}

/** `say` for one named song: "X" was added to the queue, "X" will play next. */
export const songNamed =
	(title: string): QueueMenuOptions['say'] =>
	(next) => ({
		message: next ? `"${title}" will play next` : `"${title}" was added to the queue`,
		type: 'info'
	});

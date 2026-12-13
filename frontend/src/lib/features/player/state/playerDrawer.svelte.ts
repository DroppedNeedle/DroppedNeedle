import { deckFocus } from './deckFocus.svelte';
import { playerStore } from './player.svelte';

export type PlayerDrawerTab = 'queue' | 'lyrics' | 'eq';

/** The player bar's drawer: whether it is open, and the tab it last showed, kept for the session. */
export const playerDrawer = $state<{ open: boolean; tab: PlayerDrawerTab }>({
	open: false,
	tab: 'queue'
});

/**
 * Where the bottom edge of a drawer or of the video goes: clear of the player bar while it shows.
 * The Listening Room hides the bar behind its deck.
 */
export const clearOfPlayer = (): string =>
	playerStore.isPlayerVisible && !deckFocus.inView
		? 'calc(var(--ms-bottom-nav-offset) + var(--ms-player-clearance) + 0.5rem)'
		: 'calc(var(--ms-bottom-nav-offset) + 0.75rem)';

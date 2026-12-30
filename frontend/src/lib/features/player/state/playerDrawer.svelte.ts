import { deckFocus } from './deckFocus.svelte';
import { playerStore } from './player.svelte';

export type PlayerDrawerTab = 'queue' | 'lyrics' | 'eq';
export type MobileSheetTab = 'playing' | PlayerDrawerTab;

/**
 * The player's drawer and mobile sheet: whether either is open, which tab it
 * last showed, and who currently owns the single mounted drawer (`hosted` =
 * player bar mounted, `roomMounted` = Listening Room open and able to drive it
 * without the bar).
 */
export const playerDrawer = $state<{
	open: boolean;
	tab: PlayerDrawerTab;
	sheetOpen: boolean;
	sheetTab: MobileSheetTab;
	hosted: boolean;
	roomMounted: boolean;
}>({
	open: false,
	tab: 'queue',
	sheetOpen: false,
	sheetTab: 'playing',
	hosted: false,
	roomMounted: false
});

/**
 * Where the bottom edge of a drawer or of the video goes: clear of the player bar while it shows.
 * The Listening Room hides the bar behind its deck.
 */
export const clearOfPlayer = (): string =>
	playerStore.isPlayerVisible && !deckFocus.inView
		? 'calc(var(--ms-bottom-nav-offset) + var(--ms-player-clearance) + 0.5rem)'
		: 'calc(var(--ms-bottom-nav-offset) + 0.75rem)';

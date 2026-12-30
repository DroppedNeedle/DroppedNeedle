// Playback keyboard shortcuts, mounted with the lazy-loaded Player.
import { playerStore } from '$lib/features/player/state/player.svelte';
import { playerDrawer, type PlayerDrawerTab } from '$lib/features/player/state/playerDrawer.svelte';
import {
	hasNonShiftModifier,
	hasOpenDialog,
	isKeyClaimedByPage,
	isSpaceInteractiveTarget,
	isTypingOrScopedTarget,
	resolveEventTarget
} from '$lib/utils/keyboard';

export {
	matchCommandSlipShortcut,
	matchShortcutSheetToggle,
	resolveGoToHref
} from './shellShortcuts';

const DRAWER_KEYS: Record<string, PlayerDrawerTab> = { q: 'queue', l: 'lyrics', e: 'eq' };

const DRAWER_TYPING_SELECTOR =
	'input,textarea,select,[contenteditable]:not([contenteditable="false"]),[role="textbox"],[role="combobox"],[role="slider"],[role="spinbutton"],[role="menu"],[role="menubar"],[role="listbox"],[role="tree"],[role="grid"],[data-keyboard-scope]';

const isBlocked = (e: KeyboardEvent): boolean =>
	e.defaultPrevented || hasOpenDialog() || isTypingOrScopedTarget(resolveEventTarget(e));

function hasOtherOpenDialog(): boolean {
	if (typeof document === 'undefined') return false;
	for (const el of document.querySelectorAll('dialog[open],[aria-modal="true"],[role="dialog"]')) {
		if (!el.hasAttribute('data-player-drawer')) return true;
	}
	return false;
}

function isDrawerTypingTarget(target: EventTarget | null): boolean {
	const el =
		target instanceof Element ? target : target instanceof Node ? target.parentElement : null;
	if (!el) return false;
	if (el instanceof HTMLElement && el.isContentEditable) return true;
	for (let cur: Element | null = el; cur;) {
		if (cur.closest(DRAWER_TYPING_SELECTOR)) return true;
		const root = cur.getRootNode();
		cur = root instanceof ShadowRoot ? root.host : null;
	}
	return false;
}

function togglePlayerDrawerTab(tab: PlayerDrawerTab): void {
	if (playerDrawer.sheetOpen) {
		if (playerDrawer.sheetTab === tab) {
			playerDrawer.sheetOpen = false;
			playerDrawer.open = false;
		} else {
			playerDrawer.sheetTab = tab;
			playerDrawer.tab = tab;
			playerDrawer.open = true;
		}
	} else if (playerDrawer.open && playerDrawer.tab === tab) {
		playerDrawer.open = false;
	} else {
		playerDrawer.tab = tab;
		playerDrawer.open = true;
	}
}

/**
 * Conflict-free playback shortcuts while a track is loaded:
 * - `p` / `Space` (non-interactive targets): play/pause
 * - `[` / `]`: previous / next track
 * - `Shift+ArrowLeft` / `Shift+ArrowRight`: seek -10s / +10s
 * - `Shift+ArrowUp` / `Shift+ArrowDown`: volume +5% / -5%
 * - `m`: mute/unmute
 * - `q` / `l` / `e`: toggle Queue / Lyrics / EQ drawer (works while only the player drawer is open)
 */
export function handlePlayerShortcut(e: KeyboardEvent): void {
	if (e.defaultPrevented || hasNonShiftModifier(e)) return;
	if (!playerStore.isPlayerVisible || !playerStore.nowPlaying) return;
	const k = e.key;
	const target = resolveEventTarget(e);

	if (!e.shiftKey && !e.repeat && Object.hasOwn(DRAWER_KEYS, k)) {
		if (hasOtherOpenDialog()) return;
		if (!(playerDrawer.open || playerDrawer.sheetOpen) && isKeyClaimedByPage(k)) return;
		const el =
			target instanceof Element ? target : target instanceof Node ? target.parentElement : null;
		const inPlayerDrawer = Boolean(el?.closest('[data-player-drawer]'));
		if (inPlayerDrawer ? isDrawerTypingTarget(target) : isTypingOrScopedTarget(target)) return;
		togglePlayerDrawerTab(DRAWER_KEYS[k]);
		e.preventDefault();
		return;
	}

	if (isBlocked(e)) return;

	if (e.shiftKey) {
		if (isKeyClaimedByPage(`Shift+${k}`)) return;
		if (k === 'ArrowRight' || k === 'ArrowLeft') {
			if (playerStore.shared?.locked) return;
			playerStore.seekTo(
				Math.max(
					0,
					Math.min(playerStore.progress + (k === 'ArrowRight' ? 10 : -10), playerStore.duration)
				)
			);
		} else if (k === 'ArrowUp' || k === 'ArrowDown') {
			playerStore.setVolume(playerStore.volume + (k === 'ArrowUp' ? 5 : -5));
		} else return;
		e.preventDefault();
		return;
	}

	if (e.repeat || isKeyClaimedByPage(k)) return;
	if (k === ' ' || k === 'p') {
		if ((k === ' ' && isSpaceInteractiveTarget(target)) || playerStore.shared?.playLocked) {
			return;
		}
		playerStore.togglePlay();
	} else if (k === '[' || k === ']') {
		if (playerStore.shared?.locked) return;
		if (k === '[') playerStore.previousTrack();
		else playerStore.nextTrack();
	} else if (k === 'm') {
		playerStore.toggleMute();
	} else return;
	e.preventDefault();
}

import { page } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { routeState } = vi.hoisted(() => ({
	routeState: { pathname: '/' }
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return new URL(routeState.pathname, 'http://localhost');
		}
	}
}));

import { playerStore } from '$lib/features/player/state/player.svelte';
import { playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
import type { NowPlaying } from '$lib/features/player/playback/types';
import {
	handlePlayerShortcut,
	matchCommandSlipShortcut,
	matchShortcutSheetToggle
} from './playerSession';
import { handleGoToChordKey } from './shellShortcuts';
import { createGoToChordController } from '$lib/utils/keyboard';
import ShortcutCheatSheetModal from './ShortcutCheatSheetModal.svelte';

const TRACK: NowPlaying = {
	albumId: 'album-1',
	trackName: 'Midnight Dub',
	artistName: 'The Selectors',
	albumName: 'Side A',
	coverUrl: null,
	sourceType: 'local'
};

function dispatchKey(
	target: EventTarget,
	key: string,
	init: KeyboardEventInit = {}
): KeyboardEvent {
	const event = new KeyboardEvent('keydown', {
		key,
		bubbles: true,
		cancelable: true,
		composed: true,
		...init
	});
	target.dispatchEvent(event);
	return event;
}

describe('handlePlayerShortcut', () => {
	let root: HTMLDivElement;
	let togglePlay: ReturnType<typeof vi.spyOn>;
	let previousTrack: ReturnType<typeof vi.spyOn>;
	let nextTrack: ReturnType<typeof vi.spyOn>;
	let seekTo: ReturnType<typeof vi.spyOn>;
	let setVolume: ReturnType<typeof vi.spyOn>;
	let toggleMute: ReturnType<typeof vi.spyOn>;

	beforeEach(() => {
		root = document.createElement('div');
		document.body.append(root);
		document.addEventListener('keydown', handlePlayerShortcut);

		playerDrawer.open = false;
		playerDrawer.sheetOpen = false;
		playerDrawer.tab = 'queue';
		playerDrawer.sheetTab = 'playing';

		vi.spyOn(playerStore, 'isPlayerVisible', 'get').mockReturnValue(true);
		vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue(TRACK);
		vi.spyOn(playerStore, 'progress', 'get').mockReturnValue(30);
		vi.spyOn(playerStore, 'duration', 'get').mockReturnValue(200);
		vi.spyOn(playerStore, 'volume', 'get').mockReturnValue(50);
		togglePlay = vi.spyOn(playerStore, 'togglePlay').mockImplementation(() => {});
		previousTrack = vi.spyOn(playerStore, 'previousTrack').mockImplementation(() => {});
		nextTrack = vi.spyOn(playerStore, 'nextTrack').mockImplementation(() => {});
		seekTo = vi.spyOn(playerStore, 'seekTo').mockImplementation(() => {});
		setVolume = vi.spyOn(playerStore, 'setVolume').mockImplementation(() => {});
		toggleMute = vi.spyOn(playerStore, 'toggleMute').mockImplementation(() => {});
	});

	afterEach(() => {
		document.removeEventListener('keydown', handlePlayerShortcut);
		root.remove();
		vi.restoreAllMocks();
	});

	it('handles p/Space, [/], Shift+Arrows, m, and q/l/e while leaving bare arrows free', async () => {
		const space = dispatchKey(document.body, ' ');
		expect(space.defaultPrevented).toBe(true);
		expect(togglePlay).toHaveBeenCalledTimes(1);

		const pKey = dispatchKey(document.body, 'p');
		expect(pKey.defaultPrevented).toBe(true);
		expect(togglePlay).toHaveBeenCalledTimes(2);

		const repeatedSpace = dispatchKey(document.body, ' ', { repeat: true });
		expect(repeatedSpace.defaultPrevented).toBe(false);
		expect(togglePlay).toHaveBeenCalledTimes(2);

		dispatchKey(document.body, '[');
		expect(previousTrack).toHaveBeenCalledTimes(1);

		dispatchKey(document.body, ']');
		expect(nextTrack).toHaveBeenCalledTimes(1);

		// Bare arrow keys must NEVER hijack playback.
		for (const arrow of ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown']) {
			const e = dispatchKey(document.body, arrow);
			expect(e.defaultPrevented).toBe(false);
		}
		expect(seekTo).not.toHaveBeenCalled();
		expect(setVolume).not.toHaveBeenCalled();

		// Shift+Arrows control seek and volume.
		dispatchKey(document.body, 'ArrowRight', { shiftKey: true });
		expect(seekTo).toHaveBeenLastCalledWith(40);

		dispatchKey(document.body, 'ArrowLeft', { shiftKey: true });
		expect(seekTo).toHaveBeenLastCalledWith(20);

		dispatchKey(document.body, 'ArrowUp', { shiftKey: true });
		expect(setVolume).toHaveBeenLastCalledWith(55);

		dispatchKey(document.body, 'ArrowDown', { shiftKey: true });
		expect(setVolume).toHaveBeenLastCalledWith(45);

		dispatchKey(document.body, 'm');
		expect(toggleMute).toHaveBeenCalledTimes(1);

		// q / l / e toggle PlayerDrawer tabs.
		dispatchKey(document.body, 'q');
		await vi.waitFor(() => expect(playerDrawer.open).toBe(true));
		expect(playerDrawer.tab).toBe('queue');

		dispatchKey(document.body, 'l');
		await vi.waitFor(() => expect(playerDrawer.tab).toBe('lyrics'));
		expect(playerDrawer.open).toBe(true);

		dispatchKey(document.body, 'e');
		await vi.waitFor(() => expect(playerDrawer.tab).toBe('eq'));
		expect(playerDrawer.open).toBe(true);

		dispatchKey(document.body, 'e');
		await vi.waitFor(() => expect(playerDrawer.open).toBe(false));
	});

	it('does nothing when nowPlaying is empty or when Jam locks playback controls', () => {
		vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue(null);
		dispatchKey(document.body, 'p');
		dispatchKey(document.body, 'm');
		expect(togglePlay).not.toHaveBeenCalled();
		expect(toggleMute).not.toHaveBeenCalled();

		vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue(TRACK);
		vi.spyOn(playerStore, 'shared', 'get').mockReturnValue({
			locked: 'Only the host can skip',
			playLocked: 'Playing on another device'
		} as unknown as typeof playerStore.shared);

		dispatchKey(document.body, 'p');
		dispatchKey(document.body, ' ');
		dispatchKey(document.body, '[');
		dispatchKey(document.body, ']');
		dispatchKey(document.body, 'ArrowRight', { shiftKey: true });
		expect(togglePlay).not.toHaveBeenCalled();
		expect(previousTrack).not.toHaveBeenCalled();
		expect(nextTrack).not.toHaveBeenCalled();
		expect(seekTo).not.toHaveBeenCalled();

		// Local volume and mute remain available during a Jam.
		dispatchKey(document.body, 'm');
		dispatchKey(document.body, 'ArrowUp', { shiftKey: true });
		expect(toggleMute).toHaveBeenCalledTimes(1);
		expect(setVolume).toHaveBeenLastCalledWith(55);
	});

	it('ignores defaultPrevented, IME composition, and Alt/Ctrl/Meta modifier combinations', () => {
		const prevented = new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true });
		prevented.preventDefault();
		document.body.dispatchEvent(prevented);

		dispatchKey(document.body, ' ', { isComposing: true });
		dispatchKey(document.body, 'ArrowLeft', { altKey: true });
		dispatchKey(document.body, 'ArrowLeft', { altKey: true, shiftKey: true });
		dispatchKey(document.body, 'ArrowRight', { ctrlKey: true, shiftKey: true });
		dispatchKey(document.body, 'ArrowUp', { metaKey: true, shiftKey: true });
		dispatchKey(document.body, 'p', { ctrlKey: true });

		expect(togglePlay).not.toHaveBeenCalled();
		expect(seekTo).not.toHaveBeenCalled();
		expect(setVolume).not.toHaveBeenCalled();
	});

	it('blocks shortcuts inside typing, contenteditable, ARIA widgets, data-keyboard-scope, and ShadowRoot inputs', () => {
		const input = document.createElement('input');
		const textarea = document.createElement('textarea');
		const select = document.createElement('select');
		const editable = document.createElement('div');
		editable.contentEditable = 'true';
		editable.textContent = 'Lyrics';
		const textbox = document.createElement('div');
		textbox.setAttribute('role', 'textbox');
		const slider = document.createElement('div');
		slider.setAttribute('role', 'slider');
		const tablist = document.createElement('div');
		tablist.setAttribute('role', 'tablist');
		const tab = document.createElement('button');
		tab.setAttribute('role', 'tab');
		tablist.append(tab);
		const menu = document.createElement('ul');
		menu.setAttribute('role', 'menu');
		const menuItem = document.createElement('button');
		menuItem.setAttribute('role', 'menuitem');
		menu.append(menuItem);
		const scoped = document.createElement('canvas');
		scoped.setAttribute('data-keyboard-scope', '');

		const shadowHost = document.createElement('div');
		const shadow = shadowHost.attachShadow({ mode: 'open' });
		const shadowInput = document.createElement('input');
		shadow.append(shadowInput);

		root.append(
			input,
			textarea,
			select,
			editable,
			textbox,
			slider,
			tablist,
			menu,
			scoped,
			shadowHost
		);

		const targets: EventTarget[] = [
			input,
			textarea,
			select,
			editable,
			editable.firstChild as Node,
			textbox,
			slider,
			tab,
			menuItem,
			scoped,
			shadowInput
		];

		for (const target of targets) {
			dispatchKey(target, ' ');
			dispatchKey(target, 'p');
			dispatchKey(target, '[');
			dispatchKey(target, 'ArrowRight', { shiftKey: true });
			dispatchKey(target, 'ArrowUp', { shiftKey: true });
		}

		expect(togglePlay).not.toHaveBeenCalled();
		expect(previousTrack).not.toHaveBeenCalled();
		expect(seekTo).not.toHaveBeenCalled();
		expect(setVolume).not.toHaveBeenCalled();
	});

	it('does not hijack Space on buttons, SVG children inside buttons, links, summaries, or ARIA interactive controls', () => {
		const button = document.createElement('button');
		const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
		const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
		svg.append(path);
		button.append(svg);

		const link = document.createElement('a');
		link.href = '#track';
		const details = document.createElement('details');
		const summary = document.createElement('summary');
		details.append(summary);

		const roleTargets = ['button', 'tab', 'checkbox', 'switch', 'radio'].map((role) => {
			const el = document.createElement('div');
			el.setAttribute('role', role);
			return el;
		});

		root.append(button, link, details, ...roleTargets);

		for (const target of [button, path, link, summary, ...roleTargets]) {
			const e = dispatchKey(target, ' ');
			expect(e.defaultPrevented).toBe(false);
		}
		expect(togglePlay).not.toHaveBeenCalled();
	});

	it('blocks all shortcuts while a modal <dialog>, [aria-modal="true"] drawer, or [role="dialog"] popover is open', () => {
		const dialog = document.createElement('dialog');
		root.append(dialog);
		dialog.showModal();

		dispatchKey(document.body, ' ');
		dispatchKey(document.body, 'p');
		dispatchKey(document.body, 'ArrowRight', { shiftKey: true });
		dispatchKey(document.body, 'ArrowUp', { shiftKey: true });
		expect(togglePlay).not.toHaveBeenCalled();
		expect(seekTo).not.toHaveBeenCalled();
		expect(setVolume).not.toHaveBeenCalled();

		dialog.close();
		dialog.remove();

		const popover = document.createElement('div');
		popover.setAttribute('role', 'dialog');
		root.append(popover);

		dispatchKey(document.body, 'p');
		dispatchKey(document.body, 'ArrowLeft', { shiftKey: true });
		dispatchKey(document.body, 'm');
		expect(togglePlay).not.toHaveBeenCalled();
		expect(seekTo).not.toHaveBeenCalled();
		expect(toggleMute).not.toHaveBeenCalled();
	});

	it('lets q/l/e switch tabs and toggle-close an open player drawer or mobile sheet while blocking inputs and other dialogs', () => {
		const drawer = document.createElement('div');
		drawer.setAttribute('role', 'dialog');
		drawer.setAttribute('aria-modal', 'true');
		drawer.setAttribute('data-player-drawer', '');
		const tablist = document.createElement('div');
		tablist.setAttribute('role', 'tablist');
		const tab = document.createElement('button');
		tab.setAttribute('role', 'tab');
		tablist.append(tab);
		const drawerInput = document.createElement('input');
		const drawerSlider = document.createElement('div');
		drawerSlider.setAttribute('role', 'slider');
		drawer.append(tablist, drawerInput, drawerSlider);
		root.append(drawer);

		// Focus on the drawer's tablist: q -> l -> e -> e opens, switches tabs, and toggles closed.
		tab.focus();
		dispatchKey(tab, 'q');
		expect(playerDrawer.open).toBe(true);
		expect(playerDrawer.tab).toBe('queue');

		dispatchKey(tab, 'l');
		expect(playerDrawer.open).toBe(true);
		expect(playerDrawer.tab).toBe('lyrics');

		dispatchKey(tab, 'e');
		expect(playerDrawer.open).toBe(true);
		expect(playerDrawer.tab).toBe('eq');

		dispatchKey(tab, 'e');
		expect(playerDrawer.open).toBe(false);

		// Mobile sheet open on 'playing' tab: q switches to 'queue', second q closes both sheetOpen and open.
		playerDrawer.sheetOpen = true;
		playerDrawer.sheetTab = 'playing';
		playerDrawer.open = false;
		dispatchKey(tab, 'q');
		expect(playerDrawer.sheetOpen).toBe(true);
		expect(playerDrawer.sheetTab).toBe('queue');
		expect(playerDrawer.tab).toBe('queue');
		expect(playerDrawer.open).toBe(true);

		dispatchKey(tab, 'q');
		expect(playerDrawer.sheetOpen).toBe(false);
		expect(playerDrawer.open).toBe(false);

		// Inputs and sliders inside the drawer still block q/l/e.
		playerDrawer.open = true;
		playerDrawer.tab = 'queue';
		dispatchKey(drawerInput, 'l');
		dispatchKey(drawerSlider, 'e');
		expect(playerDrawer.tab).toBe('queue');
		expect(playerDrawer.open).toBe(true);

		// Any separate open dialog above the player drawer blocks q/l/e too.
		const modal = document.createElement('dialog');
		root.append(modal);
		modal.showModal();
		dispatchKey(tab, 'l');
		dispatchKey(tab, 'q');
		expect(playerDrawer.tab).toBe('queue');
		expect(playerDrawer.open).toBe(true);
		modal.close();
		modal.remove();
	});

	it('yields Discover data-keyboard-keys (like l = Later) while still allowing Shift+Arrow seek', async () => {
		const discoverSurface = document.createElement('div');
		discoverSurface.dataset.keyboardKeys = 'ArrowLeft ArrowRight k l x s';
		root.append(discoverSurface);

		const pageKeys: string[] = [];
		const onWindowKeydown = (e: KeyboardEvent) => {
			if (e.defaultPrevented) return;
			if (e.key === 'l' || (!e.shiftKey && e.key === 'ArrowRight')) {
				e.preventDefault();
				pageKeys.push(e.key);
			}
		};
		window.addEventListener('keydown', onWindowKeydown);
		try {
			dispatchKey(document.body, 'l');
			dispatchKey(document.body, 'ArrowRight');
			expect(pageKeys).toEqual(['l', 'ArrowRight']);
			expect(playerDrawer.open).toBe(false);
			expect(seekTo).not.toHaveBeenCalled();

			// Shift+ArrowRight is not shadowed by Discover's bare ArrowRight claim.
			dispatchKey(document.body, 'ArrowRight', { shiftKey: true });
			expect(seekTo).toHaveBeenCalledWith(40);

			// Once Discover unmounts its claim, l opens Lyrics.
			delete discoverSurface.dataset.keyboardKeys;
			dispatchKey(document.body, 'l');
			await vi.waitFor(() => expect(playerDrawer.open).toBe(true));
			expect(playerDrawer.tab).toBe('lyrics');
		} finally {
			window.removeEventListener('keydown', onWindowKeydown);
		}
	});
});

describe('playerStore.toggleMute', () => {
	it('mutes to 0 and restores the previous non-zero volume on the second toggle', () => {
		playerStore.setVolume(65);
		expect(playerStore.volume).toBe(65);

		playerStore.toggleMute();
		expect(playerStore.volume).toBe(0);

		playerStore.toggleMute();
		expect(playerStore.volume).toBe(65);
	});
});

describe('matchCommandSlipShortcut & matchShortcutSheetToggle', () => {
	it('ignores Ctrl+Shift+K, repeated events, IME keyCode 229, and page-claimed /', () => {
		const root = document.createElement('div');
		document.body.append(root);
		try {
			const make = (key: string, init: KeyboardEventInit = {}) =>
				new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });

			expect(matchCommandSlipShortcut(make('k', { ctrlKey: true }), false)).toBe('toggle');
			expect(
				matchCommandSlipShortcut(make('k', { ctrlKey: true, shiftKey: true }), false)
			).toBeNull();
			expect(
				matchCommandSlipShortcut(make('k', { ctrlKey: true, repeat: true }), false)
			).toBeNull();
			expect(matchCommandSlipShortcut(make('/', { repeat: true }), false)).toBeNull();

			const imeEvent = make('k', { ctrlKey: true });
			Object.defineProperty(imeEvent, 'keyCode', { value: 229 });
			expect(matchCommandSlipShortcut(imeEvent, false)).toBeNull();

			const claimer = document.createElement('div');
			claimer.dataset.keyboardKeys = '/';
			root.append(claimer);
			expect(matchCommandSlipShortcut(make('/'), false)).toBeNull();

			delete claimer.dataset.keyboardKeys;
			expect(matchCommandSlipShortcut(make('/'), false)).toBe('open');
		} finally {
			root.remove();
		}
	});

	it('toggles ? even while the shortcut modal is open, but pauses in inputs and other dialogs', () => {
		const root = document.createElement('div');
		const input = document.createElement('input');
		const popover = document.createElement('div');
		popover.setAttribute('role', 'dialog');
		root.append(input);
		document.body.append(root);
		try {
			const qMark = new KeyboardEvent('keydown', {
				key: '?',
				shiftKey: true,
				bubbles: true,
				cancelable: true
			});
			expect(matchShortcutSheetToggle(qMark, false)).toBe(true);
			expect(
				matchShortcutSheetToggle(
					new KeyboardEvent('keydown', { key: '?', shiftKey: true, ctrlKey: true }),
					false
				)
			).toBe(false);

			// Blocked when focused inside an input.
			let fromInput = false;
			const onKey = (e: KeyboardEvent) => {
				fromInput = matchShortcutSheetToggle(e, false);
			};
			document.addEventListener('keydown', onKey);
			input.dispatchEvent(
				new KeyboardEvent('keydown', { key: '?', shiftKey: true, bubbles: true, cancelable: true })
			);
			document.removeEventListener('keydown', onKey);
			expect(fromInput).toBe(false);

			// Blocked when another dialog is open while closed, allowed when toggling itself closed.
			root.append(popover);
			expect(matchShortcutSheetToggle(qMark, false)).toBe(false);
			expect(matchShortcutSheetToggle(qMark, true)).toBe(true);
		} finally {
			root.remove();
		}
	});
});

describe('handleGoToChordKey', () => {
	it('prevents unmatched or disabled second keys from leaking to window listeners and does not swallow dialog Escape', () => {
		const root = document.createElement('div');
		document.body.append(root);
		const viewer = { isAdmin: false, isCurator: false, soundAnalysisEnabled: false };
		const chord = createGoToChordController(() => {});
		const results: Array<string | null> = [];
		const windowSeen: string[] = [];

		const onDocKey = (e: KeyboardEvent) => {
			results.push(handleGoToChordKey(e, chord, viewer));
		};
		const onWinKey = (e: KeyboardEvent) => {
			if (!e.defaultPrevented) windowSeen.push(e.key);
		};
		document.addEventListener('keydown', onDocKey);
		window.addEventListener('keydown', onWinKey);

		try {
			// Arm chord, then press unmatched 'k' (e.g. Keep on /discover): prevented, never leaks to window.
			dispatchKey(document.body, 'g');
			expect(chord.active).toBe(true);
			const kEvent = dispatchKey(document.body, 'k');
			expect(kEvent.defaultPrevented).toBe(true);
			expect(chord.active).toBe(false);
			expect(windowSeen).toEqual([]);
			expect(results.at(-1)).toBe('handled');

			// Arm chord, then press disabled route 's' (Sound hidden): prevented, never leaks to window.
			dispatchKey(document.body, 'g');
			const sEvent = dispatchKey(document.body, 's');
			expect(sEvent.defaultPrevented).toBe(true);
			expect(chord.active).toBe(false);
			expect(windowSeen).toEqual([]);
			expect(results.at(-1)).toBe('handled');

			// Bare Shift while armed does not disarm or interfere; second key 'd' still resolves cleanly.
			dispatchKey(document.body, 'g');
			const shiftEvent = dispatchKey(document.body, 'Shift', { shiftKey: true });
			expect(shiftEvent.defaultPrevented).toBe(false);
			expect(chord.active).toBe(true);
			const dEvent = dispatchKey(document.body, 'd');
			expect(dEvent.defaultPrevented).toBe(true);
			expect(results.at(-1)).toBe('/discover');
			expect(windowSeen).toEqual(['Shift']);

			// Arm chord, then open a dialog before pressing Escape: disarms and never swallows Escape.
			windowSeen.length = 0;
			dispatchKey(document.body, 'g');
			expect(chord.active).toBe(true);
			const modal = document.createElement('dialog');
			root.append(modal);
			modal.showModal();
			const escEvent = dispatchKey(document.body, 'Escape');
			expect(chord.active).toBe(false);
			expect(escEvent.defaultPrevented).toBe(false);
			expect(windowSeen).toEqual(['Escape']);
			expect(results.at(-1)).toBeNull();
			modal.close();
		} finally {
			chord.clear();
			document.removeEventListener('keydown', onDocKey);
			window.removeEventListener('keydown', onWinKey);
			root.remove();
		}
	});
});

describe('ShortcutCheatSheetModal', () => {
	it('renders printed liner-notes sections, adapts This page to /discover, and hides Sound when disabled', async () => {
		routeState.pathname = '/discover';
		render(ShortcutCheatSheetModal, {
			props: {
				open: true,
				viewer: { isAdmin: false, isCurator: false, soundAnalysisEnabled: false }
			}
		});

		await expect.element(page.getByRole('heading', { name: 'Keyboard shortcuts' })).toBeVisible();
		await expect.element(page.getByText('This page - Discover')).toBeVisible();
		await expect.element(page.getByText('Keep album')).toBeVisible();
		await expect.element(page.getByText('Save to Later pile')).toBeVisible();
		await expect.element(page.getByText('Play or pause')).toBeVisible();
		await expect.element(page.getByText('Seek back or ahead 10s')).toBeVisible();
		await expect.element(page.getByText('Discover', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Sound', { exact: true })).not.toBeInTheDocument();
	});

	it('omits This page on Home and shows Sound when enabled', async () => {
		routeState.pathname = '/';
		render(ShortcutCheatSheetModal, {
			props: {
				open: true,
				viewer: { isAdmin: false, isCurator: false, soundAnalysisEnabled: true }
			}
		});

		await expect.element(page.getByRole('heading', { name: 'Keyboard shortcuts' })).toBeVisible();
		await expect.element(page.getByText(/This page -/)).not.toBeInTheDocument();
		await expect.element(page.getByText('Sound', { exact: true })).toBeVisible();
	});
});

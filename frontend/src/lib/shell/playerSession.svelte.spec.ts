import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { playerStore } from '$lib/features/player/state/player.svelte';
import { handlePlayerShortcut, matchCommandSlipShortcut } from './playerSession';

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
	let seekTo: ReturnType<typeof vi.spyOn>;
	let setVolume: ReturnType<typeof vi.spyOn>;

	beforeEach(() => {
		root = document.createElement('div');
		document.body.append(root);
		document.addEventListener('keydown', handlePlayerShortcut);

		vi.spyOn(playerStore, 'isPlayerVisible', 'get').mockReturnValue(true);
		vi.spyOn(playerStore, 'progress', 'get').mockReturnValue(30);
		vi.spyOn(playerStore, 'duration', 'get').mockReturnValue(200);
		vi.spyOn(playerStore, 'volume', 'get').mockReturnValue(50);
		togglePlay = vi.spyOn(playerStore, 'togglePlay').mockImplementation(() => {});
		seekTo = vi.spyOn(playerStore, 'seekTo').mockImplementation(() => {});
		setVolume = vi.spyOn(playerStore, 'setVolume').mockImplementation(() => {});
	});

	afterEach(() => {
		document.removeEventListener('keydown', handlePlayerShortcut);
		root.remove();
		vi.restoreAllMocks();
	});

	it('controls play/pause, seek, and volume on document.body and ignores repeated Space', () => {
		const space = dispatchKey(document.body, ' ');
		expect(space.defaultPrevented).toBe(true);
		expect(togglePlay).toHaveBeenCalledTimes(1);

		const repeatedSpace = dispatchKey(document.body, ' ', { repeat: true });
		expect(repeatedSpace.defaultPrevented).toBe(false);
		expect(togglePlay).toHaveBeenCalledTimes(1);

		dispatchKey(document.body, 'ArrowRight');
		expect(seekTo).toHaveBeenLastCalledWith(40);

		dispatchKey(document.body, 'ArrowLeft');
		expect(seekTo).toHaveBeenLastCalledWith(20);

		dispatchKey(document.body, 'ArrowUp');
		expect(setVolume).toHaveBeenLastCalledWith(55);

		dispatchKey(document.body, 'ArrowDown');
		expect(setVolume).toHaveBeenLastCalledWith(45);
	});

	it('ignores defaultPrevented, IME composition, and modifier key combinations', () => {
		const prevented = new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true });
		prevented.preventDefault();
		document.body.dispatchEvent(prevented);

		dispatchKey(document.body, ' ', { isComposing: true });
		dispatchKey(document.body, 'ArrowLeft', { altKey: true });
		dispatchKey(document.body, 'ArrowRight', { ctrlKey: true });
		dispatchKey(document.body, 'ArrowUp', { metaKey: true });
		dispatchKey(document.body, 'ArrowDown', { shiftKey: true });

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
			dispatchKey(target, 'ArrowRight');
			dispatchKey(target, 'ArrowUp');
		}

		expect(togglePlay).not.toHaveBeenCalled();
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

	it('blocks all shortcuts while an open modal <dialog> or [aria-modal="true"] drawer is present', () => {
		const dialog = document.createElement('dialog');
		root.append(dialog);
		dialog.showModal();

		dispatchKey(document.body, ' ');
		dispatchKey(document.body, 'ArrowRight');
		dispatchKey(document.body, 'ArrowUp');
		expect(togglePlay).not.toHaveBeenCalled();
		expect(seekTo).not.toHaveBeenCalled();
		expect(setVolume).not.toHaveBeenCalled();

		dialog.close();
		dialog.remove();

		const drawer = document.createElement('div');
		drawer.setAttribute('role', 'dialog');
		drawer.setAttribute('aria-modal', 'true');
		root.append(drawer);

		dispatchKey(document.body, ' ');
		dispatchKey(document.body, 'ArrowLeft');
		expect(togglePlay).not.toHaveBeenCalled();
		expect(seekTo).not.toHaveBeenCalled();
	});

	it('yields claimed page keys on document so window listeners run first, and restores seek once cleared', () => {
		const discoverSurface = document.createElement('div');
		discoverSurface.dataset.keyboardKeys = 'ArrowLeft ArrowRight';
		root.append(discoverSurface);

		const pageKeys: string[] = [];
		const onWindowKeydown = (e: KeyboardEvent) => {
			if (e.defaultPrevented) return;
			if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
				e.preventDefault();
				pageKeys.push(e.key);
			}
		};
		window.addEventListener('keydown', onWindowKeydown);
		try {
			dispatchKey(document.body, 'ArrowRight');
			dispatchKey(document.body, 'ArrowLeft');
			expect(pageKeys).toEqual(['ArrowRight', 'ArrowLeft']);
			expect(seekTo).not.toHaveBeenCalled();

			// Unclaimed keys still reach the player on the same page.
			dispatchKey(document.body, ' ');
			dispatchKey(document.body, 'ArrowUp');
			expect(togglePlay).toHaveBeenCalledTimes(1);
			expect(setVolume).toHaveBeenCalledWith(55);

			// Once the page clears its claim, ArrowRight seeks the player again.
			delete discoverSurface.dataset.keyboardKeys;
			dispatchKey(document.body, 'ArrowRight');
			expect(seekTo).toHaveBeenCalledWith(40);
		} finally {
			window.removeEventListener('keydown', onWindowKeydown);
		}
	});
});

describe('matchCommandSlipShortcut', () => {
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
});

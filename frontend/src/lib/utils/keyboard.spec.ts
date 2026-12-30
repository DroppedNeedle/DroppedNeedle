import { afterEach, describe, expect, it, vi } from 'vitest';
import {
	createGoToChordController,
	GO_TO_CHORDS,
	GO_TO_CHORD_TIMEOUT_MS,
	hasNonShiftModifier,
	hasShortcutModifier
} from './keyboard';
import { resolveGoToHref } from '$lib/shell/playerSession';
import { getGoToShortcuts, getPageShortcuts, GLOBAL_SHORTCUTS } from '$lib/shell/shortcutCatalog';

function fakeKeyEvent(overrides: Partial<KeyboardEvent> = {}): KeyboardEvent {
	return {
		key: 'a',
		altKey: false,
		ctrlKey: false,
		metaKey: false,
		shiftKey: false,
		isComposing: false,
		keyCode: 65,
		repeat: false,
		defaultPrevented: false,
		...overrides
	} as KeyboardEvent;
}

describe('modifier and IME guards', () => {
	it('distinguishes Shift-allowed shortcuts from bare shortcuts and blocks IME composition', () => {
		const bare = fakeKeyEvent({ key: 'p' });
		expect(hasNonShiftModifier(bare)).toBe(false);
		expect(hasShortcutModifier(bare)).toBe(false);

		const shifted = fakeKeyEvent({ key: 'ArrowRight', shiftKey: true });
		expect(hasNonShiftModifier(shifted)).toBe(false);
		expect(hasShortcutModifier(shifted)).toBe(true);

		expect(hasNonShiftModifier(fakeKeyEvent({ altKey: true }))).toBe(true);
		expect(hasNonShiftModifier(fakeKeyEvent({ ctrlKey: true }))).toBe(true);
		expect(hasNonShiftModifier(fakeKeyEvent({ metaKey: true }))).toBe(true);
		expect(hasNonShiftModifier(fakeKeyEvent({ isComposing: true }))).toBe(true);
		expect(hasNonShiftModifier(fakeKeyEvent({ keyCode: 229 }))).toBe(true);
		expect(hasShortcutModifier(fakeKeyEvent({ keyCode: 229 }))).toBe(true);
	});
});

describe('createGoToChordController', () => {
	afterEach(() => {
		vi.useRealTimers();
	});

	it('arms for 1,000 ms, clears on timeout, and notifies only on real transitions', () => {
		vi.useFakeTimers();
		const states: boolean[] = [];
		const ctrl = createGoToChordController((active) => states.push(active));

		expect(ctrl.active).toBe(false);
		ctrl.arm();
		expect(ctrl.active).toBe(true);
		expect(states).toEqual([true]);

		vi.advanceTimersByTime(GO_TO_CHORD_TIMEOUT_MS - 1);
		expect(ctrl.active).toBe(true);

		vi.advanceTimersByTime(1);
		expect(ctrl.active).toBe(false);
		expect(states).toEqual([true, false]);

		// Clearing while already inactive is a no-op.
		ctrl.clear();
		expect(states).toEqual([true, false]);
	});

	it('cancels pending timers on early clear and refreshes the window on re-arm', () => {
		vi.useFakeTimers();
		const states: boolean[] = [];
		const ctrl = createGoToChordController((active) => states.push(active));

		ctrl.arm();
		vi.advanceTimersByTime(600);
		ctrl.arm();
		vi.advanceTimersByTime(600);
		expect(ctrl.active).toBe(true);

		ctrl.clear();
		expect(ctrl.active).toBe(false);
		expect(states).toEqual([true, false]);

		// Stale timers must not fire after clear.
		vi.advanceTimersByTime(2000);
		expect(states).toEqual([true, false]);
	});
});

describe('role-gated g-chord navigation and shortcut catalog', () => {
	const standardViewer = { isAdmin: false, isCurator: false, soundAnalysisEnabled: false };
	const soundViewer = { isAdmin: false, isCurator: false, soundAnalysisEnabled: true };
	const adminViewer = { isAdmin: true, isCurator: true, soundAnalysisEnabled: false };

	it('resolves accessible destinations and skips disabled/restricted routes', () => {
		expect(resolveGoToHref('h', standardViewer)).toBe('/');
		expect(resolveGoToHref('d', standardViewer)).toBe('/discover');
		expect(resolveGoToHref('l', standardViewer)).toBe('/library');
		expect(resolveGoToHref('p', standardViewer)).toBe('/playlists');
		expect(resolveGoToHref('u', standardViewer)).toBe('/downloads');
		expect(resolveGoToHref('r', standardViewer)).toBe('/requests');
		expect(resolveGoToHref('s', standardViewer)).toBeNull();
		expect(resolveGoToHref('z', standardViewer)).toBeNull();

		expect(resolveGoToHref('s', soundViewer)).toBe('/sound');
		expect(resolveGoToHref('s', adminViewer)).toBe('/sound');
	});

	it('keeps Go To catalog items synchronized with GO_TO_CHORDS and viewer visibility', () => {
		const chordCount = Object.keys(GO_TO_CHORDS).length;
		const standardItems = getGoToShortcuts(standardViewer);
		expect(standardItems.map((i) => i.id)).not.toContain('goto-sound');
		expect(standardItems).toHaveLength(chordCount - 1);

		const adminItems = getGoToShortcuts(adminViewer);
		expect(adminItems).toHaveLength(chordCount);
		expect(adminItems.map((i) => i.id)).toContain('goto-sound');

		// Playback reference documents Shift+Arrow* rather than bare arrows.
		expect(GLOBAL_SHORTCUTS.playback.some((item) => item.id === 'seek')).toBe(true);
		expect(GLOBAL_SHORTCUTS.playback.some((item) => item.id === 'volume')).toBe(true);
	});

	it('matches page-specific shortcut contexts by pathname', () => {
		expect(getPageShortcuts('/discover')?.id).toBe('discover');
		expect(getPageShortcuts('/discover/')?.id).toBe('discover');
		expect(getPageShortcuts('/sound')?.id).toBe('sound');
		expect(getPageShortcuts('/sound/journeys')?.id).toBe('sound');
		expect(getPageShortcuts('/library/management/previews/run-1')?.id).toBe('preview-review');
		expect(getPageShortcuts('/playlists/pl-42')?.id).toBe('playlists');
		expect(getPageShortcuts('/playlists/my-id')?.id).toBe('playlists');

		expect(getPageShortcuts('/')).toBeNull();
		expect(getPageShortcuts('/library')).toBeNull();
		expect(getPageShortcuts('/playlists')).toBeNull();
		expect(getPageShortcuts('/playlists/')).toBeNull();
		expect(getPageShortcuts('/playlists/spotify')).toBeNull();
		expect(getPageShortcuts('/playlists/listenbrainz')).toBeNull();
		expect(getPageShortcuts('/playlists/smart')).toBeNull();
		expect(getPageShortcuts('/playlists/smart/abc')).toBeNull();
		expect(getPageShortcuts('/settings')).toBeNull();
	});
});

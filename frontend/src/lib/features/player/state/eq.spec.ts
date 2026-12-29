import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { dspActiveHint, hasActiveStoredDsp } from './dspActiveHint.svelte';
import { eqStore } from './eq.svelte';
import { autoEqStore } from './autoEq.svelte';

function makeStorage(): Storage {
	const map = new Map<string, string>();
	return {
		get length() {
			return map.size;
		},
		clear() {
			map.clear();
		},
		getItem(key: string) {
			return map.has(key) ? map.get(key)! : null;
		},
		key(index: number) {
			return Array.from(map.keys())[index] ?? null;
		},
		removeItem(key: string) {
			map.delete(key);
		},
		setItem(key: string, value: string) {
			map.set(key, value);
		}
	};
}

const USER_A = toAuthUser({
	id: 'eq-user-a',
	display_name: 'Alice',
	role: 'user',
	email: null,
	avatar_url: null,
	username: 'alice',
	username_display: 'Alice'
});

const USER_B = toAuthUser({
	id: 'eq-user-b',
	display_name: 'Bob',
	role: 'user',
	email: null,
	avatar_url: null,
	username: 'bob',
	username_display: 'Bob'
});

describe('Per-user 10-band EQ migration, reload persistence, isolation & dspActiveHint', () => {
	let storage: Storage;

	beforeEach(() => {
		vi.useFakeTimers();
		storage = makeStorage();
		vi.stubGlobal('window', {});
		vi.stubGlobal('localStorage', storage);
		authStore.clear();
		dspActiveHint.reset();
	});

	afterEach(() => {
		authStore.clear();
		vi.useRealTimers();
		vi.unstubAllGlobals();
	});

	it('migrates legacy droppedneedle_eq_settings lazily to the first signed-in user, survives reload, and never leaks to a second account', async () => {
		const legacyGains = [4, 3, 2, 0, -1, 0, 1, 2, 3, 4];
		localStorage.setItem(
			'droppedneedle_eq_settings',
			JSON.stringify({ enabled: true, gains: legacyGains, activePreset: null })
		);

		// Before any user signs in, legacy key is NOT prematurely deleted.
		expect(localStorage.getItem('droppedneedle_eq_settings')).not.toBeNull();

		// User A signs in -> lazily migrates legacy EQ, persists to User A's scoped key, then removes legacy key.
		authStore.setUser(USER_A);
		expect(eqStore.enabled).toBe(true);
		expect([...eqStore.gains]).toEqual(legacyGains);
		expect(localStorage.getItem('droppedneedle_player_eq:eq-user-a')).toContain('[4,3,2,0,-1');
		expect(localStorage.getItem('droppedneedle_eq_settings')).toBeNull();

		// User B signs in on the same browser -> gets clean flat defaults, NEVER User A's EQ.
		authStore.setUser(USER_B);
		expect(eqStore.enabled).toBe(false);
		expect([...eqStore.gains]).toEqual([0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

		// Simulate full page reload via vi.resetModules(): User A still has migrated EQ persisted.
		vi.resetModules();
		const { authStore: freshAuth } = await import('$lib/stores/authStore.svelte');
		const { eqStore: freshEq } = await import('./eq.svelte');
		freshAuth.setUser(USER_A);
		expect(freshEq.enabled).toBe(true);
		expect([...freshEq.gains]).toEqual(legacyGains);
		freshAuth.clear();
	});

	it('preserves legacy droppedneedle_eq_settings if localStorage.setItem throws QuotaExceededError', () => {
		const legacyRaw = JSON.stringify({
			enabled: true,
			gains: [2, 2, 0, 0, 0, 0, 0, 0, 2, 2],
			activePreset: null
		});
		localStorage.setItem('droppedneedle_eq_settings', legacyRaw);
		const quotaUser = toAuthUser({
			id: 'eq-user-quota',
			display_name: 'Quota',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'quota',
			username_display: 'Quota'
		});

		const origSetItem = storage.setItem.bind(storage);
		vi.spyOn(storage, 'setItem').mockImplementation((key, value) => {
			if (key === 'droppedneedle_player_eq:eq-user-quota') {
				throw new Error('QuotaExceededError');
			}
			origSetItem(key, value);
		});

		authStore.setUser(quotaUser);
		expect(eqStore.enabled).toBe(false);
		// Legacy key must remain intact because scoped write failed.
		expect(localStorage.getItem('droppedneedle_eq_settings')).toBe(legacyRaw);
	});

	it('clamps out-of-range stored gains and recovers cleanly from malformed JSON', async () => {
		const clampUser = toAuthUser({
			id: 'eq-user-clamp',
			display_name: 'Clamp',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'clamp',
			username_display: 'Clamp'
		});
		const badUser = toAuthUser({
			id: 'eq-user-bad',
			display_name: 'Bad',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'bad',
			username_display: 'Bad'
		});

		localStorage.setItem(
			'droppedneedle_player_eq:eq-user-clamp',
			JSON.stringify({
				enabled: true,
				gains: [99, -99, 5, 0, 0, 0, 0, 0, 12, -12],
				activePreset: null
			})
		);
		localStorage.setItem('droppedneedle_player_eq:eq-user-bad', '{not-valid-json');

		authStore.setUser(clampUser);
		expect(eqStore.enabled).toBe(true);
		expect([...eqStore.gains]).toEqual([12, -12, 5, 0, 0, 0, 0, 0, 12, -12]);

		authStore.setUser(badUser);
		expect(eqStore.enabled).toBe(false);
		expect([...eqStore.gains]).toEqual([0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
	});

	it('cancels pending debounced band writes and drops draft gains when switching accounts mid-drag', () => {
		const dragUserA = toAuthUser({
			id: 'eq-drag-a',
			display_name: 'DragA',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'draga',
			username_display: 'DragA'
		});
		const dragUserB = toAuthUser({
			id: 'eq-drag-b',
			display_name: 'DragB',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'dragb',
			username_display: 'DragB'
		});

		authStore.setUser(dragUserA);
		eqStore.resetToFlat();
		if (!eqStore.enabled) eqStore.toggleEq();
		eqStore.setBandGain(0, 7.5);
		expect(eqStore.gains[0]).toBe(7.5);

		// Switch to User B before the 150 ms debounce timer fires.
		authStore.setUser(dragUserB);
		expect(eqStore.gains[0]).toBe(0);

		vi.advanceTimersByTime(300);
		// User B must remain untouched; User A's aborted timer must NOT overwrite User B.
		expect(eqStore.gains[0]).toBe(0);
		expect(localStorage.getItem('droppedneedle_player_eq:eq-drag-b')).toBeNull();
	});

	it('tracks standalone headroom trim and isolates dspActiveHint per user with zero false positives on disabled keys', () => {
		const hintUserA = toAuthUser({
			id: 'hint-user-a',
			display_name: 'HintA',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'hinta',
			username_display: 'HintA'
		});
		const hintUserB = toAuthUser({
			id: 'hint-user-b',
			display_name: 'HintB',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'hintb',
			username_display: 'HintB'
		});

		// Saved-disabled / flat / zeroed keys must NOT trigger false positive dspActiveHint.
		localStorage.setItem(
			'droppedneedle_player_eq:hint-user-b',
			JSON.stringify({ enabled: false, gains: [5, 4, 3, 0, 0, 0, 0, 0, 0, 0], activePreset: null })
		);
		localStorage.setItem(
			'droppedneedle_player_autoeq:hint-user-b',
			JSON.stringify({
				enabled: false,
				name: 'HD 650',
				source: 'oratory1990',
				preampDb: -5,
				filters: [{ type: 'peaking', frequency: 1000, gain: 2, q: 1 }]
			})
		);
		localStorage.setItem(
			'droppedneedle_player_tilt:hint-user-b',
			JSON.stringify({ warmthDb: 0, airDb: 0, headroomTrimDb: 0 })
		);
		localStorage.setItem('droppedneedle_player_crossfeed:hint-user-b', JSON.stringify('off'));
		expect(hasActiveStoredDsp('hint-user-b')).toBe(false);

		// User A enables standalone headroom trim -> dspActiveHint lights up for User A.
		authStore.setUser(hintUserA);
		autoEqStore.clear();
		autoEqStore.setHeadroomTrimDb(-5.5);
		expect(autoEqStore.headroomTrimDb).toBe(-5.5);
		expect(autoEqStore.effectivePreampDb).toBe(-5.5);
		expect(autoEqStore.hasHeadroomTrim).toBe(true);
		expect(dspActiveHint.active).toBe(true);

		// Switching to User B immediately invalidates User A's hydrated hint -> false!
		authStore.setUser(hintUserB);
		expect(dspActiveHint.active).toBe(false);
	});
});

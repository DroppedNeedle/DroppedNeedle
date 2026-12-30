import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';

function makeUser(id: string) {
	return toAuthUser({
		id,
		display_name: id,
		role: 'user',
		email: null,
		avatar_url: null,
		username: id,
		username_display: id
	});
}

function createMemoryStorage() {
	const data = new Map<string, string>();
	return {
		data,
		storage: {
			getItem: vi.fn((key: string) => data.get(key) ?? null),
			setItem: vi.fn((key: string, value: string) => {
				data.set(key, value);
			}),
			removeItem: vi.fn((key: string) => {
				data.delete(key);
			}),
			clear: vi.fn(() => {
				data.clear();
			}),
			get length() {
				return data.size;
			},
			key: vi.fn((index: number) => [...data.keys()][index] ?? null)
		}
	};
}

describe('dismissedPrompts', () => {
	let mem: ReturnType<typeof createMemoryStorage>;

	beforeEach(() => {
		mem = createMemoryStorage();
		vi.stubGlobal('localStorage', mem.storage);
		vi.resetModules();
	});

	afterEach(() => {
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it('isolates dismissed prompts per signed-in user and persists across reloads', async () => {
		const { authStore } = await import('$lib/stores/authStore.svelte');
		const mod1 = await import('./dismissedPrompts');

		authStore.setUser(makeUser('user-1'));
		expect(mod1.isDismissed('listenbrainz')).toBe(false);

		mod1.dismiss('listenbrainz');
		expect(mod1.isDismissed('listenbrainz')).toBe(true);
		expect(mod1.isDismissed('jellyfin')).toBe(false);

		// Switching accounts must not inherit user-1's dismissed prompts.
		authStore.setUser(makeUser('user-2'));
		expect(mod1.isDismissed('listenbrainz')).toBe(false);

		// A fresh module instance restores user-1's dismissal from storage.
		vi.resetModules();
		const { authStore: freshAuth } = await import('$lib/stores/authStore.svelte');
		const mod2 = await import('./dismissedPrompts');
		freshAuth.setUser(makeUser('user-1'));
		expect(mod2.isDismissed('listenbrainz')).toBe(true);
		freshAuth.setUser(makeUser('user-2'));
		expect(mod2.isDismissed('listenbrainz')).toBe(false);
	});

	it('holds dismissal for the visit without throwing when storage writes fail', async () => {
		mem.storage.setItem.mockImplementation(() => {
			throw new DOMException('QuotaExceededError');
		});
		const { authStore } = await import('$lib/stores/authStore.svelte');
		const mod = await import('./dismissedPrompts');

		authStore.setUser(makeUser('user-1'));
		expect(() => mod.dismiss('listenbrainz')).not.toThrow();
		expect(mod.isDismissed('listenbrainz')).toBe(true);
	});
});

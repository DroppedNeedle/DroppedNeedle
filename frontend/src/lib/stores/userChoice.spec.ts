import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { createUserChoice } from '$lib/stores/userChoice.svelte';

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

describe('createUserChoice', () => {
	let mem: ReturnType<typeof createMemoryStorage>;

	beforeEach(() => {
		mem = createMemoryStorage();
		vi.stubGlobal('localStorage', mem.storage);
		authStore.clear();
	});

	afterEach(() => {
		authStore.clear();
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it('isolates choices per user via both active session and explicit userId', () => {
		const choice = createUserChoice<string[]>({
			keyPrefix: 'dn:test-choice',
			fallback: [],
			parse: (raw) => (raw ? (JSON.parse(raw) as string[]) : [])
		});

		expect(choice.value).toEqual([]);

		authStore.setUser(makeUser('u1'));
		choice.set(['a']);
		expect(choice.value).toEqual(['a']);
		expect(choice.valueFor('u1')).toEqual(['a']);
		expect(choice.valueFor('u2')).toEqual([]);
		expect(mem.data.get('dn:test-choice:u1')).toBe('["a"]');

		choice.setFor('u2', ['b']);
		expect(choice.valueFor('u2')).toEqual(['b']);
		expect(choice.value).toEqual(['a']);

		authStore.setUser(makeUser('u2'));
		expect(choice.value).toEqual(['b']);
	});

	it('falls back on corrupt storage and holds values in memory when writes fail', () => {
		mem.data.set('dn:test-corrupt:u1', '{not-json');
		const choice = createUserChoice<string[]>({
			keyPrefix: 'dn:test-corrupt',
			fallback: ['default'],
			parse: (raw) => (raw ? (JSON.parse(raw) as string[]) : ['default'])
		});

		expect(choice.valueFor('u1')).toEqual(['default']);

		mem.storage.setItem.mockImplementation(() => {
			throw new DOMException('QuotaExceededError');
		});
		choice.setFor('u1', ['kept-for-visit']);
		expect(choice.valueFor('u1')).toEqual(['kept-for-visit']);
	});
});

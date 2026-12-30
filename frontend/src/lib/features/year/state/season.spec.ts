import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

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

describe('year ticket season and dismissal', () => {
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

	it('opens the seasonal window from 1 December through 15 January', async () => {
		const { yearTicketTarget } = await import('./season');
		expect(yearTicketTarget(new Date(2026, 10, 30, 23, 59))).toBeNull();
		expect(yearTicketTarget(new Date(2026, 11, 1, 0, 0))).toEqual({
			year: 2026,
			path: '/your-year'
		});
		expect(yearTicketTarget(new Date(2027, 0, 15, 23, 59))).toEqual({
			year: 2026,
			path: '/your-year/2026'
		});
		expect(yearTicketTarget(new Date(2027, 0, 16, 0, 0))).toBeNull();
	});

	it('isolates dismissed years per user and persists across reloads', async () => {
		const mod1 = await import('./season');
		expect(mod1.isYearTicketDismissed('user-1', 2026)).toBe(false);

		mod1.dismissYearTicket('user-1', 2026);
		expect(mod1.isYearTicketDismissed('user-1', 2026)).toBe(true);
		expect(mod1.isYearTicketDismissed('user-1', 2027)).toBe(false);
		expect(mod1.isYearTicketDismissed('user-2', 2026)).toBe(false);

		vi.resetModules();
		const mod2 = await import('./season');
		expect(mod2.isYearTicketDismissed('user-1', 2026)).toBe(true);
		expect(mod2.isYearTicketDismissed('user-1', 2027)).toBe(false);
		expect(mod2.isYearTicketDismissed('user-2', 2026)).toBe(false);
	});

	it('holds dismissal for the visit when storage writes throw', async () => {
		mem.storage.setItem.mockImplementation(() => {
			throw new DOMException('QuotaExceededError');
		});
		const mod = await import('./season');

		mod.dismissYearTicket('user-1', 2026);
		expect(mod.isYearTicketDismissed('user-1', 2026)).toBe(true);
		expect(mod.isYearTicketDismissed('user-2', 2026)).toBe(false);
	});
});

import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$lib/api/client', () => ({ api: { v3: {} } }));
vi.mock('$lib/queries/effects', async (importOriginal) => ({
	...(await importOriginal<typeof import('$lib/queries/effects')>()),
	createAppMutation: vi.fn((factory: () => unknown) => factory())
}));
const { getQueriesData } = vi.hoisted(() => ({ getQueriesData: vi.fn() }));
vi.mock('$lib/queries/QueryClient', () => ({
	queryClient: { getQueriesData },
	invalidateQueriesWithPersister: vi.fn()
}));
vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: { user: { id: 'user-1' } }
}));

import { retryJoinedRunning } from './DownloadMutations.svelte';

const task = (id: string, userId: string) => ({ id, user_id: userId });

describe('retryJoinedRunning', () => {
	beforeEach(() => getQueriesData.mockReset());

	it('reads tasks from both plain lists and paged infinite data', () => {
		getQueriesData.mockReturnValueOnce([
			[
				['user-1', 'downloads', 'tasks'],
				{
					pages: [
						{ items: [task('broke', 'user-1')], page: 1, page_size: 100 },
						{ items: [task('elsewhere', 'user-2')], page: 2, page_size: 100 }
					],
					pageParams: [1, 2]
				}
			]
		]);
		expect(retryJoinedRunning('broke', 'elsewhere')).toBe(true);

		getQueriesData.mockReturnValueOnce([
			[
				['user-1', 'downloads', 'tasks'],
				{ items: [task('broke', 'user-1'), task('elsewhere', 'user-1')], page: 1, page_size: 100 }
			]
		]);
		expect(retryJoinedRunning('broke', 'elsewhere')).toBe(false);
	});
});

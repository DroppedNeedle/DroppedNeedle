import { describe, expect, it, vi, beforeEach, type Mock } from 'vitest';

vi.mock('@tanstack/svelte-query', () => ({
	createMutation: vi.fn((factory: () => Record<string, unknown>) => factory()),
	createQuery: vi.fn((factory: () => Record<string, unknown>) => factory()),
	queryOptions: vi.fn((opts: Record<string, unknown>) => opts)
}));

vi.mock('$lib/queries/QueryClient', async () => {
	const { createFakeQueryClientModule } = await import('$lib/test/fakeQueryClient');
	return createFakeQueryClientModule();
});

vi.mock('idb-keyval', () => ({
	get: vi.fn(),
	set: vi.fn(),
	del: vi.fn(),
	entries: vi.fn(async () => []),
	clear: vi.fn(),
	// Inert UseStore: persistence drops writes, like the get/set stubs above.
	createStore: vi.fn(() => vi.fn(async () => {}))
}));

vi.mock('$lib/api/client', () => ({
	api: { v3: { GET: vi.fn(), PUT: vi.fn() } }
}));

vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: { user: { id: 'userA' } as { id: string } | null },
	LAST_USER_ID_KEY: 'msr:last_user_id'
}));

import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { ScrobblePreferencesQueryKeyFactory } from '$lib/queries/featureKeys';
import { getScrobblePreferencesQueryOptions } from '$lib/features/profile/queries/scrobble-preferences.svelte';
import { createUpdateScrobblePreferencesMutation } from '$lib/features/profile/queries/scrobble-preferences.svelte';

// The typed client's generics resolve mock results to void; loosen to Mock
// so resolves typecheck (assertions still pin URLs + bodies).
const mockV3Get = vi.mocked(api.v3.GET) as unknown as Mock;
const mockV3Put = vi.mocked(api.v3.PUT) as unknown as Mock;

type Opts = {
	queryKey?: unknown;
	queryFn?: (ctx: { signal: AbortSignal }) => Promise<unknown>;
	mutationFn: (vars: unknown) => Promise<unknown>;
	onMutate?: (vars: unknown) => { userId: string | undefined };
	onSuccess?: (
		data: unknown,
		vars: unknown,
		context: { userId: string | undefined }
	) => Promise<void> | void;
};

beforeEach(() => {
	vi.clearAllMocks();
	queryClient.clear();
	(authStore as { user: { id: string } | null }).user = { id: 'userA' };
	mockV3Get.mockResolvedValue({
		scrobble_to_lastfm: false,
		scrobble_to_listenbrainz: false
	});
	mockV3Put.mockResolvedValue({
		scrobble_to_lastfm: true,
		scrobble_to_listenbrainz: false,
		navidrome_handles_external_scrobbles: true,
		now_playing_visibility: 'full',
		auto_request_personal_mix: false,
		auto_request_state: 'none'
	});
});

describe('getScrobblePreferencesQuery', () => {
	it('reuses one session bootstrap fetch across ordinary navigation', async () => {
		const options = getScrobblePreferencesQueryOptions('userA');
		await queryClient.ensureQueryData(options);
		const cachedStart = performance.now();
		for (let transition = 0; transition < 10; transition += 1) {
			await queryClient.ensureQueryData(options);
		}
		const cachedDuration = performance.now() - cachedStart;
		expect(mockV3Get).toHaveBeenCalledOnce();
		expect(cachedDuration).toBeLessThan(400);
		expect(options.gcTime).toBe(Infinity);
	});
});

describe('update scrobble preferences', () => {
	it('lands a saved change only under the user who made it', async () => {
		for (const switched of [false, true]) {
			queryClient.clear();
			(authStore as { user: { id: string } | null }).user = { id: 'userA' };
			const m = createUpdateScrobblePreferencesMutation() as unknown as Opts;
			const context = m.onMutate!({ scrobble_to_lastfm: true });
			const updated = await m.mutationFn({ scrobble_to_lastfm: true });
			// A delayed answer after an account switch is dropped.
			if (switched) (authStore as { user: { id: string } | null }).user = { id: 'userB' };

			await m.onSuccess!(updated, { scrobble_to_lastfm: true }, context);

			const saved = queryClient.getQueryData(ScrobblePreferencesQueryKeyFactory.get('userA'));
			if (switched) expect(saved).toBeUndefined();
			else expect(saved).toMatchObject({ scrobble_to_lastfm: true });
			expect(
				queryClient.getQueryData(ScrobblePreferencesQueryKeyFactory.get('userB'))
			).toBeUndefined();
		}
	});
});

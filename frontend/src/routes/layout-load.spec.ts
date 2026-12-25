import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { stubLocalStorage } from '$lib/test/fixtures';

type TestUser = {
	id: string;
	display_name: string;
	role: 'admin' | 'trusted' | 'user';
	email: string | null;
	avatar_url: string | null;
	username: string | null;
	username_display: string | null;
	providers: string[];
};

const state = vi.hoisted(() => ({
	user: null as TestUser | null,
	initialized: false,
	setupRequired: false,
	clear: vi.fn(),
	markInitialized: vi.fn(),
	sessionCleanup: vi.fn(),
	scrobbleReset: vi.fn(),
	shellLoad: vi.fn(),
	loadPage: vi.fn()
}));

let storage = stubLocalStorage();
// `browser` is true below, so the load reads the page's fragment too
vi.stubGlobal('window', { location: new URL('http://localhost/') });

vi.mock('$app/environment', () => ({ browser: true }));
// imported for its side effect (applying the theme), which needs a DOM
vi.mock('$lib/stores/theme.svelte', () => ({}));
vi.mock('$lib/constants', () => ({
	AUTH_FREE_PATHS: ['/login', '/setup', '/upgrade'],
	SHELL_FREE_PATHS: ['/login', '/setup', '/upgrade', '/connect'],
	UPGRADE_PATH: '/upgrade'
}));
vi.mock('$lib/shell/lazyComponentLoaders', () => ({
	loadAuthenticatedAppShell: state.shellLoad
}));
vi.mock('$lib/utils/fullPageLoad', () => ({
	loadPage: state.loadPage
}));
vi.mock('$lib/features/player/state/scrobble.svelte', () => ({
	scrobbleManager: { reset: state.scrobbleReset }
}));
vi.mock('$lib/utils/userSessionCleanup', () => ({
	clearUserSessionState: state.sessionCleanup
}));
vi.mock('$lib/stores/authStore.svelte', () => ({
	LAST_USER_ID_KEY: 'test:last-user',
	authStore: {
		get user() {
			return state.user;
		},
		get initialized() {
			return state.initialized;
		},
		get setupRequired() {
			return state.setupRequired;
		},
		get isAuthenticated() {
			return state.user !== null;
		},
		setUser(user: TestUser) {
			state.user = user;
		},
		clear() {
			state.clear();
			state.user = null;
		},
		markInitialized() {
			state.markInitialized();
			state.initialized = true;
		},
		setSetupRequired(required: boolean) {
			state.setupRequired = required;
		}
	}
}));

import { load } from './+layout';

const user: TestUser = {
	id: 'user-1',
	display_name: 'Test User',
	role: 'user',
	email: null,
	avatar_url: null,
	username: 'test',
	username_display: 'test',
	providers: ['local']
};

const userWire = user as unknown as RouteData<'GET /api/v3/me'>;

function loadPage(path = '/') {
	return load({ url: new URL(path, 'http://localhost') } as Parameters<typeof load>[0]);
}

function reset(): void {
	state.shellLoad.mockReset();
	state.shellLoad.mockResolvedValue(() => null);
	state.loadPage.mockReset();
	state.clear.mockReset();
	state.markInitialized.mockReset();
	state.sessionCleanup.mockReset();
	state.sessionCleanup.mockImplementation(async (options?: { clearAuth?: boolean }) => {
		state.scrobbleReset();
		storage.removeItem('test:last-user');
		if (options?.clearAuth !== false) {
			state.clear();
			state.user = null;
		}
	});
	state.scrobbleReset.mockClear();
	state.user = null;
	state.initialized = false;
	state.setupRequired = false;
	vi.stubGlobal('window', { location: new URL('http://localhost/') });
	storage = stubLocalStorage();
}

describe('+layout load session bootstrap', () => {
	beforeEach(reset);

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('setup status and the session read both start before either answers', async () => {
		localStorage.setItem('test:last-user', 'user-1');
		let resolveSetup!: (value: RouteData<'GET /api/v3/auth/setup/status'>) => void;
		let resolveMe!: (value: RouteData<'GET /api/v3/me'>) => void;
		const api = fakeApi({
			'GET /api/v3/auth/setup/status': () =>
				new Promise((resolve) => {
					resolveSetup = resolve;
				}),
			'GET /api/v3/me': () =>
				new Promise((resolve) => {
					resolveMe = resolve;
				})
		});

		const loading = loadPage();

		// A session is likely, so the shell's code starts alongside setup and /me.
		await vi.waitFor(() => {
			expect(api.calls('GET /api/v3/auth/setup/status')).toHaveLength(1);
			expect(api.calls('GET /api/v3/me')).toHaveLength(1);
		});
		expect(state.shellLoad).toHaveBeenCalledOnce();
		resolveSetup({ setup_required: false, code_required: false });
		resolveMe(userWire);
		await expect(loading).resolves.toMatchObject({ user: { id: 'user-1' } });
		expect(api.calls()).toHaveLength(2);
		expect(state.shellLoad).toHaveBeenCalledOnce();
	});

	it('starts the shell once the session answers when none was likely, and never on sign-in', async () => {
		const api = fakeApi({
			'GET /api/v3/auth/setup/status': { setup_required: false, code_required: false },
			'GET /api/v3/me': apiError(401, 'UNAUTHORIZED', 'Unauthorized')
		});
		await expect(loadPage('/login')).resolves.toMatchObject({ user: null });
		expect(state.shellLoad).not.toHaveBeenCalled();

		reset();
		api.use({ 'GET /api/v3/me': userWire });
		await expect(loadPage('/library')).resolves.toMatchObject({ user: { id: 'user-1' } });
		expect(state.shellLoad).toHaveBeenCalledOnce();
		expect(api.calls('GET /api/v3/auth/setup/status')).toHaveLength(2);
		expect(api.calls('GET /api/v3/me')).toHaveLength(2);
	});

	it('keeps the session intact and reports an unreachable server when /api/v3/me times out', async () => {
		state.user = user;
		const timeoutMsSeen: number[] = [];
		const controllers: AbortController[] = [];
		vi.spyOn(AbortSignal, 'timeout').mockImplementation((ms) => {
			timeoutMsSeen.push(ms);
			const controller = new AbortController();
			controllers.push(controller);
			return controller.signal;
		});
		fakeApi({
			'GET /api/v3/auth/setup/status': { setup_required: false, code_required: false },
			'GET /api/v3/me': () => {
				// Simulate the bootstrap deadline aborting /api/v3/me.
				controllers.at(-1)?.abort(new DOMException('timed out', 'TimeoutError'));
				throw new DOMException('timed out', 'TimeoutError');
			}
		});

		await expect(loadPage()).rejects.toMatchObject({
			status: 503,
			body: { kind: 'unreachable' }
		});
		expect(state.clear).not.toHaveBeenCalled();
		expect(state.user).toBe(user);
		expect(timeoutMsSeen).toEqual([10_000, 10_000]);
	});

	it('clears every session leg and redirects after persistent cleanup fails on 401', async () => {
		localStorage.setItem('test:last-user', 'user-old');
		state.user = user;
		state.sessionCleanup.mockImplementationOnce(async () => {
			state.scrobbleReset();
			localStorage.removeItem('test:last-user');
			state.clear();
			state.user = null;
			throw new Error('IndexedDB unavailable');
		});
		fakeApi({
			'GET /api/v3/auth/setup/status': { setup_required: false, code_required: false },
			'GET /api/v3/me': apiError(401, '', 'Unauthorized')
		});

		await expect(loadPage()).rejects.toMatchObject({ status: 302, location: '/login' });
		expect(state.sessionCleanup).toHaveBeenCalledOnce();
		expect(state.scrobbleReset).toHaveBeenCalledOnce();
		expect(state.clear).toHaveBeenCalledOnce();
		expect(localStorage.getItem('test:last-user')).toBeNull();
		expect(state.markInitialized).toHaveBeenCalledOnce();
		expect(state.user).toBeNull();
	});

	it('keeps the new account active when persistent cleanup fails during user switch', async () => {
		localStorage.setItem('test:last-user', 'user-old');
		state.user = user;
		state.initialized = true;
		state.sessionCleanup.mockImplementationOnce(async (options?: { clearAuth?: boolean }) => {
			state.scrobbleReset();
			localStorage.removeItem('test:last-user');
			if (options?.clearAuth !== false) {
				state.clear();
				state.user = null;
			}
			throw new Error('IndexedDB unavailable');
		});

		await expect(loadPage('/')).resolves.toEqual({ user });
		expect(state.sessionCleanup).toHaveBeenCalledWith({ clearAuth: false });
		expect(state.scrobbleReset).toHaveBeenCalledOnce();
		expect(state.clear).not.toHaveBeenCalled();
		expect(localStorage.getItem('test:last-user')).toBe('user-1');
	});

	it('runs the setup check and session bootstrap once across in-app navigation', async () => {
		{
			// Runs setup and session hydration only once across in-app navigation.
			reset();
			const api = fakeApi({
				'GET /api/v3/auth/setup/status': { setup_required: false, code_required: false },
				'GET /api/v3/me': userWire
			});

			await expect(loadPage()).resolves.toMatchObject({ user: { id: 'user-1' } });
			await expect(loadPage()).resolves.toMatchObject({ user: { id: 'user-1' } });

			expect(api.calls('GET /api/v3/auth/setup/status')).toHaveLength(1);
			expect(api.calls('GET /api/v3/me')).toHaveLength(1);
		}

		{
			// Retains setup state across navigation without repeating bootstrap requests.
			reset();
			const api = fakeApi({
				'GET /api/v3/auth/setup/status': { setup_required: true, code_required: false },
				'GET /api/v3/me': apiError(401, 'UNAUTHORIZED', 'Unauthorized')
			});

			await expect(loadPage('/login')).resolves.toEqual({ user: null });
			await expect(loadPage()).rejects.toMatchObject({ status: 302, location: '/setup' });

			expect(api.calls('GET /api/v3/auth/setup/status')).toHaveLength(1);
			expect(api.calls('GET /api/v3/me')).toHaveLength(1);
		}
	});

	it('sends a configured setup route to sign-in, or home when signed in, with no requests', async () => {
		for (const [signedIn, location] of [
			[null, '/login'],
			[user, '/']
		] as const) {
			reset();
			const api = fakeApi({});
			state.initialized = true;
			state.user = signedIn;

			await expect(loadPage('/setup')).rejects.toMatchObject({ status: 302, location });
			expect(api.calls()).toHaveLength(0);
		}
	});

	it('sends a server started on v2 data to the upgrade page, which loads without the bootstrap', async () => {
		const api = fakeApi({
			'GET /api/v3/auth/setup/status': apiError(503, 'UPGRADE_REQUIRED', 'An upgrade is needed'),
			'GET /api/v3/me': apiError(503, 'UPGRADE_REQUIRED', 'An upgrade is needed')
		});

		await expect(loadPage('/library')).rejects.toMatchObject({
			status: 302,
			location: '/upgrade'
		});
		const callsBefore = api.calls().length;
		await expect(loadPage('/upgrade')).resolves.toMatchObject({ user: null });
		expect(api.calls()).toHaveLength(callsBefore);
	});
});

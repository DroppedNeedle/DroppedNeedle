import { beforeEach, expect, it, vi } from 'vitest';

const state = vi.hoisted(() => ({
	apiLogout: vi.fn(),
	cleanup: vi.fn(),
	lastWords: vi.fn(),
	loadPage: vi.fn()
}));

vi.mock('$app/environment', () => ({ browser: true }));
vi.mock('$lib/api/client', () => ({ api: { v3: { POST: state.apiLogout } } }));
vi.mock('$lib/utils/userSessionCleanup', () => ({
	clearUserSessionState: state.cleanup,
	sayLastWords: state.lastWords
}));
vi.mock('$lib/utils/fullPageLoad', () => ({ loadPage: state.loadPage }));

import { logout } from './logout';

beforeEach(() => {
	state.apiLogout.mockReset();
	state.apiLogout.mockResolvedValue(undefined);
	state.cleanup.mockReset();
	state.cleanup.mockResolvedValue(undefined);
	state.loadPage.mockReset();
});

// A full page load, so the sign-in page's stylesheet does not outlast it into the app.
it('finishes logout with a full page load when session cleanup rejects after the revoke attempt', async () => {
	state.apiLogout.mockRejectedValueOnce(new Error('revoke unavailable'));
	state.cleanup.mockRejectedValueOnce(new Error('IndexedDB unavailable'));

	await expect(logout()).resolves.toBeUndefined();

	expect(state.lastWords).toHaveBeenCalledBefore(state.apiLogout);
	expect(state.apiLogout).toHaveBeenCalledWith('/api/v3/auth/logout');
	expect(state.cleanup).toHaveBeenCalledOnce();
	expect(state.loadPage).toHaveBeenCalledWith('/login?local');
});

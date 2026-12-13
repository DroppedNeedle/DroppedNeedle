import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { loadPage } from '$lib/utils/fullPageLoad';
import { clearUserSessionState, sayLastWords } from '$lib/utils/userSessionCleanup';

// Clears browser-wide cache before navigating so the next user on a shared browser
// sees no prior personalized data; local state clears regardless of network success.
// `?local` shows the sign-in methods, so "go straight to SSO" can't sign them back in.
// A full page load, not `goto`: the sign-in page's stylesheet would otherwise stay
// loaded after the next sign-in and override the app's (the sidebar's `md:block`).
export async function leaveSignedOut(): Promise<void> {
	await clearUserSessionState().catch(() => undefined);
	loadPage('/login?local');
}

export async function logout(): Promise<void> {
	await sayLastWords();
	try {
		await api.v3.POST(v3('/api/v3/auth/logout'));
	} catch {
		// A failed revoke must not strand the user in a signed-in UI.
	}
	await leaveSignedOut();
}

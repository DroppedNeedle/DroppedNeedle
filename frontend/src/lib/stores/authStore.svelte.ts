import type { components } from '$lib/api/v3/openapi';
import { setDownloadScope } from '$lib/features/downloads/queries/downloadScope.svelte';
import { resetMusicBrainzSourceScope } from '$lib/queries/musicbrainz/sourceScope.svelte';

/** localStorage key holding the last hydrated user id, so a page load as a
 * different user (shared browser) can clear the persisted query cache. */
export const LAST_USER_ID_KEY = 'msr:last_user_id';

export interface AuthUser {
	id: string;
	display_name: string;
	role: 'admin' | 'trusted' | 'user';
	email: string | null;
	avatar_url: string | null;
	username: string | null;
	username_display: string | null;
	providers: string[];
	/** Which albums their library shows; absent from a federated sign-in's answer until `/me` is read. */
	library_mode?: components['schemas']['LibraryMode'];
	/** Their adds from the server wait for an admin, as stored (only a plain user's do). */
	adds_need_approval?: boolean;
}

function createAuthStore() {
	let user = $state<AuthUser | null>(null);
	let initialized = $state(false);
	let setupRequired = $state(false);
	let codeRequired = $state(false);

	return {
		get user() {
			return user;
		},
		get initialized() {
			return initialized;
		},
		get setupRequired() {
			return setupRequired;
		},
		/** Setup also needs the code from the server log. */
		get codeRequired() {
			return codeRequired;
		},
		get isAuthenticated() {
			return user !== null;
		},
		get isAdmin() {
			return user?.role === 'admin';
		},
		get isTrusted() {
			return user?.role === 'trusted' || user?.role === 'admin';
		},
		/**
		 * As the server's `restricted()`: a plain user on an own library whose
		 * adds wait. They Ask rather than Add, and play only what is theirs.
		 * Unknown until `/me` is read, which counts as not restricted.
		 */
		get restricted() {
			return (
				user?.role === 'user' && user.adds_need_approval === true && user.library_mode === 'own'
			);
		},

		setUser(newUser: AuthUser) {
			setDownloadScope(newUser.id, newUser.role);
			if (user?.id === newUser.id) {
				// What follows who is signed in must not start over because their name changed.
				Object.assign(user, newUser);
				return;
			}
			user = newUser;
			// The source scope arrives with the MusicBrainz settings and discover
			// reads; a different account starts from the default scope.
			resetMusicBrainzSourceScope();
		},

		clear() {
			setDownloadScope(null);
			user = null;
			resetMusicBrainzSourceScope();
		},

		markInitialized() {
			initialized = true;
		},

		setSetupRequired(required: boolean, needsCode = false) {
			setupRequired = required;
			codeRequired = required && needsCode;
		}
	};
}

export const authStore = createAuthStore();

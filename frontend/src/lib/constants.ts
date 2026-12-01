// The page a server started on v2 data serves in place of the app.
export const UPGRADE_PATH = '/upgrade';

export const AUTH_FREE_PATHS = [
	'/login',
	'/setup',
	'/auth/callback',
	'/recover-password',
	UPGRADE_PATH
];

// Pages shown without the app shell (no navigation, no player): the signed-out
// ones, and the app connect confirmation, which needs a session but is a
// browser tab an app opened, not the app.
export const SHELL_FREE_PATHS = [...AUTH_FREE_PATHS, '/connect'];

// concert distances are stored in km but displayed in miles
export const KM_PER_MILE = 1.609;

export const API_SIZES = {
	SMALL: 250,
	LARGE: 500
} as const;

export const TOAST_DURATION = 2000;

export const YOUTUBE_PLAYER_ELEMENT_ID = 'yt-player-embed';

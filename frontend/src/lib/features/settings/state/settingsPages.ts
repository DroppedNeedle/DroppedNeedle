// Where every setting lives, in its two areas: Settings, what applies to
// everyone, and Profile, what applies to one person. Each area's pages in
// menu order, and each block a link can land on with the page that holds it.
// Block ids are one set across both areas. Every link into Settings or
// Profile is built here, so a moved block moves its links with it. The words
// and icons for the blocks sit in `components/settingsSearch.ts` and
// `components/profileSearch.ts`; this file stays small for the pages that
// link in.
import { withBasePath } from '$lib/utils/basePath';

export const SETTINGS_GROUPS = {
	music: 'Music',
	downloads: 'Downloads',
	connections: 'Connections',
	people: 'People',
	look: 'Look',
	server: 'Server'
} as const;

export type SettingsGroupId = keyof typeof SETTINGS_GROUPS;

export interface SettingsPage {
	label: string;
	group: SettingsGroupId;
}

const pages = {
	library: { label: 'Library', group: 'music' },
	metadata: { label: 'Metadata', group: 'music' },
	editions: { label: 'Editions and types', group: 'music' },
	sources: { label: 'Sources', group: 'downloads' },
	quality: { label: 'Quality and upgrades', group: 'downloads' },
	services: { label: 'Services', group: 'connections' },
	hardware: { label: 'Hardware', group: 'connections' },
	users: { label: 'Users', group: 'people' },
	'sign-in': { label: 'Sign-in and access', group: 'people' },
	apps: { label: 'Apps and keys', group: 'people' },
	'home-look': { label: 'Home and look', group: 'look' },
	health: { label: 'Health', group: 'server' },
	backups: { label: 'Backups', group: 'server' },
	storage: { label: 'Storage and cache', group: 'server' },
	network: { label: 'Network', group: 'server' },
	plugins: { label: 'Plugins', group: 'server' },
	about: { label: 'About', group: 'server' }
} satisfies Record<string, SettingsPage>;

export type SettingsPageId = keyof typeof pages;
export const SETTINGS_PAGES: Record<SettingsPageId, SettingsPage> = pages;

// A block is a row on a page. Its id names the thing, not today's page, so it
// can move to another page and keep its links.
const blocks = {
	'library-folders': 'library',
	scanning: 'library',
	'file-naming': 'library',
	'on-import': 'library',
	'import-folder': 'library',
	'storage-cap': 'library',
	'sound-analysis': 'library',
	'musicbrainz-source': 'metadata',
	acoustid: 'metadata',
	'artist-images': 'metadata',
	'local-covers': 'metadata',
	'online-lyrics': 'metadata',
	'edition-choice': 'editions',
	'release-types': 'editions',
	'source-order': 'sources',
	slskd: 'sources',
	sabnzbd: 'sources',
	nzbget: 'sources',
	deemix: 'sources',
	'usenet-search': 'sources',
	'plugin-sources': 'sources',
	quality: 'quality',
	upgrades: 'quality',
	'audio-verification': 'quality',
	'picking-a-copy': 'quality',
	'failed-requests': 'quality',
	'download-behaviour': 'quality',
	jellyfin: 'services',
	navidrome: 'services',
	plex: 'services',
	youtube: 'services',
	lastfm: 'services',
	listenbrainz: 'services',
	'scrobble-servers': 'services',
	spotify: 'services',
	'live-events': 'services',
	'lidarr-import': 'services',
	notifications: 'services',
	'admin-notifications': 'services',
	sonos: 'hardware',
	accounts: 'users',
	'new-accounts': 'users',
	'default-limits': 'users',
	passwords: 'sign-in',
	'single-sign-on': 'sign-in',
	'library-downloads': 'sign-in',
	'share-links': 'sign-in',
	'music-apps': 'apps',
	'app-passwords': 'apps',
	'sign-in-from-apps': 'apps',
	'api-keys': 'apps',
	'wrapped-api': 'apps',
	'home-layout': 'home-look',
	'code-cards': 'home-look',
	'site-css': 'home-look',
	'buy-links': 'home-look',
	status: 'health',
	'setup-checklist': 'health',
	diagnostics: 'health',
	'backup-schedule': 'backups',
	'saved-copies': 'backups',
	'cached-data': 'storage',
	retention: 'storage',
	'public-address': 'network',
	'content-policy': 'network',
	hsts: 'network',
	'installed-plugins': 'plugins',
	'install-plugin': 'plugins',
	version: 'about',
	'support-development': 'about'
} satisfies Record<string, SettingsPageId>;

export type SettingsBlockId = keyof typeof blocks;
export const SETTINGS_BLOCKS: Record<SettingsBlockId, SettingsPageId> = blocks;

export function isSettingsPage(id: string): id is SettingsPageId {
	return Object.hasOwn(SETTINGS_PAGES, id);
}

export function isSettingsBlock(id: string): id is SettingsBlockId {
	return Object.hasOwn(SETTINGS_BLOCKS, id);
}

/** Settings is an admin's; what only affects one person is on Profile. */
export function canOpenSettingsPage(id: string, isAdmin: boolean): boolean {
	return isAdmin && isSettingsPage(id);
}

// Old Settings pages that only affected one person, and where on Profile
// each is now.
const ON_PROFILE: Record<string, ProfileSectionId | ProfileBlockId> = {
	discover: 'discover',
	sidebar: 'sidebar'
};

/**
 * Where a link into Settings goes instead, for everyone: Profile at what an
 * old Discover or Sidebar link was for. Null when it stays in Settings.
 * Before the base path.
 */
export function profilePathFor(tab: string | null): string | null {
	return tab && Object.hasOwn(ON_PROFILE, tab) ? profilePath(ON_PROFILE[tab]) : null;
}

// The page ids Settings had before its pages were regrouped, and where each
// leads now: the page that holds its things, or its row when it was one thing.
const MOVED: Record<string, SettingsPageId | SettingsBlockId> = {
	'download-client': 'sources',
	indexers: 'usenet-search',
	'lidarr-import': 'lidarr-import',
	'connect-apps': 'apps',
	jellyfin: 'jellyfin',
	navidrome: 'navidrome',
	plex: 'plex',
	youtube: 'youtube',
	lastfm: 'lastfm',
	listenbrainz: 'listenbrainz',
	spotify: 'spotify',
	events: 'live-events',
	'get-it': 'buy-links',
	settings: 'release-types',
	appearance: 'site-css',
	personalization: 'home-look',
	cache: 'storage',
	musicbrainz: 'musicbrainz-source',
	security: 'sign-in',
	'api-keys': 'api-keys',
	wrapped: 'wrapped-api',
	diagnostics: 'diagnostics',
	advanced: 'artist-images'
};

export interface SettingsTarget {
	page: SettingsPageId;
	/** The row to land on, if the address names one. */
	block?: SettingsBlockId;
}

/**
 * Where an address into Settings leads: the block in its hash wins, then its
 * `tab`, an old page id leading where its things are now. Null when it
 * names neither.
 */
export function settingsTarget(tab: string | null, hash: string): SettingsTarget | null {
	if (isSettingsBlock(hash)) return { page: SETTINGS_BLOCKS[hash], block: hash };
	const id = tab && Object.hasOwn(MOVED, tab) ? MOVED[tab] : tab;
	if (!id) return null;
	if (isSettingsPage(id)) return { page: id };
	if (isSettingsBlock(id)) return { page: SETTINGS_BLOCKS[id], block: id };
	return null;
}

/** The in-app path of a Settings page, before the base path. */
export function settingsPagePath(page: SettingsPageId): string {
	return `/settings?${new URLSearchParams({ tab: page })}`;
}

/** A page's link, base path included, for an `href` or `goto`. */
export function settingsPageHref(page: SettingsPageId): string {
	return withBasePath(settingsPagePath(page));
}

/** The in-app path of a block: its page opens and lands on it. Before the base path. */
export function settingsPath(block: SettingsBlockId): string {
	return `${settingsPagePath(SETTINGS_BLOCKS[block])}#${block}`;
}

/** A block's link, base path included, for an `href` or `goto`. */
export function settingsHref(block: SettingsBlockId): string {
	return withBasePath(settingsPath(block));
}

// Profile: what applies to one person, one section at a time.
const profileSections = {
	account: { label: 'Account' },
	appearance: { label: 'Appearance' },
	discover: { label: 'Home and Discover' },
	scrobbling: { label: 'Scrobbling' },
	accounts: { label: 'Linked accounts' },
	apps: { label: 'Apps and sharing' },
	music: { label: 'Your music' }
} satisfies Record<string, { label: string }>;

export type ProfileSectionId = keyof typeof profileSections;
export const PROFILE_SECTIONS: Record<ProfileSectionId, { label: string }> = profileSections;

const profileBlocks = {
	username: 'account',
	email: 'account',
	password: 'account',
	'signed-in': 'account',
	theme: 'appearance',
	'popular-tracks': 'appearance',
	sidebar: 'appearance',
	'custom-css': 'appearance',
	'discover-sections': 'discover',
	'weekly-set': 'discover',
	'weekly-mix': 'discover',
	'app-playlists': 'discover',
	rotation: 'discover',
	'rotation-taste': 'discover',
	'my-listenbrainz': 'scrobbling',
	'my-lastfm': 'scrobbling',
	'my-scrobble-servers': 'scrobbling',
	'navidrome-scrobbles': 'scrobbling',
	'now-playing': 'scrobbling',
	'listening-history': 'scrobbling',
	'my-navidrome': 'accounts',
	'my-jellyfin': 'accounts',
	'my-plex': 'accounts',
	'my-spotify': 'accounts',
	'my-sonos': 'accounts',
	'my-notifications': 'accounts',
	'my-app-passwords': 'apps',
	'connect-app': 'apps',
	'public-playlists': 'apps',
	'smart-playlists': 'apps',
	'my-share-links': 'apps',
	libraries: 'music',
	'shared-ratings': 'music'
} satisfies Record<string, ProfileSectionId>;

export type ProfileBlockId = keyof typeof profileBlocks;
export const PROFILE_BLOCKS: Record<ProfileBlockId, ProfileSectionId> = profileBlocks;

/** A block in either area. */
export type BlockId = SettingsBlockId | ProfileBlockId;

export function isProfileSection(id: string): id is ProfileSectionId {
	return Object.hasOwn(PROFILE_SECTIONS, id);
}

export function isProfileBlock(id: string): id is ProfileBlockId {
	return Object.hasOwn(PROFILE_BLOCKS, id);
}

// The section ids Profile had while it was one long page of folds, and where
// each leads now.
const PROFILE_MOVED: Record<string, ProfileSectionId | ProfileBlockId> = {
	sessions: 'signed-in',
	'connect-apps': 'my-app-passwords',
	'connected-services': 'accounts',
	'media-accounts': 'accounts',
	'navidrome-music-folders': 'my-navidrome',
	spotify: 'my-spotify'
};

export interface ProfileTarget {
	section: ProfileSectionId;
	/** The row to land on, if the address names one. */
	block?: ProfileBlockId;
}

/**
 * Where a Profile address leads: its hash names a block, a section, or what
 * the page called it before. Null when it names none of them.
 */
export function profileTarget(hash: string): ProfileTarget | null {
	const id = Object.hasOwn(PROFILE_MOVED, hash) ? PROFILE_MOVED[hash] : hash;
	if (isProfileBlock(id)) return { section: PROFILE_BLOCKS[id], block: id };
	if (isProfileSection(id)) return { section: id };
	return null;
}

/** The in-app path of a Profile section or block, before the base path. */
export function profilePath(id: ProfileSectionId | ProfileBlockId): string {
	// The one place the address is written; lint refuses it anywhere else.
	return `/profile${'#'}${id}`;
}

/** A Profile section's or block's link, base path included, for an `href` or `goto`. */
export function profileHref(id: ProfileSectionId | ProfileBlockId): string {
	return withBasePath(profilePath(id));
}

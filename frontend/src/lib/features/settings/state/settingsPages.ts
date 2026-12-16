// Where every setting lives: the Settings pages in rail order, and each block
// a link can land on with the page that holds it. Every link into Settings is
// built here, so a moved block moves its links with it. The search words for
// these blocks sit in `components/settingsSearch.ts`, which only /settings
// loads; this file stays small for the pages that link in.
import { withBasePath } from '$lib/utils/basePath';

export const SETTINGS_GROUPS = {
	setup: { label: 'Setup', hint: 'Connect your sources' },
	personalize: { label: 'Personalize', hint: 'Tune your content' },
	system: { label: 'System', hint: 'Maintenance & account' }
} as const;

export type SettingsGroupId = keyof typeof SETTINGS_GROUPS;

export interface SettingsPage {
	label: string;
	group: SettingsGroupId;
	/** Members may open it too; every other page is an admin's. */
	members?: true;
}

const pages = {
	library: { label: 'Library', group: 'setup' },
	editions: { label: 'Editions', group: 'setup' },
	'download-client': { label: 'Download Client', group: 'setup' },
	indexers: { label: 'Indexers / Prowlarr', group: 'setup' },
	'lidarr-import': { label: 'Lidarr Import', group: 'setup' },
	'connect-apps': { label: 'Connect Apps', group: 'setup' },
	jellyfin: { label: 'Jellyfin', group: 'setup' },
	navidrome: { label: 'Navidrome', group: 'setup' },
	plex: { label: 'Plex', group: 'setup' },
	youtube: { label: 'YouTube', group: 'setup' },
	lastfm: { label: 'Last.fm', group: 'setup' },
	listenbrainz: { label: 'ListenBrainz', group: 'setup' },
	spotify: { label: 'Spotify', group: 'setup' },
	events: { label: 'Live Events', group: 'setup' },
	'get-it': { label: 'Get it', group: 'setup' },
	settings: { label: 'Release Types', group: 'personalize' },
	discover: { label: 'Discover', group: 'personalize', members: true },
	sidebar: { label: 'Sidebar', group: 'personalize' },
	appearance: { label: 'Appearance', group: 'personalize' },
	personalization: { label: 'Personalization', group: 'personalize' },
	health: { label: 'Health', group: 'system' },
	cache: { label: 'Cache', group: 'system' },
	musicbrainz: { label: 'MusicBrainz', group: 'system' },
	users: { label: 'Users', group: 'system' },
	backups: { label: 'Backups', group: 'system' },
	security: { label: 'Security', group: 'system' },
	'api-keys': { label: 'API Keys', group: 'system' },
	plugins: { label: 'Plugins', group: 'system' },
	wrapped: { label: 'Wrapped API', group: 'system' },
	diagnostics: { label: 'Diagnostics', group: 'system' },
	advanced: { label: 'Advanced', group: 'system' },
	about: { label: 'About', group: 'system' }
} satisfies Record<string, SettingsPage>;

export type SettingsPageId = keyof typeof pages;
export const SETTINGS_PAGES: Record<SettingsPageId, SettingsPage> = pages;

// A block is a card or group on a page. Its id names the thing, not today's
// page, so it can move to another page and keep its links.
const blocks = {
	'library-folders': 'library',
	scanning: 'library',
	'file-naming': 'library',
	'on-import': 'library',
	acoustid: 'library',
	'import-folder': 'library',
	'storage-cap': 'library',
	'sound-analysis': 'library',
	'online-lyrics': 'library',
	'local-covers': 'library',
	'edition-choice': 'editions',
	'release-types': 'settings',
	'source-order': 'download-client',
	slskd: 'download-client',
	sabnzbd: 'download-client',
	nzbget: 'download-client',
	deemix: 'download-client',
	'plugin-sources': 'download-client',
	quality: 'download-client',
	upgrades: 'download-client',
	'picking-a-copy': 'download-client',
	'download-behaviour': 'download-client',
	'failed-requests': 'download-client',
	'setup-checklist': 'download-client',
	'usenet-search': 'indexers',
	'newznab-indexers': 'indexers',
	prowlarr: 'indexers',
	'lidarr-import': 'lidarr-import',
	'lidarr-sync': 'lidarr-import',
	'music-apps': 'connect-apps',
	'share-links': 'connect-apps',
	'sign-in-from-apps': 'connect-apps',
	'app-passwords': 'connect-apps',
	jellyfin: 'jellyfin',
	navidrome: 'navidrome',
	plex: 'plex',
	youtube: 'youtube',
	lastfm: 'lastfm',
	listenbrainz: 'listenbrainz',
	spotify: 'spotify',
	'live-events': 'events',
	'buy-links': 'get-it',
	'support-development': 'get-it',
	'discover-sections': 'discover',
	'weekly-set': 'discover',
	sidebar: 'sidebar',
	'site-css': 'appearance',
	'home-layout': 'personalization',
	'code-cards': 'personalization',
	'named-feeds': 'personalization',
	status: 'health',
	'cached-data': 'cache',
	'musicbrainz-source': 'musicbrainz',
	accounts: 'users',
	'default-limits': 'users',
	'backup-schedule': 'backups',
	'saved-copies': 'backups',
	passwords: 'security',
	'library-downloads': 'security',
	hsts: 'security',
	'content-policy': 'security',
	'public-address': 'security',
	'single-sign-on': 'security',
	'api-keys': 'api-keys',
	'installed-plugins': 'plugins',
	'install-plugin': 'plugins',
	'wrapped-api': 'wrapped',
	diagnostics: 'diagnostics',
	'artist-images': 'advanced',
	retention: 'advanced',
	version: 'about'
} satisfies Record<string, SettingsPageId>;

export type SettingsBlockId = keyof typeof blocks;
export const SETTINGS_BLOCKS: Record<SettingsBlockId, SettingsPageId> = blocks;

export function isSettingsPage(id: string): id is SettingsPageId {
	return Object.hasOwn(SETTINGS_PAGES, id);
}

export function isSettingsBlock(id: string): id is SettingsBlockId {
	return Object.hasOwn(SETTINGS_BLOCKS, id);
}

export function canOpenSettingsPage(id: string, isAdmin: boolean): boolean {
	return isSettingsPage(id) && (isAdmin || SETTINGS_PAGES[id].members === true);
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

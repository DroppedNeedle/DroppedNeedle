// What "Search settings" finds: every block's name and the settings inside
// it, as the page shows them, with the other words people use for them. A
// block drawn as a row takes its title and icon from here too.
// Only /settings loads this file; where each block lives is in
// `state/settingsPages.ts`.
import {
	AudioLines,
	Blocks,
	CopyCheck,
	Download,
	Fingerprint,
	FolderDown,
	FolderOpen,
	Gem,
	HardDrive,
	Image,
	ListChecks,
	ListOrdered,
	MicVocal,
	Radio,
	RefreshCw,
	RotateCcw,
	Rss,
	SlidersHorizontal,
	TextCursorInput,
	TrendingUp
} from 'lucide-svelte';
import type { KitIcon } from '$lib/ui/Button.svelte';
import {
	SETTINGS_BLOCKS,
	SETTINGS_GROUPS,
	SETTINGS_PAGES,
	canOpenSettingsPage,
	type SettingsBlockId
} from '../state/settingsPages';

/** A setting's label on screen, then other words for it. */
type Setting = readonly [label: string, words?: string];

interface SearchBlock {
	/** The block's name: its row's title, and what search shows. */
	label: string;
	/** Its row's icon, on a page drawn as rows. */
	icon?: KitIcon;
	words?: string;
	settings?: readonly Setting[];
}

const SEARCH: Record<SettingsBlockId, SearchBlock> = {
	'library-folders': {
		label: 'Folders',
		icon: FolderOpen,
		words:
			'library roots add root music folder path directory overrides rules removed restore apply changes',
		settings: [
			['Local library', 'pause library on off'],
			['Default identification', 'identify match tags'],
			['Add folder', 'add root library root'],
			['Folder overrides', 'directory override rules subfolder policy']
		]
	},
	scanning: {
		label: 'Scanning',
		icon: RefreshCw,
		words: 'automatic scan rescan schedule',
		settings: [
			['Scheduled scan frequency', 'nightly daily weekly'],
			['Time of day'],
			['Watch folders for changes', 'watcher inotify'],
			['Scan for changes', 'manual scan now']
		]
	},
	'file-naming': {
		label: 'File naming',
		icon: TextCursorInput,
		words: 'import naming script rename folder layout template',
		settings: [['Import naming script', 'template']]
	},
	'on-import': {
		label: 'On import',
		icon: Download,
		words: 'import options',
		settings: [
			['Write tags', 'on import tagging metadata'],
			['Embed cover art', 'on import artwork cover embedded'],
			['Save a cover image beside tracks', 'on import cover.jpg folder.jpg artwork'],
			['Move sidecar files', 'on import lyrics cue booklet']
		]
	},
	acoustid: {
		label: 'AcoustID',
		icon: Fingerprint,
		words: 'fingerprint identify untagged',
		settings: [['AcoustID application key', 'api key'], ['AcoustID user key']]
	},
	'import-folder': {
		label: 'Import folder',
		icon: FolderDown,
		words: 'drop folder existing music bring in',
		settings: [['Folder', 'path']]
	},
	'storage-cap': {
		label: 'Storage cap',
		icon: HardDrive,
		words: 'disk space limit quota',
		settings: [['Maximum library size (GB)', 'size']]
	},
	'sound-analysis': {
		label: 'Sound analysis',
		icon: AudioLines,
		words: 'audio analysis similar sounds like',
		settings: [['Analyse how tracks sound', 'analyze']]
	},
	'online-lyrics': {
		label: 'Online lyrics',
		icon: MicVocal,
		words: 'look up lyrics lrclib synced'
	},
	'local-covers': {
		label: 'Local covers first',
		icon: Image,
		words: 'prefer local covers cover art artwork album art folder.jpg embedded'
	},
	'edition-choice': {
		label: 'Edition preferences',
		words: 'edition remaster deluxe vinyl cd original pressing',
		settings: [
			['Release status', 'official bootleg promotion'],
			['Format', 'cd vinyl digital'],
			['Countries', 'country region'],
			['Release date', 'oldest newest'],
			['Standard or deluxe', 'bonus tracks']
		]
	},
	'release-types': {
		label: 'Release Types',
		words: 'album ep single',
		settings: [
			['Primary Types', 'album ep single broadcast'],
			['Secondary Types', 'live compilation remix soundtrack demo mixtape']
		]
	},
	'source-order': {
		label: 'Order',
		icon: ListOrdered,
		words: 'source priority first fallback'
	},
	slskd: {
		label: 'slskd',
		icon: Radio,
		words: 'soulseek p2p download client use enable',
		settings: [
			['slskd URL', 'address'],
			['API key'],
			['Downloads subfolder', 'mount path'],
			['Incomplete folder (optional)']
		]
	},
	sabnzbd: {
		label: 'SABnzbd',
		icon: Rss,
		words: 'usenet nzb download client use enable',
		settings: [
			['SABnzbd URL', 'address'],
			['API key (full)'],
			['Category'],
			['Downloads mount', 'path']
		]
	},
	nzbget: {
		label: 'NZBGet',
		icon: Rss,
		words: 'usenet nzb download client use enable',
		settings: [
			['NZBGet URL', 'address'],
			['Username'],
			['Password'],
			['Category'],
			['Downloads mount', 'path']
		]
	},
	deemix: {
		label: 'Deemix',
		icon: AudioLines,
		words: 'deezer arl download client use enable',
		settings: [
			['Deemix URL', 'address'],
			['Downloads folder', 'path']
		]
	},
	'plugin-sources': {
		label: 'Plugin sources',
		icon: Blocks,
		words: 'plugin download source'
	},
	quality: {
		label: 'Quality',
		icon: Gem,
		words: 'acquisition quality order recipe format flac mp3 lossless bitrate preset custom step',
		settings: [
			['Presets', 'quality presets'],
			['Try in this order', 'quality recipe'],
			['Custom FLAC bit depth', '24 bit hi-res'],
			['Custom FLAC sample rate', 'khz'],
			['Custom MP3 minimum bitrate', 'kbps 320'],
			['Custom MP3 maximum bitrate', 'kbps']
		]
	},
	upgrades: {
		label: 'Upgrades',
		icon: TrendingUp,
		words: 'upgrade better quality',
		settings: [
			['Allow automatic upgrades'],
			['Scan for upgrades in the background'],
			['Scan every (hours)'],
			['Albums per scan'],
			['Upgrade until quality reaches', 'cutoff']
		]
	},
	'picking-a-copy': {
		label: 'Picking a copy',
		icon: CopyCheck,
		words: 'manual review choose release',
		settings: [['When to let me pick a copy']]
	},
	'download-behaviour': {
		label: 'Download behaviour',
		icon: SlidersHorizontal,
		words: 'download behavior advanced retention',
		settings: [
			['Auto-accept score', 'preflight'],
			['Manual-review score', 'preflight'],
			['Preferred-quality queue wait (min)'],
			['Max concurrent downloads', 'parallel'],
			['Max failover attempts'],
			['Auto-retry failed downloads', 'retry'],
			['Auto-retry attempts', 'retry'],
			['Usenet retention (days)', 'old releases']
		]
	},
	'failed-requests': {
		label: 'Failed requests',
		icon: RotateCcw,
		words: 'wanted watcher failed requests missing',
		settings: [
			['Watch failed requests'],
			['Download when a verified copy appears'],
			['Also watch albums with missing tracks', 'incomplete'],
			['Albums checked per sweep']
		]
	},
	'setup-checklist': {
		label: 'Setup checklist',
		icon: ListChecks,
		words: 'setup guide getting started onboarding'
	},
	'usenet-search': {
		label: 'Search via',
		words: 'usenet search indexers prowlarr newznab backend'
	},
	'newznab-indexers': {
		label: 'Individual indexers',
		words: 'indexer newznab usenet add indexer'
	},
	prowlarr: {
		label: 'Prowlarr',
		words: 'indexer usenet',
		settings: [['URL', 'address'], ['API key']]
	},
	'lidarr-import': {
		label: 'Connection',
		words: 'lidarr',
		settings: [['URL', 'address'], ['API key']]
	},
	'lidarr-sync': {
		label: 'Artist sync',
		words: 'lidarr monitored artists follow'
	},
	'music-apps': {
		label: 'Protocols',
		words: 'music apps subsonic symfonium finamp streaming',
		settings: [
			['OpenSubsonic API', 'subsonic symfonium feishin'],
			['Jellyfin-compatible API', 'finamp jellify'],
			['On-the-fly transcoding', 'transcode'],
			['Default format', 'transcode opus mp3'],
			['Max bitrate (kbps)', 'transcode']
		]
	},
	'share-links': {
		label: 'Share links',
		words: 'share guest jam link',
		settings: [['Longest a link lasts', 'expire days']]
	},
	'sign-in-from-apps': {
		label: 'Sign-in from apps',
		words: 'oauth device code app registration',
		settings: [
			['App registrations', 'client id'],
			['Sign in with a code', 'device'],
			['Approve codes in the app'],
			['Return addresses', 'redirect']
		]
	},
	'app-passwords': {
		label: 'Connected app-passwords',
		words: 'app password revoke'
	},
	jellyfin: {
		label: 'Jellyfin',
		words: 'media server',
		settings: [
			['Jellyfin URL', 'address'],
			['API key'],
			['User'],
			['User ID'],
			['Use Jellyfin'],
			['Sign in with Jellyfin', 'login']
		]
	},
	navidrome: {
		label: 'Navidrome',
		words: 'media server subsonic',
		settings: [
			['Navidrome URL', 'address'],
			['Username'],
			['Password'],
			['Enable Navidrome Integration'],
			['Playlist Sync'],
			['Export playlists to Navidrome', 'playlist sync'],
			['Playlist folder'],
			['Which playlists']
		]
	},
	plex: {
		label: 'Plex',
		words: 'media server',
		settings: [
			['Plex URL', 'address'],
			['Plex Token', 'key'],
			['Enable Plex integration'],
			['Allow login with Plex', 'sign in']
		]
	},
	youtube: {
		label: 'YouTube',
		words: 'video',
		settings: [
			['Enable YouTube'],
			['API Key'],
			['Enable YouTube API'],
			['Daily Quota Limit', 'quota']
		]
	},
	lastfm: {
		label: 'Last.fm',
		words: 'lastfm scrobble scrobbling now playing',
		settings: [['Allow Last.fm scrobbling'], ['API key'], ['Shared secret']]
	},
	listenbrainz: {
		label: 'ListenBrainz',
		words: 'recommendations scrobble',
		settings: [['ListenBrainz recommendations']]
	},
	spotify: {
		label: 'Spotify',
		words: 'playlist import liked songs',
		settings: [
			['Client ID'],
			['Client Secret'],
			['Redirect Origin (optional)', 'redirect uri'],
			['Enable Spotify integration']
		]
	},
	'live-events': {
		label: 'Live Events',
		words: 'concerts gigs tours',
		settings: [
			['Enable live events'],
			['Event sources', 'jambase ticketmaster skiddle'],
			['Check for new events daily at', 'time']
		]
	},
	'buy-links': {
		label: 'Buy links',
		words: 'where to buy bandcamp itunes store shop',
		settings: [['Store region', 'country']]
	},
	'support-development': {
		label: 'Support development',
		words: 'donate ko-fi github sponsors'
	},
	'discover-sections': {
		label: 'Discover',
		words: 'discover sections shelves recommendations'
	},
	'weekly-set': {
		label: 'New set on',
		words: 'weekly set day week'
	},
	sidebar: {
		label: 'Sidebar',
		words: 'services navigation menu'
	},
	'site-css': {
		label: 'Appearance',
		words: 'custom css style theme',
		settings: [['Let people add their own CSS', 'user css'], ['Site CSS'], ['Editor helpers']]
	},
	'home-layout': {
		label: 'Home layout',
		words: 'home page house layout',
		settings: [['House layout'], ['Edit house layout']]
	},
	'code-cards': {
		label: 'Custom cards',
		words: 'html javascript widgets',
		settings: [['Code cards']]
	},
	'named-feeds': {
		label: 'Named read-only feeds',
		words: 'feed code cards json'
	},
	status: {
		label: 'Health',
		words: 'status problems warnings errors wrong'
	},
	'cached-data': {
		label: 'Cache management',
		words: 'cache clear provider data disk',
		settings: [['Provider data'], ['Library images', 'covers artwork'], ['Clear cache']]
	},
	'musicbrainz-source': {
		label: 'MusicBrainz',
		words: 'metadata mirror brainzmash mb source',
		settings: [
			['BrainzMash', 'privacy'],
			['Rate Limit (requests/sec)', 'rate']
		]
	},
	accounts: {
		label: 'User Management',
		words: 'users accounts people roles members',
		settings: [
			['Create User', 'new user add'],
			['Role', 'admin trusted user'],
			['Import', 'import users'],
			['Sign out everywhere'],
			['Delete user']
		]
	},
	'default-limits': {
		label: 'Quota defaults',
		words: 'quota limits',
		settings: [['Requests'], ['Window (days)'], ['Storage (GB)']]
	},
	'backup-schedule': {
		label: 'Back up every night',
		words: 'backup nightly schedule',
		settings: [['Second folder', 'copy disk']]
	},
	'saved-copies': {
		label: 'Backups',
		words: 'backup restore check saved copies'
	},
	passwords: {
		label: 'Password Security',
		words: 'password',
		settings: [
			['Minimum password length'],
			['Check passwords against Have I Been Pwned', 'hibp breach'],
			['Local database path (optional)', 'hibp']
		]
	},
	'library-downloads': {
		label: 'Library downloads',
		words: 'download zip export who can download'
	},
	hsts: {
		label: 'HTTP Strict Transport Security (HSTS)',
		words: 'https hsts',
		settings: [['Max-Age (seconds)'], ['Include Subdomains'], ['Preload']]
	},
	'content-policy': {
		label: 'Content-security policy',
		words: 'csp frame iframe embed',
		settings: [['Policy', 'enforce report only'], ['Allowed to frame DroppedNeedle']]
	},
	'public-address': {
		label: 'Public address',
		words: 'domain url hostname reverse proxy',
		settings: [['Addresses']]
	},
	'single-sign-on': {
		label: 'Single Sign-On (OIDC)',
		words: 'sso oidc oauth authentik keycloak login',
		settings: [
			['Issuer URL'],
			['Client ID'],
			['Client Secret'],
			['Redirect URI'],
			['Scopes'],
			['Allow login with SSO'],
			['Go straight to SSO']
		]
	},
	'api-keys': {
		label: 'API Keys',
		words: 'token dashboard script',
		settings: [['Create API key'], ['Scope'], ['Expires']]
	},
	'installed-plugins': {
		label: 'Plugins',
		words: 'installed plugins extensions'
	},
	'install-plugin': {
		label: 'Install from GitHub',
		words: 'install plugin'
	},
	'wrapped-api': {
		label: 'Wrapped API',
		words: 'year in review newsletterr stats',
		settings: [['API key']]
	},
	diagnostics: {
		label: 'Diagnostics',
		words: 'debug stats',
		settings: [
			['Outbound provider calls'],
			['Rate limits'],
			['Background jobs'],
			['Job queues'],
			['Recent problems', 'errors log']
		]
	},
	'artist-images': {
		label: 'AudioDB Images',
		words: 'artist images theaudiodb fanart logos',
		settings: [
			['AudioDB Enabled'],
			['API Key'],
			['Name Search Fallback'],
			['Direct Remote Images', 'privacy cdn']
		]
	},
	retention: {
		label: 'Retention',
		words: 'history clean up prune',
		settings: [['Request History (days)'], ['Ignored Albums (days)'], ['Clean-up Interval (hours)']]
	},
	version: {
		label: 'DroppedNeedle',
		words: 'version update release check for updates'
	}
};

/** A block's name, as its row's title and in search. */
export function blockTitle(block: SettingsBlockId): string {
	return SEARCH[block].label;
}

/** A block's row icon, where its page is drawn as rows. */
export function blockIcon(block: SettingsBlockId): KitIcon | undefined {
	return SEARCH[block].icon;
}

export interface SettingsMatch {
	block: SettingsBlockId;
	label: string;
	/** Group / page, then the block when the label is a setting in a block named otherwise. */
	where: string;
}

const wordsOf = (text: string) =>
	text
		.toLowerCase()
		.split(/[^\p{L}\p{N}]+/u)
		.filter(Boolean);

/**
 * The settings where every typed word starts a word of the label, the other
 * words, the block or the page ("cover" finds Covers, not Discover). Labels
 * that start with the typed text come first, then labels holding every
 * word, then the rest; among equals a block comes before the settings inside
 * one, in page order. A member finds only what they can open.
 */
export function searchSettings(query: string, isAdmin: boolean): SettingsMatch[] {
	const typed = wordsOf(query);
	if (typed.length === 0) return [];
	const phrase = query.trim().toLowerCase();
	const holds = (words: string[]) => typed.every((word) => words.some((w) => w.startsWith(word)));
	const ranked: { match: SettingsMatch; rank: number }[] = [];
	for (const [block, entry] of Object.entries(SEARCH) as [SettingsBlockId, SearchBlock][]) {
		const pageId = SETTINGS_BLOCKS[block];
		if (!canOpenSettingsPage(pageId, isAdmin)) continue;
		const page = SETTINGS_PAGES[pageId];
		const place = `${SETTINGS_GROUPS[page.group].label} / ${page.label}`;
		const around = `${entry.label} ${entry.words ?? ''} ${page.label}`;
		const rows: Setting[] = [[entry.label], ...(entry.settings ?? [])];
		rows.forEach(([label, extra], index) => {
			if (!holds(wordsOf(`${label} ${extra ?? ''} ${around}`))) return;
			const tier = label.toLowerCase().startsWith(phrase) ? 0 : holds(wordsOf(label)) ? 1 : 2;
			const rank = tier + (index === 0 ? 0 : 0.5);
			const where = index === 0 || entry.label === page.label ? place : `${place} / ${entry.label}`;
			ranked.push({ match: { block, label, where }, rank });
		});
	}
	return ranked.sort((a, b) => a.rank - b.rank).map(({ match }) => match);
}

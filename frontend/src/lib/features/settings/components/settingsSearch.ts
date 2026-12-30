// The Settings area's words for search, and each block's row title and
// icon. Only /settings loads this file, and Profile for an admin; where each
// block lives is in `state/settingsPages.ts`.
import {
	Activity,
	Archive,
	AudioLines,
	Bell,
	Blocks,
	CalendarClock,
	Code,
	CopyCheck,
	Database,
	DatabaseBackup,
	Disc3,
	Download,
	FileDown,
	Fingerprint,
	FolderDown,
	FolderOpen,
	Gauge,
	Gem,
	Gift,
	HardDrive,
	Heart,
	HeartPulse,
	History,
	Image,
	Images,
	Info,
	Key,
	KeyRound,
	LayoutDashboard,
	Link,
	ListChecks,
	ListOrdered,
	Lock,
	LogIn,
	MapPin,
	MicVocal,
	Palette,
	Puzzle,
	RefreshCw,
	RotateCcw,
	Search,
	ShieldCheck,
	ShoppingBag,
	SlidersHorizontal,
	Smartphone,
	Speaker,
	Tags,
	TextCursorInput,
	Ticket,
	TrendingUp,
	UserPlus,
	Users,
	Webhook
} from 'lucide-svelte';
import DeezerIcon from '$lib/media/icons/DeezerIcon.svelte';
import GitHubIcon from '$lib/media/icons/GitHubIcon.svelte';
import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
import LastFmIcon from '$lib/media/icons/LastFmIcon.svelte';
import LidarrIcon from '$lib/media/icons/LidarrIcon.svelte';
import ListenBrainzIcon from '$lib/media/icons/ListenBrainzIcon.svelte';
import MusicBrainzIcon from '$lib/media/icons/MusicBrainzIcon.svelte';
import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
import NzbgetIcon from '$lib/media/icons/NzbgetIcon.svelte';
import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
import SabnzbdIcon from '$lib/media/icons/SabnzbdIcon.svelte';
import SlskdIcon from '$lib/media/icons/SlskdIcon.svelte';
import SpotifyIcon from '$lib/media/icons/SpotifyIcon.svelte';
import YouTubeIcon from '$lib/media/icons/YouTubeIcon.svelte';
import {
	SETTINGS_BLOCKS,
	SETTINGS_GROUPS,
	SETTINGS_PAGES,
	canOpenSettingsPage,
	settingsHref,
	type SettingsBlockId
} from '../state/settingsPages';
import { findSettings, type RowIcon, type SearchArea, type SearchBlock } from './blockSearch';
import { PROFILE_AREA } from './profileSearch';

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
	'musicbrainz-source': {
		label: 'MusicBrainz source',
		icon: MusicBrainzIcon,
		words: 'musicbrainz metadata mirror brainzmash mb source community official server',
		settings: [
			['MusicBrainz data source', 'brainzmash official mirror community'],
			['API address', 'endpoint url'],
			['Requests a second', 'rate limit']
		]
	},
	acoustid: {
		label: 'AcoustID',
		icon: Fingerprint,
		words: 'fingerprint identify untagged',
		settings: [['AcoustID application key', 'api key'], ['AcoustID user key']]
	},
	'artist-images': {
		label: 'Artist images',
		icon: Images,
		words: 'theaudiodb audiodb fanart logos banners advanced',
		settings: [
			['Use TheAudioDB', 'audiodb enabled'],
			['TheAudioDB key', 'api key premium'],
			['Search by name when the ID finds nothing', 'name search fallback'],
			['Load images straight from TheAudioDB', 'direct remote images privacy cdn']
		]
	},
	'local-covers': {
		label: 'Local covers first',
		icon: Image,
		words: 'prefer local covers cover art artwork album art folder.jpg embedded'
	},
	'online-lyrics': {
		label: 'Online lyrics',
		icon: MicVocal,
		words: 'look up lyrics lrclib synced self-hosted url',
		settings: [
			['Look up lyrics online', 'lrclib enabled'],
			['LRCLIB server address', 'self-hosted url custom server']
		]
	},
	'edition-choice': {
		label: 'Edition choice',
		icon: Disc3,
		words: 'edition preferences remaster deluxe vinyl cd original pressing',
		settings: [
			['Release status', 'official bootleg promotion'],
			['Format', 'cd vinyl digital'],
			['Countries', 'country region'],
			['Release date', 'oldest newest'],
			['Standard or deluxe', 'bonus tracks'],
			['Avoid unless nothing else fits', 'live compilation remix soundtrack demo']
		]
	},
	'release-types': {
		label: 'Release types',
		icon: Tags,
		words: 'album ep single followed artists',
		settings: [
			['Primary types', 'album ep single broadcast'],
			['Secondary types', 'live compilation remix soundtrack demo mixtape']
		]
	},
	'source-order': {
		label: 'Order',
		icon: ListOrdered,
		words: 'source priority first fallback download client'
	},
	slskd: {
		label: 'slskd',
		icon: SlskdIcon,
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
		icon: SabnzbdIcon,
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
		icon: NzbgetIcon,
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
		icon: DeezerIcon,
		words: 'deezer arl download client use enable',
		settings: [
			['Deemix URL', 'address'],
			['Downloads folder', 'path']
		]
	},
	'usenet-search': {
		label: 'Usenet search',
		icon: Search,
		words: 'usenet search indexers prowlarr newznab backend',
		settings: [
			['Search via', 'backend individual indexers prowlarr'],
			['Add indexer', 'newznab'],
			['Prowlarr URL', 'address'],
			['Prowlarr API key'],
			['Use Prowlarr']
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
	'audio-verification': {
		label: 'Audio verification',
		icon: ShieldCheck,
		words: 'forensics fake flac transcode md5 checksum dynamic range dr14 loudness war',
		settings: [
			['Fake-FLAC / transcode check', 'spectral cutoff upsample'],
			['Corrupt FLAC checksum (MD5)', 'bitrot streaminfo'],
			['Protect dynamic range on upgrades', 'dr drop remaster'],
			['Max allowed drop', 'dr threshold']
		]
	},
	'picking-a-copy': {
		label: 'Picking a copy',
		icon: CopyCheck,
		words: 'manual review choose release',
		settings: [['When to let me pick a copy']]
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
	jellyfin: {
		label: 'Jellyfin',
		icon: JellyfinIcon,
		words: 'media server',
		settings: [
			['Jellyfin URL', 'address'],
			['API key'],
			['User'],
			['Use Jellyfin', 'enable'],
			['Sign in with Jellyfin', 'login']
		]
	},
	navidrome: {
		label: 'Navidrome',
		icon: NavidromeIcon,
		words: 'media server subsonic',
		settings: [
			['Navidrome URL', 'address'],
			['Username'],
			['Password'],
			['Use Navidrome', 'enable integration'],
			['Export playlists to Navidrome', 'playlist sync'],
			['Playlist folder'],
			['Which playlists'],
			['Remove playlists I delete or hide', 'exported files']
		]
	},
	plex: {
		label: 'Plex',
		icon: PlexIcon,
		words: 'media server',
		settings: [
			['Plex URL', 'address'],
			['Plex token', 'key'],
			['Music libraries'],
			['Use Plex', 'enable integration'],
			['Allow sign-in with Plex', 'login']
		]
	},
	youtube: {
		label: 'YouTube',
		icon: YouTubeIcon,
		words: 'video links',
		settings: [
			['Use YouTube', 'enable'],
			['YouTube API key'],
			['Find links automatically', 'youtube api'],
			['Lookups a day', 'daily quota limit']
		]
	},
	lastfm: {
		label: 'Last.fm',
		icon: LastFmIcon,
		words: 'lastfm scrobble scrobbling now playing',
		settings: [['Allow Last.fm scrobbling'], ['API key'], ['Shared secret']]
	},
	listenbrainz: {
		label: 'ListenBrainz',
		icon: ListenBrainzIcon,
		words: 'recommendations scrobble popular lists genres',
		settings: [['ListenBrainz recommendations']]
	},
	'scrobble-servers': {
		label: 'Scrobble servers',
		icon: AudioLines,
		words: 'listenbrainz koito maloja scrobble scrobbling custom servers',
		settings: [['Name'], ['Address', 'url'], ['Allow scrobbling', 'on off']]
	},
	spotify: {
		label: 'Spotify',
		icon: SpotifyIcon,
		words: 'playlist import liked songs',
		settings: [
			['Client ID'],
			['Client secret'],
			['Redirect address (optional)', 'redirect origin uri'],
			['Use Spotify', 'enable integration']
		]
	},
	'live-events': {
		label: 'Live events',
		icon: CalendarClock,
		words: 'concerts gigs tours',
		settings: [
			['Show live events', 'enable'],
			['Search for concerts by', 'followed artists library'],
			['Event sources', 'jambase ticketmaster skiddle'],
			['Check for new events daily at', 'time']
		]
	},
	'lidarr-import': {
		label: 'Lidarr import',
		icon: LidarrIcon,
		words: 'lidarr monitored artists follow sync',
		settings: [['Lidarr URL', 'address'], ['Lidarr API key'], ['Import artists', 'artist sync']]
	},
	notifications: {
		label: 'Notifications',
		icon: Bell,
		words: 'ntfy discord webhook alerts push notify',
		settings: [
			['ntfy server', 'address url'],
			['ntfy access token', 'access token'],
			['Allow private / LAN server', 'lan http'],
			['Allow notifications', 'enable on off']
		]
	},
	'admin-notifications': {
		label: 'Admin notifications',
		icon: Webhook,
		words: 'ntfy discord webhook alerts approvals held imports upgrades',
		settings: [
			['Add target', 'destination'],
			['Approvals waiting'],
			['Imports held'],
			['Albums upgraded']
		]
	},
	sonos: {
		label: 'Sonos',
		icon: Speaker,
		words: 'sonos speakers hardware rooms upnp lan cloud playback audio devices multiroom',
		settings: [
			['Local network speakers', 'lan upnp s1 s2'],
			['Who can control local speakers', 'admin curator access'],
			['Speaker IP addresses', 'seed ip docker vlan ssdp'],
			['Local server address', 'lan url reverse proxy nat'],
			['Sonos Cloud', 'remote server oauth cloud control'],
			['Client key', 'client id'],
			['Client secret', 'secret key'],
			['Speaker address', 'public https origin callback']
		]
	},
	accounts: {
		label: 'Accounts',
		icon: Users,
		words: 'users user management accounts people roles members',
		settings: [
			['Create User', 'new user add'],
			['Role', 'admin trusted user'],
			['Import', 'import users'],
			['Sign out everywhere'],
			['Delete user']
		]
	},
	'new-accounts': {
		label: 'New accounts',
		icon: UserPlus,
		words: 'new accounts library own whole approval adds defaults',
		settings: [
			['New accounts start with', 'own whole library'],
			["New accounts' adds need approval"]
		]
	},
	'default-limits': {
		label: 'Default limits',
		icon: Gauge,
		words: 'quota defaults limits',
		settings: [['Requests'], ['Window (days)'], ['Storage (GB)']]
	},
	passwords: {
		label: 'Passwords',
		icon: KeyRound,
		words: 'password security',
		settings: [
			['Minimum password length'],
			['Check passwords against Have I Been Pwned', 'hibp breach'],
			['Local database path (optional)', 'hibp']
		]
	},
	'single-sign-on': {
		label: 'Single sign-on',
		icon: LogIn,
		words: 'sso oidc oauth authentik keycloak login',
		settings: [
			['Issuer URL'],
			['Client ID'],
			['Client secret'],
			['Redirect URI'],
			['Scopes'],
			['Allow login with SSO'],
			['Go straight to SSO']
		]
	},
	'library-downloads': {
		label: 'Library downloads',
		icon: FileDown,
		words: 'download zip export who can download'
	},
	'share-links': {
		label: 'Share links',
		icon: Link,
		words: 'share guest jam link soundiiz save playlist',
		settings: [
			['Longest a link lasts', 'expire days'],
			['Save to a music service', 'soundiiz spotify apple youtube']
		]
	},
	'music-apps': {
		label: 'Music apps',
		icon: Smartphone,
		words: 'protocols connect apps subsonic symfonium finamp streaming',
		settings: [
			['OpenSubsonic API', 'subsonic symfonium feishin'],
			['Jellyfin-compatible API', 'finamp jellify'],
			['On-the-fly transcoding', 'transcode'],
			['Default format', 'transcode opus mp3'],
			['Max bitrate (kbps)', 'transcode']
		]
	},
	'app-passwords': {
		label: 'App-passwords',
		icon: Ticket,
		words: 'connected app password revoke'
	},
	'sign-in-from-apps': {
		label: 'Sign-in from apps',
		icon: LogIn,
		words: 'oauth device code app registration',
		settings: [
			['App registrations', 'client id'],
			['Sign in with a code', 'device'],
			['Approve codes in the app'],
			['Return addresses', 'redirect']
		]
	},
	'api-keys': {
		label: 'API keys',
		icon: Key,
		words: 'token dashboard script',
		settings: [['Create API key'], ['Scope'], ['Expires']]
	},
	'wrapped-api': {
		label: 'Wrapped API',
		icon: Gift,
		words: 'year in review newsletterr stats',
		settings: [['API key']]
	},
	'home-layout': {
		label: 'Home layout',
		icon: LayoutDashboard,
		words: 'home page house layout personalization',
		settings: [['House layout'], ['Edit house layout']]
	},
	'code-cards': {
		label: 'Code cards',
		icon: Code,
		words: 'custom cards html javascript widgets personalization',
		settings: [['Code cards'], ['Plugin routes'], ['Named feeds', 'feed read-only json dn.feed']]
	},
	'site-css': {
		label: 'Site CSS',
		icon: Palette,
		words: 'appearance custom css style theme moderate',
		settings: [
			['Let people add their own CSS', 'user css'],
			['Site CSS'],
			['Editor helpers'],
			['Shared CSS themes', 'shared moderate disable']
		]
	},
	'buy-links': {
		label: 'Buy links',
		icon: ShoppingBag,
		words: 'get it where to buy bandcamp itunes store shop',
		settings: [['Store region', 'country']]
	},
	status: {
		label: 'Status',
		icon: HeartPulse,
		words: 'health problems warnings errors wrong'
	},
	'setup-checklist': {
		label: 'Setup checklist',
		icon: ListChecks,
		words: 'setup guide getting started onboarding'
	},
	diagnostics: {
		label: 'Diagnostics',
		icon: Activity,
		words: 'debug stats support bundle logs',
		settings: [
			['Outbound provider calls'],
			['Rate limits'],
			['Background jobs'],
			['Job queues'],
			['Recent problems', 'errors log']
		]
	},
	'backup-schedule': {
		label: 'Schedule',
		icon: DatabaseBackup,
		words: 'backup nightly schedule back up every night',
		settings: [['Second folder', 'copy disk']]
	},
	'saved-copies': {
		label: 'Saved copies',
		icon: Archive,
		words: 'backups backup restore check'
	},
	'cached-data': {
		label: 'Cached data',
		icon: Database,
		words: 'cache management clear provider data disk',
		settings: [['Provider data'], ['Library images', 'covers artwork'], ['Clear cache']]
	},
	retention: {
		label: 'Retention',
		icon: History,
		words: 'history clean up prune advanced unheld recycle nobody songs',
		settings: [
			['Request History (days)'],
			['Ignored Albums (days)'],
			['Clean-up Interval (hours)'],
			['Auto-recycle songs nobody has', 'unheld songs recycle bin'],
			['Wait before recycling (days)', 'unheld grace period']
		]
	},
	'public-address': {
		label: 'Public address',
		icon: MapPin,
		words: 'domain url hostname reverse proxy origin not allowed',
		settings: [['Addresses']]
	},
	'content-policy': {
		label: 'Content policy',
		icon: ShieldCheck,
		words: 'content-security policy csp frame iframe embed',
		settings: [['Policy', 'enforce report only'], ['Allowed to frame DroppedNeedle']]
	},
	hsts: {
		label: 'HTTPS only (HSTS)',
		icon: Lock,
		words: 'http strict transport security https hsts',
		settings: [['Max-Age (seconds)'], ['Include subdomains'], ['Preload']]
	},
	'installed-plugins': {
		label: 'Installed',
		icon: Puzzle,
		words: 'installed plugins extensions'
	},
	'install-plugin': {
		label: 'Install from GitHub',
		icon: GitHubIcon,
		words: 'install plugin'
	},
	version: {
		label: 'Version',
		icon: Info,
		words: 'droppedneedle version update release check for updates'
	},
	'support-development': {
		label: 'Support development',
		icon: Heart,
		words: 'donate ko-fi github sponsors'
	}
};

/** A block's name, as its row's title and in search. */
export function blockTitle(block: SettingsBlockId): string {
	return SEARCH[block].label;
}

/** A block's row icon, where its page is drawn as rows. */
export function blockIcon(block: SettingsBlockId): RowIcon | undefined {
	return SEARCH[block].icon;
}

/** The Settings area as search sees it. */
export function settingsArea(isAdmin: boolean): SearchArea<SettingsBlockId> {
	return {
		blocks: SEARCH,
		opens: (block) => canOpenSettingsPage(SETTINGS_BLOCKS[block], isAdmin),
		place: (block) => {
			const page = SETTINGS_PAGES[SETTINGS_BLOCKS[block]];
			return {
				page: page.label,
				words: `settings ${SETTINGS_GROUPS[page.group]}`,
				where: `Settings / ${page.label}`
			};
		},
		href: settingsHref
	};
}

/** What "Search settings" finds on the Settings page: Settings' rows, then Profile's. */
export function searchSettings(query: string) {
	return findSettings(query, [settingsArea(true), PROFILE_AREA]);
}

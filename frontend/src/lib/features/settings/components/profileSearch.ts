// The Profile area's sections and its words for search: each section's one
// line and icon for the menu, and each block's row title and icon. Where each
// block lives is in `state/settingsPages.ts`.
import {
	AudioLines,
	AtSign,
	Bell,
	Eye,
	History,
	Share2,
	Smartphone,
	Speaker,
	Star,
	Ticket,
	CalendarDays,
	Code,
	Compass,
	Disc3,
	Flame,
	Library,
	Link2,
	ListFilter,
	ListMusic,
	ListRestart,
	LockKeyhole,
	Mail,
	MonitorSmartphone,
	PanelLeft,
	RadioTower,
	SunMoon,
	UserRound,
	Waypoints
} from 'lucide-svelte';
import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
import LastFmIcon from '$lib/media/icons/LastFmIcon.svelte';
import ListenBrainzIcon from '$lib/media/icons/ListenBrainzIcon.svelte';
import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
import SpotifyIcon from '$lib/media/icons/SpotifyIcon.svelte';
import {
	PROFILE_BLOCKS,
	PROFILE_SECTIONS,
	profileHref,
	type ProfileBlockId,
	type ProfileSectionId
} from '../state/settingsPages';
import type { RowIcon, SearchArea, SearchBlock } from './blockSearch';

interface SectionCode {
	/** What the section is for, under its title and in the menu on a phone. */
	line: string;
	icon: RowIcon;
}

export const PROFILE_SECTION_CODE: Record<ProfileSectionId, SectionCode> = {
	account: { line: 'How you sign in, and where you are signed in.', icon: UserRound },
	appearance: { line: 'How DroppedNeedle looks for you, on every device.', icon: SunMoon },
	discover: { line: 'What gets picked for you, and when.', icon: Compass },
	scrobbling: { line: 'Where your plays go, and who sees them.', icon: RadioTower },
	accounts: {
		line: 'Your own login on each service and where alerts go.',
		icon: Link2
	},
	apps: { line: 'Music apps you use, and links you have given out.', icon: Waypoints },
	music: { line: 'What you can play, and how ratings work.', icon: Library }
};

const SEARCH: Record<ProfileBlockId, SearchBlock> = {
	username: { label: 'Username', icon: AtSign, words: 'name login handle sign in' },
	email: { label: 'Email', icon: Mail, words: 'mail address e-mail' },
	password: {
		label: 'Password',
		icon: LockKeyhole,
		words: 'change set sign in',
		settings: [['Current password'], ['New password']]
	},
	'signed-in': {
		label: 'Signed in',
		icon: MonitorSmartphone,
		words: 'sessions devices browsers apps revoke',
		settings: [['Sign out everywhere', 'log out sessions']]
	},
	theme: { label: 'Theme', icon: SunMoon, words: 'dark light midnight system colour color' },
	'popular-tracks': {
		label: 'Popular tracks',
		icon: Flame,
		words: 'flames album pages standouts listenbrainz'
	},
	sidebar: { label: 'Sidebar', icon: PanelLeft, words: 'services menu navigation hide show' },
	'custom-css': {
		label: 'Custom CSS',
		icon: Code,
		words: 'style stylesheet theme look',
		settings: [
			['Use my CSS'],
			['Live preview'],
			['Save as theme', 'css themes presets saved'],
			['Shared themes', 'share unshare fork'],
			['Theme packages', 'export import package json']
		]
	},
	'discover-sections': {
		label: 'Discover sections',
		icon: Compass,
		words: 'shelves home show hide'
	},
	'weekly-set': {
		label: 'Weekly set',
		icon: CalendarDays,
		words: 'day new set week',
		settings: [['New set on', 'day']]
	},
	'weekly-mix': {
		label: 'Your Weekly Mix',
		icon: Disc3,
		words: 'personal mix playlist listenbrainz refresh',
		settings: [['Request missing music', 'auto request'], ['Refresh my mix']]
	},
	'app-playlists': {
		label: 'Playlists in my apps',
		icon: ListMusic,
		words: 'subsonic jellyfin apps daily mixes discover playlists'
	},
	rotation: {
		label: 'Lists on rotation',
		icon: ListRestart,
		words: 'playlists monday rotation'
	},
	'rotation-taste': {
		label: 'Lists follow my taste',
		icon: ListRestart,
		words: 'rotation playlists taste artists shared library'
	},
	'my-listenbrainz': {
		label: 'ListenBrainz',
		icon: ListenBrainzIcon,
		words: 'scrobble scrobbling link token account recommendations',
		settings: [['Scrobble to ListenBrainz'], ['User token'], ['Also import my listening history']]
	},
	'my-lastfm': {
		label: 'Last.fm',
		icon: LastFmIcon,
		words: 'scrobble scrobbling link account now playing lastfm',
		settings: [['Scrobble to Last.fm'], ['Last.fm API key', 'shared secret']]
	},
	'my-scrobble-servers': {
		label: 'Scrobble servers',
		icon: AudioLines,
		words: 'listenbrainz koito maloja custom scrobble scrobbling server token',
		settings: [['API token'], ['Disconnect']]
	},
	'navidrome-scrobbles': {
		label: 'Navidrome sends them',
		icon: NavidromeIcon,
		words: 'navidrome scrobbles external twice handle'
	},
	'now-playing': {
		label: 'Now Playing',
		icon: Eye,
		words: 'visibility activity listening others see hide privacy'
	},
	'listening-history': {
		label: 'Listening history',
		icon: History,
		words: 'listens import export file listenbrainz forget',
		settings: [
			['Import from ListenBrainz'],
			['Add a ListenBrainz export file', 'upload zip'],
			['Forget my history', 'delete clear erase']
		]
	},
	'my-navidrome': {
		label: 'Navidrome',
		icon: NavidromeIcon,
		words: 'media server account link plays',
		settings: [['Music folders', 'navidrome folders catalog']]
	},
	'my-jellyfin': {
		label: 'Jellyfin',
		icon: JellyfinIcon,
		words: 'media server account link plays'
	},
	'my-plex': { label: 'Plex', icon: PlexIcon, words: 'media server account link plays' },
	'my-spotify': {
		label: 'Spotify',
		icon: SpotifyIcon,
		words: 'playlists liked songs import sync account link'
	},
	'my-sonos': {
		label: 'Sonos',
		icon: Speaker,
		words: 'sonos speakers rooms account link cloud'
	},
	'my-notifications': {
		label: 'Notifications',
		icon: Bell,
		words: 'ntfy discord alerts push notify webhook topic',
		settings: [
			['ntfy topic'],
			['Discord webhook'],
			['Request ready'],
			['Request failed'],
			['Request approved or declined'],
			['Wanted album arrived'],
			['Followed artist release queued']
		]
	},
	'my-app-passwords': {
		label: 'App-passwords',
		icon: Ticket,
		words: 'connect apps password revoke device symfonium finamp'
	},
	'connect-app': {
		label: 'Connect an app',
		icon: Smartphone,
		words: 'server address url opensubsonic subsonic jellyfin apps streaming'
	},
	'public-playlists': {
		label: "Other people's playlists",
		icon: ListMusic,
		words: 'public playlists apps shared others'
	},
	'smart-playlists': {
		label: 'Smart playlists',
		icon: ListFilter,
		words: 'smart playlists rules apps read-only subsonic jellyfin'
	},
	'my-share-links': {
		label: 'Share links',
		icon: Share2,
		words: 'share link guest expire delete'
	},
	libraries: {
		label: 'Libraries',
		icon: Library,
		words: 'songs albums artists counts sources local files'
	},
	'shared-ratings': {
		label: 'One rating for every copy',
		icon: Star,
		words: 'share ratings copies stars recording'
	}
};

/** A Profile block's name, as its row's title and in search. */
export function profileBlockTitle(block: ProfileBlockId): string {
	return SEARCH[block].label;
}

/** A Profile block's row icon. */
export function profileBlockIcon(block: ProfileBlockId): RowIcon | undefined {
	return SEARCH[block].icon;
}

/** The Profile area as search sees it: everyone opens all of it. */
export const PROFILE_AREA: SearchArea<ProfileBlockId> = {
	blocks: SEARCH,
	opens: () => true,
	place: (block) => {
		const page = PROFILE_SECTIONS[PROFILE_BLOCKS[block]].label;
		return { page, words: 'profile', where: `Profile / ${page}` };
	},
	href: profileHref
};

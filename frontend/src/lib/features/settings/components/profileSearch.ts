// The Profile area's sections and its words for search: each section's one
// line and icon for the menu, and each block's row title and icon. Where each
// block lives is in `state/settingsPages.ts`.
import {
	AtSign,
	CalendarDays,
	Code,
	Compass,
	Flame,
	Library,
	Link2,
	ListMusic,
	ListRestart,
	LockKeyhole,
	Mail,
	MonitorSmartphone,
	PanelLeft,
	RadioTower,
	Sparkles,
	SunMoon,
	UserRound,
	Waypoints
} from 'lucide-svelte';
import {
	PROFILE_BLOCKS,
	PROFILE_SECTIONS,
	profileHref,
	type ProfileBlockId,
	type ProfileSectionId
} from '../state/settingsPages';
import { findSettings, type RowIcon, type SearchArea, type SearchBlock } from './blockSearch';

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
	accounts: { line: 'Your own login on each service, so plays count as you.', icon: Link2 },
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
		settings: [['Use my CSS'], ['Live preview']]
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
		icon: Sparkles,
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
		return { page, where: `Profile / ${page}` };
	},
	href: profileHref
};

/** What "Search settings" finds on Profile. */
export function searchProfile(query: string) {
	return findSettings(query, [PROFILE_AREA]);
}

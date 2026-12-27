// Every navigation destination, once. The sidebar, the phone's bottom bar and
// its More sheet all render from this list, so a destination is added, moved
// or hidden here and nowhere else.
import type { KitIcon } from '$lib/ui/Button.svelte';
import {
	AudioWaveform,
	Bell,
	Cog,
	Compass,
	Download,
	Headphones,
	House,
	Inbox,
	LibraryBig,
	ListChecks,
	ListMusic,
	Menu,
	Search,
	Settings,
	ShieldCheck,
	Trash2
} from 'lucide-svelte';
import { withBasePath } from '$lib/utils/basePath';
import { settingsPath } from '$lib/features/settings/state/settingsPages';

/** Who sees a destination: everyone, curators (admins and trusted users), or admins. */
export type NavAudience = 'everyone' | 'curator' | 'admin';

/** A live marker on a destination; each nav draws it in its own style. */
export type NavBadge =
	'library-sync' | 'downloads' | 'following' | 'approvals' | 'check-albums' | 'update';

/** The sidebar's sections, top to bottom. `footer` is the icon row at the bottom. */
export type SidebarGroup = 'search' | 'browse' | 'requests' | 'admin' | 'footer';

/** Whether the current path (without the base path) highlights a destination. */
export type NavMatch = (path: string, tab?: string | null) => boolean;

export interface NavItem {
	id: string;
	label: string;
	icon: KitIcon;
	/** A small second icon in the icon's corner, in the library-management colour. */
	iconMark?: KitIcon;
	/** App path without the base path. Absent for Search, which opens the search dialog. */
	href?: string;
	/** Where it points instead while an update is waiting. */
	updateHref?: string;
	audience: NavAudience;
	/** A service's own page: listed only while the service is set up and not hidden. */
	service?: ServiceSource;
	/** Visible to everyone while sound analysis is on; admins still see it while off. */
	requiresSound?: boolean;
	badge?: NavBadge;
	/** In the sidebar; with no `active` it never highlights there. */
	sidebar?: { group: SidebarGroup; active?: NavMatch };
	/** In the phone's bottom bar, in list order. */
	bottom?: { active: NavMatch };
	/** In the phone's More sheet; `badge: false` leaves the badge off there. */
	more?: { active: NavMatch; badge?: false };
}

export interface NavViewer {
	isAdmin: boolean;
	/** Admin or trusted: may act on albums' editions. */
	isCurator: boolean;
	/** Whether server-wide sound analysis is currently enabled. */
	soundAnalysisEnabled?: boolean;
}

export const exactly =
	(target: string): NavMatch =>
	(path) =>
		path === target;

export const within =
	(prefix: string): NavMatch =>
	(path) =>
		path === prefix || path.startsWith(`${prefix}/`);

/** Where a connected service's pages start, and the rail's service row entry. */
export type ServiceSource = 'youtube' | 'jellyfin' | 'navidrome' | 'plex' | 'localfiles';

const SERVICE_PATHS: Record<ServiceSource, string> = {
	youtube: '/library/youtube',
	jellyfin: '/library/jellyfin',
	navidrome: '/library/navidrome',
	plex: '/library/plex',
	localfiles: '/library/local'
};

/** A service's own page, without the base path. */
export const servicePath = (source: ServiceSource): string => SERVICE_PATHS[source];

const inService: NavMatch = (path) =>
	Object.values(SERVICE_PATHS).some((prefix) => within(prefix)(path));

// Library Management, Check albums, Duplicates and the Recycle Bin live under
// /library but are their own destinations.
const inLibraryArea: NavMatch = (path) =>
	within('/library')(path) &&
	!within('/library/management')(path) &&
	!within('/library/review')(path) &&
	!within('/library/duplicates')(path) &&
	!within('/library/recycle-bin')(path);

// The rail marks a service on its own pages, so Library stays the way back to the hub.
const inLibrary: NavMatch = (path) => inLibraryArea(path) && !inService(path);

// The bottom bar has no service tabs, so Library stays lit on their pages, except the
// Listening Room, which lights More.
const inLibraryOnPhone: NavMatch = (path) =>
	inLibraryArea(path) && !within(servicePath('localfiles'))(path);

export const navItems: NavItem[] = [
	{
		id: 'home',
		label: 'Home',
		icon: House,
		href: '/',
		audience: 'everyone',
		sidebar: { group: 'browse', active: exactly('/') },
		bottom: { active: exactly('/') }
	},
	{
		id: 'discover',
		label: 'Discover',
		icon: Compass,
		href: '/discover',
		audience: 'everyone',
		sidebar: { group: 'browse', active: within('/discover') },
		bottom: { active: within('/discover') }
	},
	{
		id: 'sound',
		label: 'Sound',
		icon: AudioWaveform,
		href: '/sound',
		audience: 'everyone',
		requiresSound: true,
		sidebar: { group: 'browse', active: within('/sound') },
		more: { active: within('/sound') }
	},
	{
		id: 'search',
		label: 'Search',
		icon: Search,
		audience: 'everyone',
		sidebar: { group: 'search' },
		bottom: { active: within('/search') }
	},
	{
		id: 'library',
		label: 'Library',
		icon: Menu,
		href: '/library',
		audience: 'everyone',
		badge: 'library-sync',
		sidebar: { group: 'browse', active: inLibrary },
		bottom: { active: inLibraryOnPhone }
	},
	{
		// The Listening Room is the local service's page. The rail already lists the
		// service; on a phone the bottom bar has no room, so the More sheet holds it.
		id: 'listening-room',
		label: 'Listening Room',
		icon: Headphones,
		href: servicePath('localfiles'),
		audience: 'everyone',
		service: 'localfiles',
		more: { active: within(servicePath('localfiles')) }
	},
	{
		id: 'downloads',
		label: 'Downloads',
		icon: Download,
		href: '/downloads',
		audience: 'everyone',
		badge: 'downloads',
		sidebar: { group: 'browse', active: within('/downloads') },
		more: { active: within('/downloads'), badge: false }
	},
	{
		id: 'following',
		label: 'Following',
		icon: Bell,
		href: '/following',
		audience: 'everyone',
		badge: 'following',
		sidebar: { group: 'browse', active: within('/following') },
		more: { active: within('/following'), badge: false }
	},
	{
		id: 'playlists',
		label: 'Playlists',
		icon: ListMusic,
		href: '/playlists',
		audience: 'everyone',
		sidebar: { group: 'browse', active: within('/playlists') },
		more: { active: within('/playlists') }
	},
	{
		id: 'requests',
		label: 'Requests',
		icon: Inbox,
		href: '/requests',
		audience: 'everyone',
		sidebar: {
			group: 'requests',
			active: (path, tab) => within('/requests')(path) && tab !== 'approvals'
		},
		more: {
			active: (path, tab) => within('/requests')(path) && tab !== 'approvals'
		}
	},
	{
		id: 'library-management',
		label: 'Library Management',
		icon: LibraryBig,
		iconMark: Cog,
		href: '/library/management',
		audience: 'admin',
		sidebar: { group: 'admin', active: within('/library/management') },
		more: { active: within('/library/management') }
	},
	{
		id: 'approvals',
		label: 'Approvals',
		icon: ShieldCheck,
		href: '/requests?tab=approvals',
		audience: 'admin',
		badge: 'approvals',
		sidebar: {
			group: 'admin',
			active: (path, tab) => within('/requests')(path) && tab === 'approvals'
		},
		more: {
			active: (path, tab) => within('/requests')(path) && tab === 'approvals'
		}
	},
	{
		id: 'review',
		label: 'Check albums',
		icon: ListChecks,
		href: '/library/review',
		audience: 'curator',
		badge: 'check-albums',
		sidebar: {
			group: 'admin',
			active: (path) => within('/library/review')(path) || within('/library/duplicates')(path)
		},
		more: {
			active: (path) => within('/library/review')(path) || within('/library/duplicates')(path)
		}
	},
	{
		id: 'recycle-bin',
		label: 'Recycle Bin',
		icon: Trash2,
		href: '/library/recycle-bin',
		audience: 'curator',
		sidebar: { group: 'admin', active: within('/library/recycle-bin') },
		more: { active: within('/library/recycle-bin') }
	},
	{
		id: 'settings',
		label: 'Settings',
		icon: Settings,
		href: '/settings',
		updateHref: settingsPath('version'),
		audience: 'admin',
		badge: 'update',
		sidebar: { group: 'footer', active: within('/settings') },
		bottom: { active: within('/settings') }
	}
];

export function canSee(item: NavItem, viewer: NavViewer): boolean {
	if (item.requiresSound && !viewer.soundAnalysisEnabled && !viewer.isAdmin) return false;
	if (item.audience === 'admin') return viewer.isAdmin;
	if (item.audience === 'curator') return viewer.isCurator;
	return true;
}

export function navHref(item: NavItem, updateAvailable: boolean): string {
	const path = updateAvailable && item.updateHref ? item.updateHref : (item.href ?? '/');
	return withBasePath(path);
}

/** The More tab highlights on any path the sheet holds, whoever is viewing. */
export function isMoreActive(path: string, tab?: string | null): boolean {
	return navItems.some((item) => item.more?.active(path, tab));
}

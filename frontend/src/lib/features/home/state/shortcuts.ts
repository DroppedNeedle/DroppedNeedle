// Quick links: each a real destination from the navigation list, plus the
// year in review, shown only to people who may open it.
import { Activity, CalendarHeart } from 'lucide-svelte';
import { canSee, navItems, type NavItem, type NavViewer } from '$lib/shell/navItems';
import type { KitIcon } from '$lib/ui/Button.svelte';
import type { components } from '$lib/api/v3/openapi';

export type ShortcutTarget = components['schemas']['ShortcutTarget'];

export interface Shortcut {
	target: ShortcutTarget;
	label: string;
	icon: KitIcon;
	/** App path without the base path. */
	href: string;
}

const NAV_ID: Record<Exclude<ShortcutTarget, 'your_year' | 'audio_health'>, string> = {
	library: 'library',
	listening_room: 'listening-room',
	discover: 'discover',
	sound: 'sound',
	playlists: 'playlists',
	following: 'following',
	requests: 'requests',
	downloads: 'downloads',
	approvals: 'approvals',
	check_albums: 'review',
	library_management: 'library-management',
	recycle_bin: 'recycle-bin',
	settings: 'settings'
};

/** Every link a quick links widget may hold, in the order the builder lists them. */
export const SHORTCUT_TARGETS: readonly ShortcutTarget[] = [
	'library',
	'playlists',
	'discover',
	'sound',
	'requests',
	'your_year',
	'following',
	'listening_room',
	'downloads',
	'approvals',
	'check_albums',
	'library_management',
	'audio_health',
	'recycle_bin',
	'settings'
];

const YOUR_YEAR: Shortcut = {
	target: 'your_year',
	label: 'Your year',
	icon: CalendarHeart,
	href: '/your-year'
};

const AUDIO_HEALTH: Shortcut = {
	target: 'audio_health',
	label: 'Audio Health',
	icon: Activity,
	href: '/library/management?tab=audio-health'
};

/** A target's destination for this viewer, or null when they may not open it. */
export function shortcutFor(target: ShortcutTarget, viewer: NavViewer): Shortcut | null {
	if (target === 'your_year') return YOUR_YEAR;
	if (target === 'audio_health') return viewer.isAdmin ? AUDIO_HEALTH : null;
	const item: NavItem | undefined = navItems.find((nav) => nav.id === NAV_ID[target]);
	if (!item?.href || !canSee(item, viewer)) return null;
	return { target, label: item.label, icon: item.icon, href: item.href };
}

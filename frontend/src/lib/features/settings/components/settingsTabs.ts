// Each Settings page's icon and the code that draws it, loaded only when the
// page opens. Its label, group and who may open it are in
// `state/settingsPages.ts`; a page missing here does not compile.
import type { Component } from 'svelte';
import {
	Activity,
	AudioLines,
	Blocks,
	CalendarClock,
	CloudDownload,
	Compass,
	Database,
	DatabaseBackup,
	Disc3,
	Gift,
	Globe,
	HardDriveDownload,
	HeartPulse,
	Info,
	KeyRound,
	LayoutDashboard,
	Music,
	Palette,
	PanelLeft,
	Radio,
	Search,
	Settings,
	Settings2,
	ShieldCheck,
	ShoppingBag,
	Users,
	Waypoints
} from 'lucide-svelte';

import type { KitIcon } from '$lib/ui/Button.svelte';
import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
import SpotifyIcon from '$lib/media/icons/SpotifyIcon.svelte';
import YouTubeIcon from '$lib/media/icons/YouTubeIcon.svelte';
import { canOpenSettingsPage, isSettingsPage, type SettingsPageId } from '../state/settingsPages';

interface PageCode {
	/** A Lucide icon or a service's own mark. */
	icon: KitIcon | Component<{ class?: string }>;
	load: () => Promise<{ default: Component }>;
}

export const SETTINGS_PAGE_CODE: Record<SettingsPageId, PageCode> = {
	library: { icon: Music, load: () => import('./SettingsLibrary.svelte') },
	editions: { icon: Disc3, load: () => import('./SettingsEditions.svelte') },
	'download-client': {
		icon: HardDriveDownload,
		load: () => import('./SettingsDownloadClients.svelte')
	},
	indexers: { icon: Search, load: () => import('./SettingsIndexers.svelte') },
	'lidarr-import': { icon: CloudDownload, load: () => import('./SettingsLidarrImport.svelte') },
	'connect-apps': { icon: Waypoints, load: () => import('./SettingsConnectApps.svelte') },
	jellyfin: { icon: JellyfinIcon, load: () => import('./SettingsJellyfin.svelte') },
	navidrome: { icon: NavidromeIcon, load: () => import('./SettingsNavidrome.svelte') },
	plex: { icon: PlexIcon, load: () => import('./SettingsPlex.svelte') },
	youtube: { icon: YouTubeIcon, load: () => import('./SettingsYouTube.svelte') },
	lastfm: { icon: Radio, load: () => import('./SettingsLastFmApp.svelte') },
	listenbrainz: { icon: AudioLines, load: () => import('./SettingsListenBrainz.svelte') },
	spotify: { icon: SpotifyIcon, load: () => import('./SettingsSpotify.svelte') },
	events: { icon: CalendarClock, load: () => import('./SettingsEvents.svelte') },
	'get-it': { icon: ShoppingBag, load: () => import('./SettingsGetIt.svelte') },
	settings: { icon: Settings2, load: () => import('./SettingsPreferences.svelte') },
	discover: { icon: Compass, load: () => import('./SettingsDiscover.svelte') },
	sidebar: { icon: PanelLeft, load: () => import('./SettingsSidebar.svelte') },
	appearance: { icon: Palette, load: () => import('./SettingsAppearance.svelte') },
	personalization: {
		icon: LayoutDashboard,
		load: () => import('./SettingsPersonalization.svelte')
	},
	health: { icon: HeartPulse, load: () => import('./SettingsHealth.svelte') },
	cache: { icon: Database, load: () => import('./SettingsCache.svelte') },
	musicbrainz: { icon: Globe, load: () => import('./SettingsMusicBrainz.svelte') },
	users: { icon: Users, load: () => import('./SettingsUsers.svelte') },
	backups: { icon: DatabaseBackup, load: () => import('./SettingsBackups.svelte') },
	security: { icon: ShieldCheck, load: () => import('./SettingsSecurity.svelte') },
	'api-keys': { icon: KeyRound, load: () => import('./SettingsApiKeys.svelte') },
	plugins: { icon: Blocks, load: () => import('./SettingsPlugins.svelte') },
	wrapped: { icon: Gift, load: () => import('./SettingsWrapped.svelte') },
	diagnostics: { icon: Activity, load: () => import('./SettingsDiagnostics.svelte') },
	advanced: { icon: Settings, load: () => import('./SettingsAdvanced.svelte') },
	about: { icon: Info, load: () => import('./SettingsAbout.svelte') }
};

/** The page's component, or null when there is no such page or the person may not open it. */
export async function loadSettingsTab(id: string, isAdmin: boolean): Promise<Component | null> {
	if (!isSettingsPage(id) || !canOpenSettingsPage(id, isAdmin)) return null;
	return (await SETTINGS_PAGE_CODE[id].load()).default;
}

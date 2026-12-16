// Each Settings page's one line and the code that draws it, loaded only when
// the page opens. Its label, group and who may open it are in
// `state/settingsPages.ts`; a page missing here does not compile.
import type { Component } from 'svelte';
import { canOpenSettingsPage, isSettingsPage, type SettingsPageId } from '../state/settingsPages';

interface PageCode {
	/** What the page is for, under its title and in the phone's list. */
	line: string;
	load: () => Promise<{ default: Component }>;
}

export const SETTINGS_PAGE_CODE: Record<SettingsPageId, PageCode> = {
	library: {
		line: 'Your folders, and how new files are filed.',
		load: () => import('./SettingsLibrary.svelte')
	},
	metadata: {
		line: 'Where names, covers and lyrics come from.',
		load: () => import('./SettingsMetadata.svelte')
	},
	editions: {
		line: 'Which version of an album to pick, and which types to show.',
		load: () => import('./SettingsEditionsTypes.svelte')
	},
	sources: {
		line: 'What DroppedNeedle downloads from, and in what order.',
		load: () => import('./SettingsSources.svelte')
	},
	quality: {
		line: 'What to accept, and when to look for better.',
		load: () => import('./SettingsQuality.svelte')
	},
	services: {
		line: 'Other servers and accounts DroppedNeedle talks to.',
		load: () => import('./SettingsServices.svelte')
	},
	users: {
		line: 'Accounts, roles and limits.',
		load: () => import('./SettingsUsers.svelte')
	},
	'sign-in': {
		line: 'How people get in, and what they may take out.',
		load: () => import('./SettingsSignIn.svelte')
	},
	apps: {
		line: 'Music apps and API access.',
		load: () => import('./SettingsApps.svelte')
	},
	'home-look': {
		line: 'What everyone sees by default.',
		load: () => import('./SettingsHomeLook.svelte')
	},
	discover: {
		line: 'The sections Discover shows you.',
		load: () => import('./SettingsDiscover.svelte')
	},
	sidebar: {
		line: 'The services in your sidebar.',
		load: () => import('./SettingsSidebar.svelte')
	},
	health: {
		line: 'What is wrong right now.',
		load: () => import('./SettingsHealth.svelte')
	},
	backups: {
		line: 'Copies of the database, settings included.',
		load: () => import('./SettingsBackups.svelte')
	},
	storage: {
		line: 'What is kept on disk, and for how long.',
		load: () => import('./SettingsStorage.svelte')
	},
	network: {
		line: 'For installs behind a proxy or on the internet.',
		load: () => import('./SettingsNetwork.svelte')
	},
	plugins: {
		line: 'Extra sources and webhooks.',
		load: () => import('./SettingsPlugins.svelte')
	},
	about: {
		line: 'Version and release notes.',
		load: () => import('./SettingsAbout.svelte')
	}
};

/** The page's component, or null when there is no such page or the person may not open it. */
export async function loadSettingsTab(id: string, isAdmin: boolean): Promise<Component | null> {
	if (!isSettingsPage(id) || !canOpenSettingsPage(id, isAdmin)) return null;
	return (await SETTINGS_PAGE_CODE[id].load()).default;
}

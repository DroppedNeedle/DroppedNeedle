import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import { expect, it } from 'vitest';

import {
	PROFILE_BLOCKS,
	SETTINGS_BLOCKS,
	isSettingsPage,
	profilePathFor,
	profileTarget,
	settingsTarget
} from './settingsPages';

// A link to a block lands only when exactly one element in either area carries
// the id: missing, the link stops at the top of the page; twice, it lands on
// whichever drew first. A block is marked with `settingsBlock('id')`, or with
// `block="id"` on a component that marks its own root.
const src = fileURLToPath(new URL('../../../..', import.meta.url));
const MARK = /settingsBlock\(\s*'([\w-]+)'|\bblock="([\w-]+)"/g;

function svelteFiles(dir: string): string[] {
	return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
		const path = join(dir, entry.name);
		if (entry.isDirectory()) return svelteFiles(path);
		return entry.name.endsWith('.svelte') ? [path] : [];
	});
}

it('marks every block in the list exactly once, and nothing else', () => {
	const marks = new Map<string, string[]>();
	for (const path of svelteFiles(src)) {
		for (const found of readFileSync(path, 'utf8').matchAll(MARK)) {
			const id = found[1] ?? found[2];
			marks.set(id, [...(marks.get(id) ?? []), relative(src, path)]);
		}
	}
	const twice = [...marks].filter(([, files]) => files.length > 1);
	const blocks = [...Object.keys(SETTINGS_BLOCKS), ...Object.keys(PROFILE_BLOCKS)];
	expect(blocks.filter((id) => !marks.has(id))).toEqual([]);
	expect([...marks.keys()].filter((id) => !blocks.includes(id))).toEqual([]);
	expect(twice).toEqual([]);
});

// Every page id Settings had before its pages were regrouped, as links in
// docs, bookmarks and old releases still name them.
const OLD_TABS = [
	'library',
	'editions',
	'download-client',
	'indexers',
	'lidarr-import',
	'connect-apps',
	'jellyfin',
	'navidrome',
	'plex',
	'youtube',
	'lastfm',
	'listenbrainz',
	'spotify',
	'events',
	'get-it',
	'settings',
	'discover',
	'sidebar',
	'appearance',
	'personalization',
	'health',
	'cache',
	'musicbrainz',
	'users',
	'backups',
	'security',
	'api-keys',
	'plugins',
	'wrapped',
	'diagnostics',
	'advanced',
	'about'
];

it('sends every old tab id to a page, or to the row it was, and lets a row in the address win', () => {
	for (const tab of OLD_TABS) {
		// Discover and Sidebar affect one person: they moved to Profile.
		if (profilePathFor(tab)) continue;
		const target = settingsTarget(tab, '');
		expect(target, tab).not.toBeNull();
		expect(isSettingsPage(target!.page), tab).toBe(true);
		if (target!.block) expect(SETTINGS_BLOCKS[target!.block], tab).toBe(target!.page);
	}
	expect(settingsTarget('jellyfin', '')).toEqual({ page: 'services', block: 'jellyfin' });
	expect(settingsTarget('jellyfin', 'slskd')).toEqual({ page: 'sources', block: 'slskd' });
	expect(settingsTarget('hardware', '')).toEqual({ page: 'hardware' });
	expect(settingsTarget(null, 'sonos')).toEqual({ page: 'hardware', block: 'sonos' });
	expect(settingsTarget('nothing', '')).toBeNull();
	expect(profilePathFor('discover')).toBe('/profile#discover');
	expect(profilePathFor('sidebar')).toBe('/profile#sidebar');
	expect(OLD_TABS.filter((tab) => profilePathFor(tab))).toEqual(['discover', 'sidebar']);
});

// Every section id Profile had while it was one long page of folds, as links
// in docs, bookmarks, other pages and old releases still name them.
const OLD_PROFILE = [
	'account',
	'connect-apps',
	'appearance',
	'sessions',
	'connected-services',
	'media-accounts',
	'navidrome-music-folders',
	'scrobbling',
	'discover',
	'sidebar',
	'spotify',
	'libraries'
];

it('opens a Profile section, or lands on a row, for every old Profile address', () => {
	for (const hash of OLD_PROFILE) {
		const target = profileTarget(hash);
		expect(target, hash).not.toBeNull();
		if (target!.block) expect(PROFILE_BLOCKS[target!.block], hash).toBe(target!.section);
	}
	expect(profileTarget('sessions')).toEqual({ section: 'account', block: 'signed-in' });
	expect(profileTarget('sidebar')).toEqual({ section: 'appearance', block: 'sidebar' });
	// The old Settings redirects land there too.
	expect(profileTarget(profilePathFor('sidebar')!.split('#')[1])?.block).toBe('sidebar');
	expect(profileTarget('')).toBeNull();
	expect(profileTarget('nothing')).toBeNull();
});

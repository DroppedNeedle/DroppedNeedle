import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import { expect, it } from 'vitest';

import { SETTINGS_BLOCKS, isSettingsPage, profilePathFor, settingsTarget } from './settingsPages';

// A link to a block lands only when exactly one element on its page carries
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
	expect(Object.keys(SETTINGS_BLOCKS).filter((id) => !marks.has(id))).toEqual([]);
	expect([...marks.keys()].filter((id) => !Object.hasOwn(SETTINGS_BLOCKS, id))).toEqual([]);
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
	expect(settingsTarget('nothing', '')).toBeNull();
	expect(profilePathFor('discover')).toBe('/profile#discover');
	expect(profilePathFor('sidebar')).toBe('/profile#sidebar');
	expect(OLD_TABS.filter((tab) => profilePathFor(tab))).toEqual(['discover', 'sidebar']);
});

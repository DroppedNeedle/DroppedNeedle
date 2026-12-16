import { describe, expect, it, vi } from 'vitest';

const state = vi.hoisted(() => ({
	libraryLoads: 0,
	userLoads: 0,
	metadataLoads: 0,
	apiKeysLoads: 0
}));

vi.mock('./SettingsLibrary.svelte', () => {
	state.libraryLoads += 1;
	const Component = function () {};
	Component.prototype = {};
	return { default: Component };
});

vi.mock('./SettingsUsers.svelte', () => {
	state.userLoads += 1;
	const Component = function () {};
	Component.prototype = {};
	return { default: Component };
});

vi.mock('./SettingsMetadata.svelte', () => {
	state.metadataLoads += 1;
	const Component = function () {};
	Component.prototype = {};
	return { default: Component };
});

vi.mock('./SettingsApiKeys.svelte', () => {
	state.apiKeysLoads += 1;
	const Component = function () {};
	Component.prototype = {};
	return { default: Component };
});

// The rest of Apps and keys until it is drawn as rows.
vi.mock('./SettingsConnectApps.svelte', () => ({ default: function () {} }));
vi.mock('./SettingsWrapped.svelte', () => ({ default: function () {} }));

import { canOpenSettingsPage } from '../state/settingsPages';
import { loadSettingsTab } from './settingsTabs';

describe('settings tab loader', () => {
	it('loads only the requested tab and never imports an unauthorized admin tab', async () => {
		expect(state.libraryLoads).toBe(0);
		expect(state.userLoads).toBe(0);

		await expect(loadSettingsTab('library', false)).resolves.toBeNull();
		expect(state.libraryLoads).toBe(0);

		await expect(loadSettingsTab('library', true)).resolves.not.toBeNull();
		expect(state.libraryLoads).toBe(1);
		expect(state.userLoads).toBe(0);

		await expect(loadSettingsTab('users', false)).resolves.toBeNull();
		expect(state.userLoads).toBe(0);

		await expect(loadSettingsTab('users', true)).resolves.not.toBeNull();
		expect(state.userLoads).toBe(1);

		await expect(loadSettingsTab('metadata', false)).resolves.toBeNull();
		expect(state.metadataLoads).toBe(0);

		await expect(loadSettingsTab('metadata', true)).resolves.not.toBeNull();
		expect(state.metadataLoads).toBe(1);
	});
});

it('hides Apps and keys for non-admin users and loads it only for admins', async () => {
	expect(canOpenSettingsPage('apps', false)).toBe(false);
	expect(canOpenSettingsPage('apps', true)).toBe(true);

	await expect(loadSettingsTab('apps', false)).resolves.toBeNull();
	expect(state.apiKeysLoads).toBe(0);

	await expect(loadSettingsTab('apps', true)).resolves.not.toBeNull();
	expect(state.apiKeysLoads).toBe(1);
});

it('shows a member only the tabs they can use', async () => {
	expect(canOpenSettingsPage('discover', false)).toBe(true);
	for (const tab of ['library', 'apps', 'sidebar', 'home-look', 'about']) {
		expect(canOpenSettingsPage(tab, false)).toBe(false);
	}
	expect(canOpenSettingsPage('home-look', true)).toBe(true);
	await expect(loadSettingsTab('music-source', true)).resolves.toBeNull();
});

it('has no Home tab: Home is arranged on Home', async () => {
	expect(canOpenSettingsPage('home', false)).toBe(false);
	await expect(loadSettingsTab('home', true)).resolves.toBeNull();
});

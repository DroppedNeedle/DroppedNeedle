import { describe, expect, it, vi } from 'vitest';

const state = vi.hoisted(() => ({
	libraryLoads: 0,
	userLoads: 0,
	musicbrainzLoads: 0,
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

vi.mock('./SettingsMusicBrainz.svelte', () => {
	state.musicbrainzLoads += 1;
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

		await expect(loadSettingsTab('musicbrainz', false)).resolves.toBeNull();
		expect(state.musicbrainzLoads).toBe(0);

		await expect(loadSettingsTab('musicbrainz', true)).resolves.not.toBeNull();
		expect(state.musicbrainzLoads).toBe(1);
	});
});

it('hides MusicBrainz for non-admin route tabs while retaining admin visibility', () => {
	expect(canOpenSettingsPage('musicbrainz', false)).toBe(false);
	expect(canOpenSettingsPage('musicbrainz', true)).toBe(true);
});

it('hides API Keys for non-admin users and loads it only for admins', async () => {
	expect(canOpenSettingsPage('api-keys', false)).toBe(false);
	expect(canOpenSettingsPage('api-keys', true)).toBe(true);

	await expect(loadSettingsTab('api-keys', false)).resolves.toBeNull();
	expect(state.apiKeysLoads).toBe(0);

	await expect(loadSettingsTab('api-keys', true)).resolves.not.toBeNull();
	expect(state.apiKeysLoads).toBe(1);
});

it('shows a member only the tabs they can use', async () => {
	expect(canOpenSettingsPage('discover', false)).toBe(true);
	for (const tab of ['library', 'connect-apps', 'sidebar', 'personalization', 'about']) {
		expect(canOpenSettingsPage(tab, false)).toBe(false);
	}
	expect(canOpenSettingsPage('personalization', true)).toBe(true);
	await expect(loadSettingsTab('music-source', true)).resolves.toBeNull();
});

it('has no Home tab: Home is arranged on Home', async () => {
	expect(canOpenSettingsPage('home', false)).toBe(false);
	await expect(loadSettingsTab('home', true)).resolves.toBeNull();
});

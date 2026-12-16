import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SettingsLibraryCard from './SettingsLibraryCard.svelte';

const OVERLAP = 'Library folder Music overlaps the download folder /downloads.';
const MISSING = 'Library folder Archive does not exist.';

const LOADING = () => new Promise<never>(() => {});

function routes(warnings: string[]): FakeRoutes {
	return {
		'GET /api/v3/settings/library': settings(warnings),
		'GET /api/v3/settings/library/policy-tree': { policy_revision: 'r1', roots: [], warnings: [] },
		'GET /api/v3/settings/library-management': LOADING,
		'GET /api/v3/settings/library-management/activation-health': LOADING
	};
}

function settings(warnings: string[]): RouteData<'GET /api/v3/settings/library'> {
	return {
		library_roots: [],
		staging_path: '',
		naming_script: '',
		acoustid_api_key: '',
		acoustid_user_key: '',
		enabled: true,
		import_write_tags: true,
		import_embed_artwork: false,
		import_external_cover: false,
		import_move_sidecars: true,
		actions_applied: [],
		affected_scope_ids: [],
		policy_revision: 'r1',
		reconciliation_required: false,
		reconciliation_state: 'none',
		warnings
	};
}

describe('the library folders card', () => {
	beforeEach(() => {
		authStore.setUser(
			toAuthUser({
				id: 'admin-1',
				display_name: 'Ada',
				role: 'admin',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'Ada'
			})
		);
	});

	afterEach(() => authStore.clear());

	it('shows each standing warning on its own line', async () => {
		fakeApi(routes([OVERLAP, MISSING]));
		await renderWithQuery(SettingsLibraryCard, {});

		await expect.element(page.getByText(OVERLAP, { exact: true })).toBeVisible();
		await expect.element(page.getByText(MISSING, { exact: true })).toBeVisible();
	});

	it('shows no warning when there are none', async () => {
		fakeApi(routes([]));
		await renderWithQuery(SettingsLibraryCard, {});

		await expect.element(page.getByText('Local library', { exact: true })).toBeVisible();
		await expect.element(page.getByText(OVERLAP)).not.toBeInTheDocument();
		await expect.element(page.getByText(MISSING)).not.toBeInTheDocument();
	});

	it('renders the four granular import toggles with their saved values', async () => {
		fakeApi(routes([]));
		await renderWithQuery(SettingsLibraryCard, {});

		await expect.element(page.getByRole('checkbox', { name: 'Write tags' })).toBeChecked();
		await expect.element(page.getByRole('checkbox', { name: 'Embed cover art' })).not.toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Save a cover image beside tracks' }))
			.not.toBeChecked();
		await expect.element(page.getByRole('checkbox', { name: 'Move sidecar files' })).toBeChecked();
	});

	it('renders both AcoustID key fields and accepts values', async () => {
		fakeApi(routes([]));
		await renderWithQuery(SettingsLibraryCard, {});

		const appKey = page.getByLabelText('AcoustID application key', { exact: true });
		const userKey = page.getByLabelText('AcoustID user key', { exact: true });
		await expect.element(appKey).toBeVisible();
		await expect.element(userKey).toBeVisible();

		await appKey.fill('app-key-123');
		await userKey.fill('user-key-456');
		await expect.element(appKey).toHaveValue('app-key-123');
		await expect.element(userKey).toHaveValue('user-key-456');
	});
});

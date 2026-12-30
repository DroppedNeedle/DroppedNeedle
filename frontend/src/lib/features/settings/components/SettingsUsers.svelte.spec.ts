import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import SettingsUsers from './SettingsUsers.svelte';

// With three rows the page opens none by itself.
async function openAccounts() {
	await page.getByRole('button', { name: 'Accounts', exact: true }).click();
}

const NEW_ACCOUNTS = {
	library_mode: 'own',
	adds_need_approval: false
} as RouteData<'GET /api/v3/settings/new-accounts'>;

const QUOTA = {
	user_id: 'local-1',
	exempt: false,
	quota_override: { request_quota_count: null, request_quota_days: null, storage_quota_gb: null },
	requests_in_window: 0,
	effective_request_quota_count: 0,
	effective_request_quota_days: 7,
	effective_storage_quota_gb: 0,
	storage_bytes: 0
} as RouteData<'GET /api/v3/admin/users/{id}/quota'>;

const USERS = {
	users: [
		{
			id: 'local-1',
			display_name: 'Local Listener',
			role: 'user',
			email: null,
			username: 'local',
			username_display: 'Local',
			avatar_url: null,
			providers: ['local'],
			library_mode: 'whole',
			adds_need_approval: false
		},
		{
			id: 'sso-1',
			display_name: 'SSO Listener',
			role: 'user',
			email: null,
			username: 'sso',
			username_display: 'SSO',
			avatar_url: null,
			providers: ['oidc']
		},
		{
			id: 'local-2',
			display_name: 'Second Listener',
			role: 'user',
			email: null,
			username: 'second',
			username_display: 'Second',
			avatar_url: null,
			providers: ['local']
		}
	],
	total: 3
} as unknown as RouteData<'GET /api/v3/admin/users'>;

const POLICY = {
	default_request_quota_count: 0,
	default_request_quota_days: 7,
	default_storage_quota_gb: 0
} as unknown as RouteData<'GET /api/v3/settings/download-clients/policy'>;

const PROVIDERS: RouteData<'GET /api/v3/auth/providers'> = {
	local: true,
	plex: false,
	jellyfin: false,
	oidc: false,
	oidc_auto_redirect: false,
	min_password_length: 8
};

function serveUsers(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/admin/users': USERS,
		'GET /api/v3/settings/new-accounts': NEW_ACCOUNTS,
		'GET /api/v3/settings/download-clients/policy': POLICY,
		'GET /api/v3/auth/providers': PROVIDERS,
		'GET /api/v3/admin/users/{id}/quota': QUOTA,
		'GET /api/v3/admin/users/{id}/custom-css': {
			has_css: false,
			enabled: false,
			length: 0,
			saved_at: null
		},
		'PUT /api/v3/admin/users/{id}/library': ({ params, body }) =>
			({
				user_id: params.id,
				...(body as object)
			}) as RouteData<'PUT /api/v3/admin/users/{id}/library'>,
		'PUT /api/v3/admin/users/{id}/display-name': ({ params, body }) => {
			const match = USERS.users.find((u) => u.id === params.id) ?? USERS.users[0];
			return {
				...match,
				display_name: (body as { display_name: string }).display_name
			} as RouteData<'PUT /api/v3/admin/users/{id}/display-name'>;
		},
		'POST /api/v3/admin/users/{id}/recovery-code': {
			recovery_code: 'AAAA-BBBB-CCCC-DDDD-EEEE',
			expires_at: 1784307600
		},
		...overrides
	});
}

beforeEach(() => {
	queryClient.clear();
	signInAs('admin', { id: 'admin-1', display_name: 'Admin' });
});

afterEach(() => {
	vi.restoreAllMocks();
});

describe("a person's library", () => {
	it('saves Own and adds need approval for them with the page', async () => {
		const api = serveUsers({
			'PUT /api/v3/admin/users/{id}/library': {
				user_id: 'local-1',
				library_mode: 'own',
				adds_need_approval: true
			}
		});
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await expect.element(page.getByText('Whole library').first()).toBeVisible();
		await page.getByRole('button', { name: 'Library, quota and custom CSS' }).first().click();
		await page.getByRole('radio', { name: 'Own', exact: true }).click();
		await page.getByRole('checkbox', { name: 'Adds need approval' }).click();
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect.poll(() => api.calls('PUT /api/v3/admin/users/{id}/library')).toHaveLength(1);
		expect(api.calls('PUT /api/v3/admin/users/{id}/library')[0]?.params).toEqual({ id: 'local-1' });
		expect(api.calls('PUT /api/v3/admin/users/{id}/library')[0]?.body).toEqual({
			library_mode: 'own',
			adds_need_approval: true
		});
	});
});

describe('SettingsUsers renaming', () => {
	it("saves another account's display name", async () => {
		const api = serveUsers();
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await page.getByLabelText('Rename SSO Listener').click();
		const name = page.getByLabelText('Display name');
		const save = page.getByRole('button', { name: 'Save', exact: true });
		await expect.element(name).toHaveValue('SSO Listener');
		await expect.element(save).toBeDisabled();
		await name.fill('   SSO Listener   ');
		await expect.element(save).toBeDisabled();
		await name.fill('Sam');
		await expect.element(save).toBeEnabled();
		await save.click();

		await expect.poll(() => api.calls('PUT /api/v3/admin/users/{id}/display-name')).toHaveLength(1);
		expect(api.calls('PUT /api/v3/admin/users/{id}/display-name')[0]?.params).toEqual({
			id: 'sso-1'
		});
		expect(api.calls('PUT /api/v3/admin/users/{id}/display-name')[0]?.body).toEqual({
			display_name: 'Sam'
		});
	});

	it('shows a save error inline on the field and clears it when edited', async () => {
		const toast = vi.spyOn(toastStore, 'show');
		serveUsers({
			'PUT /api/v3/admin/users/{id}/display-name': apiError(
				400,
				'INVALID_NAME',
				'Display name is invalid'
			)
		});
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await page.getByLabelText('Rename SSO Listener').click();
		const name = page.getByLabelText('Display name');
		await name.fill('Bad Name');
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		const alert = page.getByRole('alert');
		await expect.element(alert).toHaveTextContent('Display name is invalid');
		expect(toast).not.toHaveBeenCalled();

		await name.fill('Sam');
		await expect.element(alert).not.toBeInTheDocument();
	});

	it('refreshes the share list, which lists people by their chosen names', async () => {
		serveUsers();
		const setUser = vi.spyOn(authStore, 'setUser');
		const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
		await renderWithQuery(SettingsUsers, {}, { client: queryClient });
		await openAccounts();
		await page.getByLabelText('Rename SSO Listener').click();
		await page.getByLabelText('Display name').fill('Sam');
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect
			.poll(() =>
				invalidate.mock.calls.some(([filters]) => filters?.queryKey?.includes('playlists'))
			)
			.toBe(true);
		expect(setUser).not.toHaveBeenCalled();
	});

	it('updates the signed-in name when an admin renames themselves', async () => {
		const self = {
			id: 'admin-1',
			display_name: 'Admin',
			role: 'admin',
			email: null,
			username: 'admin',
			username_display: 'Admin',
			avatar_url: null,
			providers: ['local']
		};
		serveUsers({
			'GET /api/v3/admin/users': {
				users: [self],
				total: 1
			} as unknown as RouteData<'GET /api/v3/admin/users'>,
			'PUT /api/v3/admin/users/{id}/display-name': {
				...self,
				display_name: 'Boss'
			} as unknown as RouteData<'PUT /api/v3/admin/users/{id}/display-name'>
		});
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await page.getByLabelText('Rename Admin').click();
		await page.getByLabelText('Display name').fill('Boss');
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect.poll(() => authStore.user?.display_name).toBe('Boss');
		expect(authStore.user?.id).toBe('admin-1');
	});
});

describe('SettingsUsers password recovery', () => {
	it('creates and displays a one-time code for a local account', async () => {
		const api = serveUsers();
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await expect.element(page.getByText('Local Listener')).toBeVisible();

		await page.getByLabelText('Create recovery code for Local Listener').click();
		await expect.element(page.getByRole('heading', { name: 'Create recovery code' })).toBeVisible();
		await page.getByRole('button', { name: 'Create code' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/admin/users/{id}/recovery-code'))
			.toHaveLength(1);
		expect(api.calls('POST /api/v3/admin/users/{id}/recovery-code')[0]?.params).toEqual({
			id: 'local-1'
		});
		await expect.element(page.getByText('AAAA-BBBB-CCCC-DDDD-EEEE')).toBeVisible();
		await expect.element(page.getByText(/will not be shown again/)).toBeVisible();
		await page.getByRole('button', { name: 'Done' }).click();
		await expect.element(page.getByText('AAAA-BBBB-CCCC-DDDD-EEEE')).not.toBeInTheDocument();
	});

	it('disables DroppedNeedle recovery for an SSO-only account', async () => {
		serveUsers();
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await expect.element(page.getByText('SSO Listener')).toBeVisible();
		await expect
			.element(page.getByLabelText('Create recovery code for SSO Listener'))
			.toBeDisabled();
	});

	it('does not show a stale code after the dialog moves to another user', async () => {
		let resolveFirst!: (value: RouteData<'POST /api/v3/admin/users/{id}/recovery-code'>) => void;
		let callCount = 0;
		serveUsers({
			'POST /api/v3/admin/users/{id}/recovery-code': () => {
				callCount += 1;
				if (callCount === 1) {
					return new Promise((resolve) => {
						resolveFirst = resolve;
					});
				}
				return {
					recovery_code: '2222-2222-2222-2222-2222',
					expires_at: 1784307600
				};
			}
		});

		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await expect.element(page.getByText('Local Listener')).toBeVisible();
		await page.getByLabelText('Create recovery code for Local Listener').click();
		await page.getByRole('button', { name: 'Create code' }).click();
		(page.getByRole('dialog').element() as HTMLDialogElement).close();

		await page.getByLabelText('Create recovery code for Second Listener').click();
		await page.getByRole('button', { name: 'Create code' }).click();
		await expect.element(page.getByText('2222-2222-2222-2222-2222')).toBeVisible();

		resolveFirst({
			recovery_code: '1111-1111-1111-1111-1111',
			expires_at: 1784307600
		});
		await new Promise((resolve) => setTimeout(resolve, 0));
		await expect.element(page.getByText('1111-1111-1111-1111-1111')).not.toBeInTheDocument();
		await expect.element(page.getByText('2222-2222-2222-2222-2222')).toBeVisible();
	});
});

describe('SettingsUsers pagination and error recovery', () => {
	it('clamps an out-of-range ?page= query param back to page 1 and retries after a refresh error', async () => {
		const originalUrl = window.location.href;
		window.history.replaceState(window.history.state, '', '?page=99');
		let failNext = false;
		try {
			serveUsers({
				'GET /api/v3/admin/users': () => {
					if (failNext) return apiError(500, 'INTERNAL', 'boom');
					return USERS;
				}
			});

			await renderWithQuery(SettingsUsers, {}, { client: queryClient });
			await openAccounts();

			await expect.element(page.getByText('Local Listener')).toBeVisible();
			await expect.poll(() => new URL(window.location.href).searchParams.get('page')).toBeNull();

			failNext = true;
			await page.getByRole('button', { name: 'Refresh', exact: true }).click();
			await expect.element(page.getByText("Couldn't refresh the user list.")).toBeVisible();

			failNext = false;
			await page.getByRole('button', { name: 'Retry', exact: true }).click();
			await expect
				.element(page.getByText("Couldn't refresh the user list."))
				.not.toBeInTheDocument();
		} finally {
			window.history.replaceState(window.history.state, '', originalUrl);
		}
	});
});

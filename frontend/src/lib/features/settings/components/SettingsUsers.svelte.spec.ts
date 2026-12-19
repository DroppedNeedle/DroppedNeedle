import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { renderWithQuery } from '$lib/test/render';

const h = vi.hoisted(() => ({
	get: vi.fn(),
	put: vi.fn(),
	setUser: vi.fn(),
	recoveryMutate: vi.fn(),
	recoveryReset: vi.fn(),
	toast: vi.fn()
}));

vi.mock('$lib/api/client', () => ({
	api: {
		v3: {
			GET: (...args: unknown[]) => h.get(...args),
			POST: vi.fn(),
			PUT: (...args: unknown[]) => h.put(...args),
			DELETE: vi.fn()
		}
	}
}));

vi.mock('$lib/features/auth/queries/AuthMutations.svelte', () => ({
	createPasswordRecoveryCodeMutation: () => ({
		mutateAsync: h.recoveryMutate,
		reset: h.recoveryReset,
		isPending: false
	})
}));

vi.mock('$lib/features/settings/queries/ImportCandidatesQuery.svelte', () => ({
	getImportCandidatesQuery: () => ({ data: { users: [] }, isLoading: false, isError: false })
}));

vi.mock('$lib/features/settings/queries/UserImportMutations.svelte', () => ({
	createImportUsersMutation: () => ({ mutateAsync: vi.fn(), isPending: false })
}));

vi.mock('$lib/features/downloads/queries/DownloadClientsQueries.svelte', () => ({
	getDownloadPolicyQuery: () => ({
		data: {
			default_request_quota_count: 0,
			default_request_quota_days: 7,
			default_storage_quota_gb: 0
		}
	}),
	createSaveDownloadPolicyMutation: () => ({ mutateAsync: vi.fn(), isPending: false })
}));

vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: {
		user: { id: 'admin-1' },
		setUser: (...args: unknown[]) => h.setUser(...args)
	}
}));

vi.mock('$lib/stores/toast', () => ({
	toastStore: { show: (...args: unknown[]) => h.toast(...args) }
}));

import { queryClient } from '$lib/queries/QueryClient';
import SettingsUsers from './SettingsUsers.svelte';

// With three rows the page opens none by itself.
async function openAccounts() {
	await page.getByRole('button', { name: 'Accounts', exact: true }).click();
}

const NEW_ACCOUNTS = { library_mode: 'own', adds_need_approval: false };

const QUOTA = {
	user_id: 'local-1',
	exempt: false,
	quota_override: { request_quota_count: null, request_quota_days: null, storage_quota_gb: null },
	requests_in_window: 0,
	effective_request_quota_count: 0,
	effective_request_quota_days: 7,
	effective_storage_quota_gb: 0,
	storage_bytes: 0
};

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
};

beforeEach(() => {
	h.get.mockReset();
	h.get.mockImplementation(async (url: unknown) =>
		String(url).includes('/new-accounts')
			? NEW_ACCOUNTS
			: String(url).includes('/quota')
				? QUOTA
				: USERS
	);
	h.put.mockReset();
	h.put.mockResolvedValue({});
	h.setUser.mockReset();
	h.recoveryMutate.mockReset();
	h.recoveryMutate.mockResolvedValue({
		recovery_code: 'AAAA-BBBB-CCCC-DDDD-EEEE',
		expires_at: 1784307600
	});
	h.recoveryReset.mockReset();
	h.toast.mockClear();
});

describe("a person's library", () => {
	it('saves Own and adds need approval for them with the page', async () => {
		h.put.mockResolvedValue({
			user_id: 'local-1',
			library_mode: 'own',
			adds_need_approval: true
		});
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await expect.element(page.getByText('Whole library').first()).toBeVisible();
		await page.getByRole('button', { name: 'Library, quota and custom CSS' }).first().click();
		await page.getByRole('radio', { name: 'Own', exact: true }).click();
		await page.getByRole('checkbox', { name: 'Adds need approval' }).click();
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect.poll(() => h.put.mock.calls.length).toBe(1);
		expect(String(h.put.mock.calls[0]?.[0])).toContain('/api/v3/admin/users/local-1/library');
		expect(h.put.mock.calls[0]?.[1]).toEqual({ library_mode: 'own', adds_need_approval: true });
	});
});

describe('SettingsUsers renaming', () => {
	it("saves another account's display name", async () => {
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

		await expect.poll(() => h.put.mock.calls.length).toBe(1);
		expect(h.put.mock.calls[0]?.[1]).toEqual({ display_name: 'Sam' });
		expect(String(h.put.mock.calls[0]?.[0])).toContain('/api/v3/admin/users/sso-1/display-name');
	});

	it('shows a save error inline on the field and clears it when edited', async () => {
		h.put.mockRejectedValueOnce(new Error('Display name is invalid'));
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await page.getByLabelText('Rename SSO Listener').click();
		const name = page.getByLabelText('Display name');
		await name.fill('Bad Name');
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		const alert = page.getByRole('alert');
		await expect.element(alert).toHaveTextContent('Display name is invalid');
		expect(h.toast).not.toHaveBeenCalled();

		await name.fill('Sam');
		await expect.element(alert).not.toBeInTheDocument();
	});

	it('refreshes the share list, which lists people by their chosen names', async () => {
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
		expect(h.setUser).not.toHaveBeenCalled();
		invalidate.mockRestore();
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
		h.get.mockResolvedValue({ users: [self], total: 1 });
		h.put.mockResolvedValue({ ...self, display_name: 'Boss' });
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await page.getByLabelText('Rename Admin').click();
		await page.getByLabelText('Display name').fill('Boss');
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect.poll(() => h.setUser.mock.calls.length).toBe(1);
		expect(h.setUser.mock.calls[0]?.[0]).toMatchObject({ id: 'admin-1', display_name: 'Boss' });
	});
});

describe('SettingsUsers password recovery', () => {
	it('creates and displays a one-time code for a local account', async () => {
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await expect.element(page.getByText('Local Listener')).toBeVisible();

		await page.getByLabelText('Create recovery code for Local Listener').click();
		await expect.element(page.getByRole('heading', { name: 'Create recovery code' })).toBeVisible();
		await page.getByRole('button', { name: 'Create code' }).click();

		expect(h.recoveryMutate).toHaveBeenCalledWith('local-1');
		await expect.element(page.getByText('AAAA-BBBB-CCCC-DDDD-EEEE')).toBeVisible();
		await expect.element(page.getByText(/will not be shown again/)).toBeVisible();
		await page.getByRole('button', { name: 'Done' }).click();
		expect(h.recoveryReset).toHaveBeenCalled();
	});

	it('disables DroppedNeedle recovery for an SSO-only account', async () => {
		await renderWithQuery(SettingsUsers, {});
		await openAccounts();
		await expect.element(page.getByText('SSO Listener')).toBeVisible();
		await expect
			.element(page.getByLabelText('Create recovery code for SSO Listener'))
			.toBeDisabled();
	});

	it('does not show a stale code after the dialog moves to another user', async () => {
		let resolveFirst: (value: { recovery_code: string; expires_at: number }) => void;
		h.recoveryMutate
			.mockImplementationOnce(
				() =>
					new Promise((resolve) => {
						resolveFirst = resolve;
					})
			)
			.mockResolvedValueOnce({
				recovery_code: '2222-2222-2222-2222-2222',
				expires_at: 1784307600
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

		resolveFirst!({
			recovery_code: '1111-1111-1111-1111-1111',
			expires_at: 1784307600
		});
		await new Promise((resolve) => setTimeout(resolve, 0));
		await expect.element(page.getByText('1111-1111-1111-1111-1111')).not.toBeInTheDocument();
		await expect.element(page.getByText('2222-2222-2222-2222-2222')).toBeVisible();
	});
});

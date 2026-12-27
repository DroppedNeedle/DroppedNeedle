import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { queryClient } from '$lib/queries/QueryClient';
import { NotificationQueryKeyFactory } from '$lib/queries/featureKeys';
import { renderWithQuery } from '$lib/test/render';
import type {
	AdminTargetView,
	NotificationSettings
} from '$lib/features/notifications/queries/notifications.svelte';
import AdminNotificationTargetsCard from './AdminNotificationTargetsCard.svelte';
import SettingsNotifications from './SettingsNotifications.svelte';

vi.mock('$lib/stores/authStore.svelte', () => ({
	LAST_USER_ID_KEY: 'test:last-user',
	authStore: { user: { id: 'admin-1', providers: [] }, isAuthenticated: true, isAdmin: true }
}));

afterEach(() => {
	vi.restoreAllMocks();
	queryClient.clear();
});

describe('SettingsNotifications', () => {
	it('warns when ntfy_server host changes, probes the server, and saves settings', async () => {
		let stored: NotificationSettings = {
			enabled: true,
			ntfy_server: 'https://ntfy.old.example',
			ntfy_allow_lan: false,
			ntfy_token: '********'
		};

		let probeCalls = 0;
		const api = fakeApi({
			'GET /api/v3/settings/notifications': () => stored,
			'POST /api/v3/settings/notifications/test': () => {
				probeCalls += 1;
				if (probeCalls === 2) {
					return apiError(429, 'RATE_LIMITED', 'Too many requests');
				}
				return {
					ok: true,
					error_code: null,
					message: 'Test notification sent.'
				};
			},
			'PUT /api/v3/settings/notifications': (req) => {
				const body = req.body as NotificationSettings;
				stored = { ...body, ntfy_token: '' };
				return { settings: stored, paused_user_ntfy_count: 2 };
			}
		});

		// Seed Profile notifications query to verify saving Settings invalidates it.
		queryClient.setQueryData(NotificationQueryKeyFactory.mine('admin-1'), { available: true });
		expect(
			queryClient.getQueryState(NotificationQueryKeyFactory.mine('admin-1'))?.isInvalidated
		).toBe(false);

		await renderWithQuery(SettingsNotifications, {}, { client: queryClient });

		const serverInput = page.getByLabelText('ntfy server');
		await expect.element(serverInput).toHaveValue('https://ntfy.old.example');
		await serverInput.fill('https://ntfy.new.example');

		// 1px amber warning note appears before saving.
		await expect
			.element(
				page.getByText(
					/Changing the ntfy server requires clearing or re-entering any saved access token/
				)
			)
			.toBeVisible();

		await page.getByRole('button', { name: 'Test ntfy server' }).click();
		await expect.poll(() => api.calls('POST /api/v3/settings/notifications/test').length).toBe(1);
		await expect.element(page.getByText('Test notification sent.')).toBeVisible();

		// 429 on probe maps to plain wait copy.
		await page.getByRole('button', { name: 'Test ntfy server' }).click();
		await expect
			.element(page.getByText('Wait a few seconds before sending another test.'))
			.toBeVisible();

		await page.getByRole('button', { name: 'Save' }).click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/notifications').length).toBe(1);
		await expect
			.poll(
				() => queryClient.getQueryState(NotificationQueryKeyFactory.mine('admin-1'))?.isInvalidated
			)
			.toBe(true);
	});

	it('keeps the ntfy access token field visible when clearing ntfy_server while a token is saved', async () => {
		let stored: NotificationSettings = {
			enabled: true,
			ntfy_server: 'https://ntfy.example.com',
			ntfy_allow_lan: false,
			ntfy_token: '********'
		};

		const api = fakeApi({
			'GET /api/v3/settings/notifications': () => stored,
			'PUT /api/v3/settings/notifications': (req) => {
				stored = req.body as NotificationSettings;
				return { settings: stored, paused_user_ntfy_count: 0 };
			}
		});

		await renderWithQuery(SettingsNotifications, {}, { client: queryClient });

		const serverInput = page.getByLabelText('ntfy server');
		await serverInput.fill('');

		// Token field remains mounted so the admin can clear the masked token before saving.
		const tokenInput = page.getByLabelText('ntfy access token', { exact: true });
		await expect.element(tokenInput).toBeVisible();
		await expect.element(page.getByLabelText('Allow private / LAN server')).not.toBeInTheDocument();

		await tokenInput.fill('');
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/notifications').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/notifications')[0]?.body).toMatchObject({
			ntfy_server: '',
			ntfy_token: ''
		});
	});
});

describe('AdminNotificationTargetsCard', () => {
	it('creates, tests, and removes an admin webhook target inline', async () => {
		let targets: AdminTargetView[] = [];
		const api = fakeApi({
			'GET /api/v3/settings/notifications': {
				enabled: true,
				ntfy_server: 'https://ntfy.example.com',
				ntfy_allow_lan: false,
				ntfy_token: ''
			},
			'GET /api/v3/admin/notifications': () => ({ targets, max_targets: 10 }),
			'POST /api/v3/admin/notifications': (req) => {
				const body = req.body as {
					name: string;
					kind: 'ntfy' | 'discord' | 'webhook';
					allow_lan: boolean;
					enabled: boolean;
					events: AdminTargetView['events'];
				};
				const created: AdminTargetView = {
					id: 't-1',
					name: body.name,
					kind: body.kind,
					ntfy_topic: null,
					url_display: 'hooks.example.com',
					has_secret: true,
					allow_lan: body.allow_lan,
					enabled: body.enabled,
					events: body.events,
					last_sent_at: null,
					last_error_code: null,
					last_error_at: null,
					consecutive_failures: 0
				};
				targets = [created];
				return created;
			},
			'POST /api/v3/admin/notifications/test/{id}': {
				ok: true,
				error_code: null,
				message: 'Test notification sent.'
			},
			'DELETE /api/v3/admin/notifications/{id}': () => {
				targets = [];
				return undefined;
			}
		});

		await renderWithQuery(AdminNotificationTargetsCard, {}, { client: queryClient });
		await expect.element(page.getByText(/No admin targets yet/)).toBeVisible();

		await page.getByRole('button', { name: 'Add target' }).click();
		await page.getByLabelText('Name').fill('Ops Hook');
		await page.getByLabelText('Channel').selectOptions('webhook');
		await page.getByLabelText('Webhook URL', { exact: true }).fill('https://hooks.example.com/dn');
		await page.getByLabelText('Signing secret (optional)', { exact: true }).fill('top-secret');
		await page.getByRole('button', { name: 'Save target' }).click();

		await expect.poll(() => api.calls('POST /api/v3/admin/notifications').length).toBe(1);
		await expect.element(page.getByText('Ops Hook')).toBeVisible();

		await page.getByRole('button', { name: 'Test Ops Hook' }).click();
		await expect.element(page.getByText('Test notification sent.')).toBeVisible();

		await page.getByRole('button', { name: 'Edit Ops Hook' }).click();
		await page.getByRole('button', { name: 'Remove' }).click();
		await page.getByRole('button', { name: 'Remove target' }).click();

		await expect.poll(() => api.calls('DELETE /api/v3/admin/notifications/{id}').length).toBe(1);
		await expect.element(page.getByText(/No admin targets yet/)).toBeVisible();
	});
});

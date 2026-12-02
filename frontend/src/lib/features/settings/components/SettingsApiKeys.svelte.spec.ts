import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import SettingsApiKeys from './SettingsApiKeys.svelte';

type KeyList = RouteData<'GET /api/v3/admin/api-keys'>;
type KeySummary = KeyList['keys'][number];

function signIn() {
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'harvey',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'harvey',
			username_display: 'harvey'
		})
	);
}

function makeKey(overrides: Partial<KeySummary> = {}): KeySummary {
	return {
		id: 'key-1',
		name: 'Homepage dashboard',
		key_prefix: 'dnk_9kP2xM7q',
		scope: 'stats_health',
		user_id: 'admin-1',
		created_by: 'harvey',
		created_at: 1_770_000_000,
		expires_at: null,
		last_used_at: null,
		expired: false,
		...overrides
	};
}

beforeEach(() => {
	queryClient.clear();
	signIn();
});

describe('SettingsApiKeys', () => {
	it('renders the empty state when no keys exist', async () => {
		fakeApi({
			'GET /api/v3/admin/api-keys': { keys: [] }
		});
		await renderWithQuery(SettingsApiKeys, {}, { client: queryClient });

		await expect.element(page.getByText('No API keys yet')).toBeVisible();
	});

	it('lists keys with scope chips, expired badge, and revokes after confirmation', async () => {
		let keys: KeySummary[] = [
			makeKey({
				id: 'key-1',
				name: 'Homepage dashboard',
				scope: 'stats_health',
				expires_at: null,
				expired: false
			}),
			makeKey({
				id: 'key-2',
				name: 'Old CLI key',
				key_prefix: 'dnk_7nH3cQ5z',
				scope: 'full_access',
				expires_at: 1_700_000_000,
				expired: true
			})
		];

		const api = fakeApi({
			'GET /api/v3/admin/api-keys': () => ({ keys }),
			'DELETE /api/v3/admin/api-keys/{id}': (request) => {
				keys = keys.filter((k) => k.id !== request.params.id);
				return undefined;
			}
		});

		await renderWithQuery(SettingsApiKeys, {}, { client: queryClient });

		await expect.element(page.getByText('Homepage dashboard')).toBeVisible();
		await expect.element(page.getByText('Old CLI key')).toBeVisible();
		await expect.element(page.getByText('Stats & health')).toBeVisible();
		await expect.element(page.getByText('Full access')).toBeVisible();
		await expect.element(page.getByText('Expired')).toBeVisible();

		await page.getByRole('button', { name: 'Revoke' }).nth(1).click();
		await expect.element(page.getByRole('heading', { name: 'Revoke API key' })).toBeVisible();
		await page.getByRole('button', { name: 'Revoke' }).last().click();

		await expect.poll(() => api.calls('DELETE /api/v3/admin/api-keys/{id}').length).toBe(1);
		expect(api.calls('DELETE /api/v3/admin/api-keys/{id}')[0]?.params.id).toBe('key-2');
		await expect.element(page.getByText('Old CLI key')).not.toBeInTheDocument();
	});

	it('creates a key, shows the token once with copy, and clears it on close', async () => {
		const rawToken = 'dnk_9kP2xM7qW3vB8nR5tY1uC6fJ4hD0sA2eG9wK3mN8pQ';
		let keys: KeySummary[] = [];

		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			value: { writeText },
			configurable: true
		});

		const api = fakeApi({
			'GET /api/v3/admin/api-keys': () => ({ keys }),
			'POST /api/v3/admin/api-keys': (request) => {
				const body = request.body as {
					name: string;
					scope: KeySummary['scope'];
					expiry: string;
				};
				const created = makeKey({
					id: 'key-new',
					name: body.name,
					scope: body.scope,
					key_prefix: rawToken.slice(0, 12)
				});
				keys = [created, ...keys];
				return { key: created, token: rawToken };
			}
		});

		await renderWithQuery(SettingsApiKeys, {}, { client: queryClient });

		await page.getByRole('button', { name: 'New key' }).click();
		await page.getByLabelText('Key name').fill('Grafana monitor');
		await page.getByLabelText('Read-only').click();
		await page.getByLabelText('90 days').click();
		await page.getByRole('button', { name: 'Create key' }).click();

		await expect.poll(() => api.calls('POST /api/v3/admin/api-keys').length).toBe(1);
		expect(api.calls('POST /api/v3/admin/api-keys')[0]?.body).toEqual({
			name: 'Grafana monitor',
			scope: 'read_only',
			expiry: 'days90'
		});

		await expect.element(page.getByText(rawToken)).toBeVisible();
		await expect
			.element(page.getByText('Copy this key now. It is stored hashed and cannot be shown again.'))
			.toBeVisible();

		await page.getByRole('button', { name: 'Copy', exact: true }).click();
		expect(writeText).toHaveBeenCalledWith(rawToken);
		await expect.element(page.getByRole('button', { name: 'Copied' })).toBeVisible();

		await page.getByRole('button', { name: 'Done' }).click();
		await expect.element(page.getByText(rawToken)).not.toBeInTheDocument();
		await expect.element(page.getByText('Grafana monitor')).toBeVisible();
	});
});

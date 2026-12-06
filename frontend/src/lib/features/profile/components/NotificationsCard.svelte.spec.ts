import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { SECRET_MASK } from '$lib/ui/secretMask';
import type { NotificationTargets } from '$lib/features/profile/queries/notifications.svelte';

import NotificationsCard from './NotificationsCard.svelte';

const READ = 'GET /api/v3/me/notifications';
const SAVE = 'PUT /api/v3/me/notifications';
const TEST = 'POST /api/v3/me/notifications/test';

const stored: NotificationTargets = {
	available: true,
	ntfy_server: 'https://ntfy.sh',
	ntfy_topic: '',
	discord_webhook: SECRET_MASK,
	on_request_ready: true,
	on_request_failed: true
};

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Someone',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'someone',
			username_display: 'Someone'
		})
	);
});

describe('NotificationsCard', () => {
	it('saves a topic and the choices, keeps the webhook, and says what a test reached', async () => {
		const api = fakeApi({
			[READ]: stored,
			[SAVE]: ({ body }) => body as NotificationTargets,
			[TEST]: { ntfy: 'sent', discord: 'refused' }
		});
		await renderWithQuery(NotificationsCard, {});

		await expect
			.element(page.getByText(/Subscribe to this topic on https:\/\/ntfy\.sh/))
			.toBeVisible();
		await page.getByRole('textbox', { name: 'ntfy topic' }).fill('my-topic');
		await page.getByRole('checkbox', { name: 'When a request fails' }).click();
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({
			...stored,
			ntfy_topic: 'my-topic',
			on_request_failed: false
		});

		await page.getByRole('button', { name: 'Send a test' }).click();
		await expect.element(page.getByText('ntfy: sent. Discord: refused.')).toBeVisible();
	});

	it('says when the server has notifications switched off', async () => {
		fakeApi({ [READ]: { ...stored, available: false } });
		await renderWithQuery(NotificationsCard, {});
		await expect
			.element(page.getByText(/Notifications are switched off on this server/))
			.toBeVisible();
	});
});

import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { queryClient } from '$lib/queries/QueryClient';
import { renderWithQuery } from '$lib/test/render';
import type { UserNotificationsView } from '$lib/features/notifications/queries/notifications.svelte';
import NotificationsRowHarness from './NotificationsRowHarness.svelte';

vi.mock('$lib/stores/authStore.svelte', () => ({
	LAST_USER_ID_KEY: 'test:last-user',
	authStore: { user: { id: 'u1', providers: [] }, isAuthenticated: true, isAdmin: false }
}));

function view(overrides: Partial<UserNotificationsView> = {}): UserNotificationsView {
	return {
		available: true,
		ntfy_server_configured: true,
		ntfy_server_host: 'ntfy.example.com',
		ntfy: {
			kind: 'ntfy',
			configured: false,
			enabled: false,
			ntfy_topic: null,
			url_display: null,
			last_sent_at: null,
			last_error_code: null,
			last_error_at: null,
			consecutive_failures: 0
		},
		discord: {
			kind: 'discord',
			configured: false,
			enabled: false,
			ntfy_topic: null,
			url_display: null,
			last_sent_at: null,
			last_error_code: null,
			last_error_at: null,
			consecutive_failures: 0
		},
		events: {
			request_ready: true,
			request_failed: true,
			request_decided: true,
			wanted_arrived: true,
			follow_release_queued: false,
			follow_release_out: false
		},
		has_targets: false,
		...overrides
	};
}

afterEach(() => {
	vi.restoreAllMocks();
	queryClient.clear();
});

describe('NotificationsRow on Profile', () => {
	it('shows Off on this server and hides event switches until a target is added', async () => {
		fakeApi({
			'GET /api/v3/me/notifications': view({ available: false, has_targets: false })
		});
		await renderWithQuery(NotificationsRowHarness, {}, { client: queryClient });

		await expect.element(page.getByText('Off on this server', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Notifications' }).click();
		await expect.element(page.getByText('Add ntfy or Discord above first.')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Send test' })).toBeDisabled();
		await expect.element(page.getByLabelText('Request ready')).not.toBeInTheDocument();
	});

	it('surfaces paused server_changed health, re-enables ntfy, toggles an event, and runs test', async () => {
		let state = view({
			has_targets: true,
			ntfy: {
				kind: 'ntfy',
				configured: true,
				enabled: false,
				ntfy_topic: 'alice-alerts',
				url_display: null,
				last_sent_at: null,
				last_error_code: 'server_changed',
				last_error_at: Math.floor(Date.now() / 1000) - 60,
				consecutive_failures: 0
			}
		});

		const api = fakeApi({
			'GET /api/v3/me/notifications': () => state,
			'POST /api/v3/me/notifications/targets/{kind}/re-enable': () => {
				state = {
					...state,
					ntfy: { ...state.ntfy, enabled: true, last_error_code: null, last_error_at: null }
				};
				return state;
			},
			'PATCH /api/v3/me/notifications/events': (req) => {
				state = { ...state, events: req.body as UserNotificationsView['events'] };
				return state;
			},
			'POST /api/v3/me/notifications/test': {
				ntfy: { ok: true, error_code: null, message: 'Test notification sent.' },
				discord: null
			}
		});

		await renderWithQuery(NotificationsRowHarness, {}, { client: queryClient });

		// Folded row shows warning chip before expanding.
		await expect.element(page.getByText('Needs you', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Notifications' }).click();

		await expect
			.element(page.getByText('Paused because the admin changed the ntfy server.'))
			.toBeVisible();
		await page.getByRole('button', { name: 'Re-enable' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/me/notifications/targets/{kind}/re-enable').length)
			.toBe(1);
		await expect.element(page.getByText('On', { exact: true }).first()).toBeVisible();

		// Toggle an instant-save event switch, then verify an error reverts the switch visually.
		await page.getByLabelText('Followed artist release queued').click();
		await expect.poll(() => api.calls('PATCH /api/v3/me/notifications/events').length).toBe(1);
		expect(
			(api.calls('PATCH /api/v3/me/notifications/events')[0]?.body as Record<string, boolean>)
				.follow_release_queued
		).toBe(true);
		await expect.element(page.getByLabelText('Followed artist release queued')).toBeChecked();

		// Send live test and see channel result.
		await page.getByRole('button', { name: 'Send test' }).click();
		await expect.element(page.getByText('ntfy: Test notification sent.')).toBeVisible();
	});

	it('reverts an event switch on error, guards unsaved edits on fold, maps 429, and lets paused ntfy be removed when server is cleared', async () => {
		let state = view({
			has_targets: true,
			ntfy_server_configured: false,
			ntfy_server_host: null,
			ntfy: {
				kind: 'ntfy',
				configured: true,
				enabled: false,
				ntfy_topic: 'alice-old',
				url_display: null,
				last_sent_at: null,
				last_error_code: 'server_changed',
				last_error_at: Math.floor(Date.now() / 1000) - 60,
				consecutive_failures: 0
			}
		});

		const api = fakeApi({
			'GET /api/v3/me/notifications': () => state,
			'PATCH /api/v3/me/notifications/events': apiError(500, 'INTERNAL_ERROR', 'boom'),
			'POST /api/v3/me/notifications/test': apiError(429, 'RATE_LIMITED', 'Too many requests'),
			'PUT /api/v3/me/notifications/targets/{kind}': () => {
				state = {
					...state,
					has_targets: false,
					ntfy: {
						...state.ntfy,
						configured: false,
						enabled: false,
						ntfy_topic: null,
						last_error_code: null,
						last_error_at: null
					}
				};
				return state;
			}
		});

		await renderWithQuery(NotificationsRowHarness, {}, { client: queryClient });
		await page.getByRole('button', { name: 'Notifications' }).click();

		// Paused ntfy remains visible and removable even when admin cleared ntfy_server, with no Re-enable button.
		await expect.element(page.getByText('Saved topic: alice-old')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Re-enable' })).not.toBeInTheDocument();

		// Event toggle failure reverts the switch visually back to unchecked.
		const followSwitch = page.getByLabelText('Followed artist release queued');
		await expect.element(followSwitch).not.toBeChecked();
		await followSwitch.click();
		await expect.poll(() => api.calls('PATCH /api/v3/me/notifications/events').length).toBe(1);
		await expect.element(followSwitch).not.toBeChecked();

		// 429 test error maps to plain wait copy.
		await page.getByRole('button', { name: 'Send test' }).click();
		await expect
			.element(page.getByText('Wait a few seconds before sending another test.'))
			.toBeVisible();

		// Typing into Discord registers unsaved state and shows the Unsaved chip when folded.
		await page
			.getByLabelText('Discord webhook URL', { exact: true })
			.fill('https://discord.com/api/webhooks/123456789012345678/token');
		await page.getByRole('button', { name: 'Notifications' }).click();
		await expect.element(page.getByText('Unsaved', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Notifications' }).click();

		// Remove clears the leftover paused ntfy topic.
		await page.getByRole('button', { name: 'Remove' }).click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/notifications/targets/{kind}').length)
			.toBe(1);
		await expect.element(page.getByText('Saved topic: alice-old')).not.toBeInTheDocument();
	});

	it('attaches server field validation errors inline when saving an invalid topic', async () => {
		fakeApi({
			'GET /api/v3/me/notifications': view(),
			'PUT /api/v3/me/notifications/targets/{kind}': apiError(
				400,
				'INVALID_INPUT',
				'Topics may only use letters, digits, hyphens, and underscores.',
				{
					field: 'ntfy_topic',
					reason: 'Topics may only use letters, digits, hyphens, and underscores.'
				}
			)
		});

		await renderWithQuery(NotificationsRowHarness, {}, { client: queryClient });
		await page.getByRole('button', { name: 'Notifications' }).click();

		await page.getByLabelText('ntfy topic').fill('bad/topic');
		await page.getByRole('button', { name: 'Save' }).first().click();
		await expect
			.element(page.getByText('Topics may only use letters, digits, hyphens, and underscores.'))
			.toBeVisible();
	});
});

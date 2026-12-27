import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup } from 'vitest-browser-svelte';

import type { ServiceHealthItem } from '$lib/features/settings/queries/system.svelte';
import { SystemQueryKeyFactory } from '$lib/queries/featureKeys';
import { toastStore } from '$lib/stores/toast';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import ServiceHealthIndicator from './ServiceHealthIndicator.svelte';

const START_TIME = 1_000_000;
const NOTIFICATION_COOLDOWN = 10 * 60 * 1000;

function degradedItem(
	service: string,
	capability: string,
	fallback: string | null = null,
	message = `${service} ${capability} is temporarily unavailable.`
): ServiceHealthItem {
	return {
		service,
		capability,
		severity: 'degraded',
		message,
		fallback,
		degraded_seconds: 0
	};
}

describe('ServiceHealthIndicator', () => {
	beforeEach(() => {
		vi.useRealTimers();
		// Plain user: the admin problems query stays disabled.
		signInAs('user');
	});

	afterEach(() => {
		vi.useRealTimers();
		vi.restoreAllMocks();
	});

	it('renders acquisition cleanup debt without exposing a path', async () => {
		const toast = vi.spyOn(toastStore, 'show');
		fakeApi({
			'GET /api/v3/system/health': {
				degraded: [
					{
						service: 'acquisition_cleanup',
						capability: 'source-files-only',
						severity: 'degraded',
						message:
							"Temporary files couldn't be removed for 2 downloads. Your library is safe. Retrying automatically.",
						fallback: null,
						degraded_seconds: 0
					}
				]
			}
		});

		await renderWithQuery(ServiceHealthIndicator, {});
		await page.getByRole('button', { name: /service status/i }).click();
		await expect.element(page.getByText('Download cleanup', { exact: true })).toBeVisible();
		await expect
			.element(
				page.getByText(
					"Temporary files couldn't be removed for 2 downloads. Your library is safe. Retrying automatically."
				)
			)
			.toBeVisible();
		await vi.waitFor(() => expect(toast).toHaveBeenCalledTimes(1));
		expect(toast.mock.calls[0]?.[0].message).toContain('Your library is safe.');
	});

	it('toasts a degraded capability once per ten minutes, through polls and flapping', async () => {
		const toast = vi.spyOn(toastStore, 'show');
		let current: { degraded: ServiceHealthItem[] } = { degraded: [] };
		fakeApi({ 'GET /api/v3/system/health': () => current });

		{
			// Does not duplicate a toast when a degraded capability polls again.
			vi.spyOn(Date, 'now').mockReturnValue(START_TIME);
			const initial = degradedItem(
				'listenbrainz',
				'stable-popularity',
				'lastfm',
				'Popularity is temporarily unavailable.'
			);
			current = { degraded: [initial] };

			const { client } = await renderWithQuery(ServiceHealthIndicator, {});
			await vi.waitFor(() => expect(toast).toHaveBeenCalledTimes(1));

			current = {
				degraded: [{ ...initial, message: 'Popularity is still temporarily unavailable.' }]
			};
			await client.refetchQueries({ queryKey: SystemQueryKeyFactory.health() });
			await page.getByRole('button', { name: /service status/i }).click();
			await expect
				.element(page.getByText('Popularity is still temporarily unavailable.'))
				.toBeVisible();
			await vi.waitFor(() => expect(toast).toHaveBeenCalledTimes(1));
		}

		{
			// Does not re-toast a capability that heals and returns inside ten minutes.
			cleanup();
			toast.mockClear();
			vi.spyOn(Date, 'now').mockReturnValue(START_TIME);
			const initial = degradedItem('listenbrainz', 'flapping-popularity');
			current = { degraded: [initial] };

			const { client } = await renderWithQuery(ServiceHealthIndicator, {});
			await vi.waitFor(() => expect(toast).toHaveBeenCalledTimes(1));

			current = { degraded: [] };
			await client.refetchQueries({ queryKey: SystemQueryKeyFactory.health() });
			await expect
				.element(page.getByRole('button', { name: /service status/i }))
				.not.toBeInTheDocument();

			current = { degraded: [initial] };
			await client.refetchQueries({ queryKey: SystemQueryKeyFactory.health() });
			await expect.element(page.getByRole('button', { name: /service status/i })).toBeVisible();
			await vi.waitFor(() => expect(toast).toHaveBeenCalledTimes(1));
		}

		{
			// Toasts again when the same capability reaches the ten-minute boundary.
			cleanup();
			toast.mockClear();
			const now = vi.spyOn(Date, 'now').mockReturnValue(START_TIME);
			const initial = degradedItem('listenbrainz', 'slow-popularity');
			current = { degraded: [initial] };

			const { client } = await renderWithQuery(ServiceHealthIndicator, {});
			await vi.waitFor(() => expect(toast).toHaveBeenCalledTimes(1));

			now.mockReturnValue(START_TIME + NOTIFICATION_COOLDOWN);
			current = {
				degraded: [{ ...initial, message: 'Popularity is unavailable again.' }]
			};
			await client.refetchQueries({ queryKey: SystemQueryKeyFactory.health() });
			await page.getByRole('button', { name: /service status/i }).click();
			await expect.element(page.getByText('Popularity is unavailable again.')).toBeVisible();
			await vi.waitFor(() => expect(toast).toHaveBeenCalledTimes(2));
		}
	});

	it('closes on Escape with focus back on the trigger and keeps no scrim button in Tab order', async () => {
		fakeApi({
			'GET /api/v3/system/health': {
				degraded: [degradedItem('musicbrainz', 'escape-check', null, 'MusicBrainz is slow.')]
			}
		});

		await renderWithQuery(ServiceHealthIndicator, {});
		const trigger = page.getByRole('button', { name: /service status/i });
		await trigger.click();

		const dialog = page.getByRole('dialog', { name: 'Service status' });
		await expect.element(dialog).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Close status' }))
			.not.toBeInTheDocument();
		expect(page.getByRole('button').all()).toHaveLength(1);

		await userEvent.keyboard('{Escape}');
		await expect.element(dialog).not.toBeInTheDocument();
		await expect.element(trigger).toHaveFocus();
	});
});

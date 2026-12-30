import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';

import ProfileRowTestHarness from './ProfileRowTestHarness.svelte';
import SonosRow from './SonosRow.svelte';

const baseStatus = (
	overrides: Partial<RouteData<'GET /api/v3/sonos/status'>> = {}
): RouteData<'GET /api/v3/sonos/status'> => ({
	local_enabled: false,
	cloud_enabled: false,
	cloud_linked: false,
	can_control_local: false,
	active_session: null,
	...overrides
});

beforeEach(() => {
	signInAs('user');
});

afterEach(() => {
	queryClient.clear();
});

describe('the Sonos row on Profile', () => {
	it('is hidden when Sonos Cloud is off and no account is linked', async () => {
		const api = fakeApi({
			'GET /api/v3/sonos/status': baseStatus()
		});
		await renderWithQuery(
			ProfileRowTestHarness,
			{ section: 'accounts', row: SonosRow },
			{ client: queryClient }
		);
		await expect.poll(() => api.calls('GET /api/v3/sonos/status').length).toBe(1);
		await expect
			.poll(() =>
				queryClient
					.getQueryCache()
					.findAll()
					.some((q) => q.state.status === 'success')
			)
			.toBe(true);
		await expect.element(page.getByText('Sonos', { exact: true })).not.toBeInTheDocument();
	});

	it('shows Connect Sonos when enabled and unlinked, and surfaces validation errors', async () => {
		const api = fakeApi({
			'GET /api/v3/sonos/status': baseStatus({ cloud_enabled: true }),
			'POST /api/v3/sonos/oauth/start': apiError(
				400,
				'INVALID_INPUT',
				'Open DroppedNeedle at the configured Speaker address to connect Sonos.'
			)
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SonosRow });
		await page.getByRole('button', { name: 'Sonos' }).click();
		await expect.element(page.getByRole('button', { name: 'Connect Sonos' })).toBeVisible();
		await expect
			.element(page.getByText('Opens Sonos to approve it.', { exact: false }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Connect Sonos' }).click();
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Open DroppedNeedle at the configured Speaker address to connect Sonos.');
		expect(api.calls('POST /api/v3/sonos/oauth/start')).toHaveLength(1);
	});

	it('surfaces SPEAKERS_DISABLED from the start request', async () => {
		fakeApi({
			'GET /api/v3/sonos/status': baseStatus({ cloud_enabled: true }),
			'POST /api/v3/sonos/oauth/start': apiError(
				409,
				'SPEAKERS_DISABLED',
				'Sonos Cloud is turned off in Settings > Hardware.'
			)
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SonosRow });
		await page.getByRole('button', { name: 'Sonos' }).click();
		await page.getByRole('button', { name: 'Connect Sonos' }).click();
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Sonos Cloud is turned off in Settings > Hardware.');
	});

	it('keeps Disconnect for a saved login when an admin turns Cloud off', async () => {
		fakeApi({
			'GET /api/v3/sonos/status': baseStatus({ cloud_enabled: false, cloud_linked: true })
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SonosRow });
		await page.getByRole('button', { name: 'Sonos' }).click();
		await expect.element(page.getByRole('button', { name: 'Disconnect' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Connect Sonos' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByText('Sonos Cloud playback is turned off by an admin.', { exact: false }))
			.toBeVisible();
		await expect
			.element(page.getByText('Opens Sonos to approve it.', { exact: false }))
			.not.toBeInTheDocument();
	});

	it('shows Linked and disconnects an existing Sonos account', async () => {
		let linked = true;
		const api = fakeApi({
			'GET /api/v3/sonos/status': () => baseStatus({ cloud_enabled: true, cloud_linked: linked }),
			'DELETE /api/v3/sonos/link': () => {
				linked = false;
				return undefined as never;
			}
		});
		await renderWithQuery(
			ProfileRowTestHarness,
			{ section: 'accounts', row: SonosRow },
			{ client: queryClient }
		);
		await page.getByRole('button', { name: 'Sonos' }).click();
		await expect.element(page.getByRole('button', { name: 'Disconnect' })).toBeVisible();
		await page.getByRole('button', { name: 'Disconnect' }).click();
		await expect.poll(() => api.calls('DELETE /api/v3/sonos/link').length).toBe(1);
		await expect.element(page.getByRole('button', { name: 'Connect Sonos' })).toBeVisible();
	});
});

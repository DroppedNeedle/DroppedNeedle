import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

import AppPasswords from './AppPasswords.svelte';
import ProfileApps from './ProfileApps.svelte';

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/settings/connect-apps': {
			subsonic_enabled: true,
			jellyfin_enabled: true,
			transcoding_enabled: true,
			transcode_default_format: 'mp3',
			transcode_max_bitrate_kbps: 320,
			advertise_server_name: 'DroppedNeedle',
			advertise_server_version: '10.10.6'
		} as unknown as RouteData<'GET /api/v3/settings/connect-apps'>,
		'GET /api/v3/me/app-passwords': {
			app_passwords: [
				{
					id: 'ap-1',
					name: 'Symfonium (phone)',
					created_at: '2026-06-01T00:00:00Z',
					last_used_at: null,
					last_client: null
				}
			]
		} as unknown as RouteData<'GET /api/v3/me/app-passwords'>,
		'GET /api/v3/me/connect-apps': {
			include_public_playlists: false,
			include_smart_playlists: true
		},
		'GET /api/v3/me/shares': { shares: [], can_share: false, max_days: 365 },
		'POST /api/v3/me/app-passwords': {
			id: 'ap-2',
			name: 'Finamp (tablet)',
			created_at: 0,
			secret: 'super-secret-123'
		} as unknown as RouteData<'POST /api/v3/me/app-passwords'>,
		'DELETE /api/v3/me/app-passwords/{id}': undefined,
		'PUT /api/v3/me/connect-apps': ({ body }) => body as RouteData<'PUT /api/v3/me/connect-apps'>,
		...overrides
	});
}

beforeEach(() => {
	signInAs('user', { id: 'user-1', username: 'alice', username_display: 'alice' });
});

describe('AppPasswords.svelte', () => {
	it('reveals the created secret exactly once', async () => {
		const api = serve();
		await renderWithQuery(AppPasswords, {});
		await page.getByLabelText('New app-password name').fill('Finamp (tablet)');
		await page.getByRole('button', { name: 'Create' }).click();
		await expect
			.element(page.getByLabelText('App-password secret'))
			.toHaveValue('super-secret-123');
		await expect
			.element(page.getByText(/only time "Finamp \(tablet\)" will be shown/))
			.toBeInTheDocument();
		expect(api.calls('POST /api/v3/me/app-passwords')[0]?.body).toEqual({
			name: 'Finamp (tablet)'
		});
	});

	it('confirms before revoking, then revokes on confirm', async () => {
		const api = serve();
		await renderWithQuery(AppPasswords, {});
		await page.getByRole('button', { name: 'Revoke Symfonium (phone)' }).click();
		await expect.element(page.getByText(/Revoke "Symfonium \(phone\)"\?/)).toBeInTheDocument();
		expect(api.calls('DELETE /api/v3/me/app-passwords/{id}')).toHaveLength(0);

		await page.getByRole('button', { name: 'Revoke', exact: true }).click();
		await expect.poll(() => api.calls('DELETE /api/v3/me/app-passwords/{id}').length).toBe(1);
		expect(api.calls('DELETE /api/v3/me/app-passwords/{id}')[0]?.params).toEqual({ id: 'ap-1' });
	});
});

describe('ProfileApps.svelte', () => {
	it("toggling smart playlists sends the other switch's current value", async () => {
		const api = serve({
			'GET /api/v3/me/connect-apps': {
				include_public_playlists: true,
				include_smart_playlists: true
			}
		});
		await renderWithQuery(ProfileApps, {});
		const smart = page.getByLabelText('Smart playlists');
		await expect.element(smart).toBeChecked();
		await smart.click();
		await expect.poll(() => api.calls('PUT /api/v3/me/connect-apps').length).toBe(1);
		expect(api.calls('PUT /api/v3/me/connect-apps')[0]?.body).toEqual({
			include_public_playlists: true,
			include_smart_playlists: false
		});
	});
});

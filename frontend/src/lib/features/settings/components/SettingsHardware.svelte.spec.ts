import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

import SettingsHardware from './SettingsHardware.svelte';

const baseSonos = (): RouteData<'GET /api/v3/settings/sonos'> => ({
	local_enabled: false,
	local_admin_only: false,
	local_seed_ips: [],
	local_server_url: '',
	cloud_enabled: false,
	client_id: '',
	client_secret: '',
	speaker_address: ''
});

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/settings/sonos': baseSonos(),
		'PUT /api/v3/settings/sonos': ({ body }) => body as RouteData<'PUT /api/v3/settings/sonos'>,
		'POST /api/v3/sonos/local/discover': {
			rooms: [
				{
					id: 'lan:RINCON_LIVING',
					transport: 'sonos_lan',
					name: 'Living Room',
					coordinator_id: 'RINCON_LIVING',
					coordinator_ip: '192.168.1.42',
					members: [
						{
							id: 'RINCON_LIVING',
							name: 'Living Room',
							ip: '192.168.1.42',
							generation: 'S2',
							is_coordinator: true
						}
					],
					playing: false,
					can_group: true,
					generation: 'S2',
					max_bit_depth: 24
				}
			],
			detected_address: 'http://localhost:4533',
			resolved_address: null,
			address_warning:
				'Speakers may not reach this server automatically. Set Local server address under Network overrides.'
		},
		...overrides
	});
}

beforeEach(() => {
	signInAs('admin');
});

describe('SettingsHardware', () => {
	it('saves LAN toggle, access policy, seed IPs, and local server URL, then discovers rooms', async () => {
		const api = serve({
			'GET /api/v3/settings/sonos': baseSonos(),
			'PUT /api/v3/settings/sonos': ({ body }) => body as RouteData<'PUT /api/v3/settings/sonos'>
		});
		await renderWithQuery(SettingsHardware, {});

		await expect.element(page.getByRole('heading', { name: 'Hardware' })).toBeInTheDocument();
		await expect.element(page.getByText('Sonos', { exact: true })).toBeInTheDocument();

		// Open Sonos row if folded (a single-row page may open automatically)
		const rowButton = page.getByRole('button', { name: /Sonos/ });
		if (rowButton.element().getAttribute('aria-expanded') !== 'true') {
			await rowButton.click();
		}
		await expect.element(page.getByText('Local network (LAN)')).toBeVisible();

		// Toggle LAN on and restrict to admins/curators
		await page.getByLabelText('Local network speakers').click();
		await page.getByLabelText('Who can control local speakers').selectOptions('admins');

		// Open Network overrides, add a seed IP and local server address
		await page.getByText('Network overrides (automatic)').click();
		await page.getByRole('button', { name: 'Add speaker IP' }).click();
		await page.getByPlaceholder('192.168.1.42').fill('192.168.1.42');
		await expect.element(page.getByText('Network overrides (1 seed IP)')).toBeInTheDocument();
		await page.getByLabelText('Local server address').fill('http://192.168.1.10:8688');
		await expect
			.element(page.getByText('Network overrides (1 seed IP, custom server address)'))
			.toBeInTheDocument();

		await page.getByRole('button', { name: 'Save', exact: true }).click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/sonos').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/sonos')[0]?.body).toEqual({
			local_enabled: true,
			local_admin_only: true,
			local_seed_ips: ['192.168.1.42'],
			local_server_url: 'http://192.168.1.10:8688',
			cloud_enabled: false,
			client_id: '',
			client_secret: '',
			speaker_address: ''
		});

		// Now that LAN is saved enabled, run LAN discovery
		await page.getByRole('button', { name: 'Find speakers' }).click();
		await expect.poll(() => api.calls('POST /api/v3/sonos/local/discover').length).toBe(1);

		await expect.element(page.getByText('Living Room')).toBeInTheDocument();
		await expect.element(page.getByText('192.168.1.42', { exact: true })).toBeInTheDocument();
		await expect.element(page.getByText('24-bit max')).toBeInTheDocument();
		await expect
			.element(
				page.getByText('Speakers may not reach this server automatically.', { exact: false })
			)
			.toBeInTheDocument();
	});
	it('displays multi-member group details and updates the network overrides summary dynamically', async () => {
		const api = serve({
			'GET /api/v3/settings/sonos': {
				...baseSonos(),
				local_enabled: true
			},
			'POST /api/v3/sonos/local/discover': {
				rooms: [
					{
						id: 'lan:RINCON_LIVING',
						transport: 'sonos_lan',
						name: 'Living Room + 1',
						coordinator_id: 'RINCON_LIVING',
						coordinator_ip: '192.168.1.42',
						members: [
							{
								id: 'RINCON_LIVING',
								name: 'Living Room',
								ip: '192.168.1.42',
								generation: 'S2',
								is_coordinator: true
							},
							{
								id: 'RINCON_KITCHEN',
								name: 'Kitchen',
								ip: '192.168.1.43',
								generation: 'S1',
								is_coordinator: false
							}
						],
						playing: false,
						can_group: true,
						generation: 'S1',
						max_bit_depth: 16
					}
				],
				detected_address: 'http://localhost:4533',
				resolved_address: null,
				address_warning: null
			}
		});
		await renderWithQuery(SettingsHardware, {});
		const rowButton = page.getByRole('button', { name: /Sonos/ });
		if (rowButton.element().getAttribute('aria-expanded') !== 'true') {
			await rowButton.click();
		}
		await expect.element(page.getByText('Local network (LAN)')).toBeVisible();
		await page.getByRole('button', { name: 'Find speakers' }).click();
		await expect.poll(() => api.calls('POST /api/v3/sonos/local/discover').length).toBe(1);
		await expect
			.element(page.getByText('Living Room (lead), Kitchen', { exact: false }))
			.toBeInTheDocument();
		await expect.element(page.getByText('Group members:', { exact: false })).toBeInTheDocument();

		await page.getByText('Network overrides (automatic)').click();
		await page.getByRole('button', { name: 'Add speaker IP' }).click();
		await page.getByPlaceholder('192.168.1.42').fill('192.168.1.42');
		await expect.element(page.getByText('Network overrides (1 seed IP)')).toBeInTheDocument();
		await page.getByLabelText('Local server address').fill('http://192.168.1.10:8688');
		await expect
			.element(page.getByText('Network overrides (1 seed IP, custom server address)'))
			.toBeInTheDocument();
	});
});

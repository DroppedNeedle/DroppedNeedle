import { page } from 'vitest/browser';
import { afterEach, expect, it, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { queryClient } from '$lib/queries/QueryClient';
import { renderWithQuery } from '$lib/test/render';
import type { ScrobbleServerView } from '$lib/features/settings/queries/scrobbleServers.svelte';
import ScrobbleServersCard from './ScrobbleServersCard.svelte';

const server = (overrides: Partial<ScrobbleServerView> = {}): ScrobbleServerView => ({
	id: 's1',
	name: 'Koito',
	base_url: 'https://koito.example/apis/listenbrainz',
	enabled: true,
	linked_users: 2,
	last_sent_at: Math.floor(Date.now() / 1000) - 4 * 60,
	updated_at: Date.now(),
	...overrides
});

afterEach(() => {
	vi.restoreAllMocks();
	queryClient.clear();
});

it('warns before an address change clears linked tokens and drops waiting plays', async () => {
	let servers = [server()];
	const api = fakeApi({
		'GET /api/v3/admin/scrobble-servers': () => servers,
		'PUT /api/v3/admin/scrobble-servers/{id}': (request) => {
			const body = request.body as { name: string; base_url: string; enabled: boolean };
			servers = [server({ ...servers[0]!, ...body, linked_users: 0 })];
			return { server: servers[0]!, check: 'answers' as const, links_reset: 2 };
		}
	});
	await renderWithQuery(ScrobbleServersCard, {});

	await expect.element(page.getByText('2 people')).toBeVisible();
	await expect.element(page.getByText('4 min ago')).toBeVisible();
	await page.getByRole('button', { name: 'Edit Koito' }).click();
	await page
		.getByRole('textbox', { name: 'Address' })
		.fill('https://new.example/apis/listenbrainz');
	await page.getByRole('button', { name: 'Save server' }).click();
	await expect
		.element(
			page.getByText(
				'2 people will need to add their token again; plays waiting to send are dropped.'
			)
		)
		.toBeVisible();
	expect(api.calls('PUT /api/v3/admin/scrobble-servers/{id}')).toHaveLength(0);

	await page.getByRole('button', { name: 'Change address' }).click();
	await expect.poll(() => api.calls('PUT /api/v3/admin/scrobble-servers/{id}').length).toBe(1);
	expect(api.calls('PUT /api/v3/admin/scrobble-servers/{id}')[0]?.body).toEqual({
		name: 'Koito',
		base_url: 'https://new.example/apis/listenbrainz',
		enabled: true
	});
	await expect.element(page.getByText('The server answered as a ListenBrainz API.')).toBeVisible();
});

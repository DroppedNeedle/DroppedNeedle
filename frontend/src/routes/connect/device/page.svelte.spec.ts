import { page } from 'vitest/browser';
import { afterEach, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';

const state = vi.hoisted(() => ({
	url: new URL('https://music.example/connect/device'),
	framed: false
}));

vi.mock('$app/state', () => ({
	page: {
		get url() {
			return state.url;
		}
	}
}));
vi.mock('$lib/features/auth/state/appHandBack', () => ({ framed: () => state.framed }));

import DeviceApproval from './+page.svelte';

const LOOKUP = 'POST /api/v3/auth/app-connect/device/request';
const DECISION = 'POST /api/v3/auth/app-connect/device/decision';
const view: RouteData<typeof LOOKUP> = {
	client_name: 'My Player',
	device_name: 'Living Room TV',
	user_code: 'ABC-234',
	request_id: 'consent-request',
	at_limit: false,
	replaces_existing: false
};

afterEach(() => {
	authStore.clear();
	state.url.hash = '';
	state.framed = false;
});

it('shows the app, device and account and requires an explicit approval', async () => {
	state.url.hash = 'code=ABC-234';
	authStore.setUser({
		id: 'u1',
		display_name: 'Jane',
		role: 'admin',
		email: null,
		avatar_url: null,
		username: 'jane',
		username_display: null,
		providers: ['oidc']
	});
	const api = fakeApi({ [LOOKUP]: view, [DECISION]: undefined });

	await renderWithQuery(DeviceApproval, {});

	await expect.element(page.getByRole('heading', { name: 'Connect My Player?' })).toBeVisible();
	await expect.element(page.getByText('Living Room TV')).toBeVisible();
	await expect.element(page.getByText('jane', { exact: true })).toBeVisible();
	await expect.element(page.getByText(/includes administrator actions/)).toBeVisible();
	expect(api.calls(LOOKUP)[0]?.body).toEqual({ user_code: 'ABC-234' });
	expect(api.calls(DECISION)).toHaveLength(0);

	await page.getByRole('button', { name: 'Allow', exact: true }).click();
	await expect.element(page.getByRole('heading', { name: 'Device approved' })).toBeVisible();
	expect(api.calls(DECISION)[0]?.body).toEqual({
		user_code: 'ABC-234',
		request_id: 'consent-request',
		approved: true
	});
});

it('lets a listener enter a code and deny its device', async () => {
	const api = fakeApi({ [LOOKUP]: view, [DECISION]: undefined });

	await renderWithQuery(DeviceApproval, {});
	await page.getByRole('textbox', { name: 'Device code' }).fill('abc 234');
	await page.getByRole('button', { name: 'Review device' }).click();
	await page.getByRole('button', { name: 'Deny', exact: true }).click();

	await expect.element(page.getByRole('heading', { name: 'Request denied' })).toBeVisible();
	expect(api.calls(LOOKUP)[0]?.body).toEqual({ user_code: 'abc 234' });
	expect(api.calls(DECISION)[0]?.body).toMatchObject({ approved: false });
});

it('offers another attempt for an unavailable code', async () => {
	const api = fakeApi({ [LOOKUP]: apiError(404, 'NOT_FOUND') });

	await renderWithQuery(DeviceApproval, {});
	await page.getByRole('textbox', { name: 'Device code' }).fill('ABC-234');
	await page.getByRole('button', { name: 'Review device' }).click();

	await expect.element(page.getByRole('alert')).toHaveTextContent(/This code is unavailable/);
	await expect.element(page.getByRole('textbox', { name: 'Device code' })).toBeVisible();
	expect(api.calls(DECISION)).toHaveLength(0);
});

it('does not review a code in an embedded frame', async () => {
	state.framed = true;
	state.url.hash = 'code=ABC-234';
	const api = fakeApi({});

	await renderWithQuery(DeviceApproval, {});

	await expect.element(page.getByRole('alert')).toHaveTextContent(/own browser tab/);
	expect(api.calls(LOOKUP)).toHaveLength(0);
});

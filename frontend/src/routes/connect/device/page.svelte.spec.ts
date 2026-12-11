import { page } from 'vitest/browser';
import { afterEach, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';

const state = vi.hoisted(() => ({ framed: false }));

// The page reads the test page's own address, so the code really sits in
// its fragment and has to really leave it.
vi.mock('$app/state', () => ({
	page: {
		get url() {
			return new URL(window.location.href);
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
	history.replaceState(history.state, '', window.location.pathname + window.location.search);
	state.framed = false;
});

it('shows the app, device and account and requires an explicit approval', async () => {
	history.replaceState(history.state, '', '#code=ABC-234');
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
	const api = fakeApi({ [LOOKUP]: view, [DECISION]: apiError(404, 'NOT_FOUND') });

	await renderWithQuery(DeviceApproval, {});

	await expect.element(page.getByRole('heading', { name: 'Connect My Player?' })).toBeVisible();
	await expect.element(page.getByText('ABC-234', { exact: true })).toBeVisible();
	await expect.element(page.getByText('Living Room TV')).toBeVisible();
	await expect.element(page.getByText('jane', { exact: true })).toBeVisible();
	await expect.element(page.getByText(/includes administrator actions/)).toBeVisible();
	expect(api.calls(LOOKUP)[0]?.body).toEqual({ user_code: 'ABC-234' });
	expect(api.calls(DECISION)).toHaveLength(0);
	expect(window.location.hash).toBe('');

	// The grant expired while the card was open: back to the code, not a dead card.
	await page.getByRole('button', { name: 'Allow', exact: true }).click();
	await expect.element(page.getByRole('alert')).toHaveTextContent(/Code not found or expired/);
	await expect
		.element(page.getByRole('button', { name: 'Allow', exact: true }))
		.not.toBeInTheDocument();

	api.use({ [DECISION]: undefined });
	await page.getByRole('button', { name: 'Review device' }).click();
	await page.getByRole('button', { name: 'Allow', exact: true }).click();
	await expect.element(page.getByRole('heading', { name: 'Device approved' })).toBeVisible();
	expect(api.calls(DECISION)[1]?.body).toEqual({
		user_code: 'ABC-234',
		request_id: 'consent-request',
		approved: true
	});
});

it('lets a listener retry an unavailable code, then deny its device', async () => {
	authStore.setUser({
		id: 'u2',
		display_name: 'Sam',
		role: 'trusted',
		email: null,
		avatar_url: null,
		username: 'sam',
		username_display: null,
		providers: []
	});
	const api = fakeApi({ [LOOKUP]: apiError(404, 'NOT_FOUND'), [DECISION]: undefined });

	await renderWithQuery(DeviceApproval, {});
	await page.getByRole('textbox', { name: 'Device code' }).fill('ABC-235');
	await page.getByRole('button', { name: 'Review device' }).click();
	await expect.element(page.getByRole('alert')).toHaveTextContent(/Code not found or expired/);

	api.use({ [LOOKUP]: view });
	await page.getByRole('textbox', { name: 'Device code' }).fill('abc 234');
	await page.getByRole('button', { name: 'Review device' }).click();
	await expect.element(page.getByRole('heading', { name: 'Connect My Player?' })).toHaveFocus();
	await expect.element(page.getByText(/includes library curation/)).toBeVisible();
	await page.getByRole('button', { name: 'Deny', exact: true }).click();

	await expect.element(page.getByRole('heading', { name: 'Request denied' })).toBeVisible();
	expect(api.calls(LOOKUP)[1]?.body).toEqual({ user_code: 'abc 234' });
	expect(api.calls(DECISION)).toHaveLength(1);
	expect(api.calls(DECISION)[0]?.body).toMatchObject({ approved: false });
});

it('does not review a code in an embedded frame', async () => {
	state.framed = true;
	history.replaceState(history.state, '', '#code=ABC-234');
	const api = fakeApi({});

	await renderWithQuery(DeviceApproval, {});

	await expect.element(page.getByRole('alert')).toHaveTextContent(/own browser tab/);
	expect(api.calls(LOOKUP)).toHaveLength(0);
});

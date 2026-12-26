import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';
import { toastStore } from '$lib/stores/toast';

const auth = vi.hoisted(() => ({
	user: { id: 'u1', providers: [] as string[] },
	isAuthenticated: true,
	isAdmin: false
}));
vi.mock('$lib/stores/authStore.svelte', () => ({
	LAST_USER_ID_KEY: 'test:last-user',
	authStore: auth
}));

import RatingSharingSwitch from './RatingSharingSwitch.svelte';
import { fetchRatingSharingConflicts } from '../queries/ratingSharing.svelte';

let toastShow: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
	toastStore.hide();
	toastShow = vi.spyOn(toastStore, 'show');
});

afterEach(() => {
	toastShow.mockRestore();
	toastStore.hide();
	auth.user = { id: 'u1', providers: [] };
});

/** The server's switch, with `conflicts` answering the count read. */
function server(conflicts: () => number) {
	let enabled = false;
	return fakeApi({
		'GET /api/v3/me/rating-sharing': () => ({ enabled }),
		'PUT /api/v3/me/rating-sharing': (request) => {
			enabled = (request.body as { enabled: boolean }).enabled;
			return { enabled };
		},
		'GET /api/v3/me/rating-sharing/conflicts': () => ({ conflicts: conflicts() })
	});
}

const toggle = () => page.getByRole('checkbox', { name: 'One rating for every copy' });
const tail =
	'different ratings on different copies. Turning this on keeps the most recently rated score on every copy. Turning it off later keeps those ratings.';

describe('the rating sharing switch on Profile', () => {
	it('saves at once when no copies disagree, and when turned off', async () => {
		const first: { answer?: () => void } = {};
		const api = server(() => 0);
		api.use({
			'GET /api/v3/me/rating-sharing': () =>
				new Promise((resolve) => (first.answer = () => resolve({ enabled: false })))
		});
		await renderWithQuery(RatingSharingSwitch, {}, { client: queryClient });

		await expect.poll(() => first.answer).toBeDefined();
		await expect.element(toggle()).not.toBeInTheDocument();
		first.answer?.();
		await expect.element(toggle()).not.toBeChecked();
		api.use({ 'GET /api/v3/me/rating-sharing': () => ({ enabled: true }) });

		await toggle().click();
		await expect.poll(() => api.calls('PUT /api/v3/me/rating-sharing').length).toBe(1);
		expect(api.calls('PUT /api/v3/me/rating-sharing')[0].body).toEqual({ enabled: true });
		await expect.poll(() => api.calls('GET /api/v3/me/rating-sharing').length).toBe(2);
		await expect.element(toggle()).toBeChecked();
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();

		api.use({ 'GET /api/v3/me/rating-sharing': () => ({ enabled: false }) });
		await toggle().click();
		await expect.poll(() => api.calls('PUT /api/v3/me/rating-sharing').length).toBe(2);
		expect(api.calls('PUT /api/v3/me/rating-sharing')[1].body).toEqual({ enabled: false });
		expect(api.calls('GET /api/v3/me/rating-sharing/conflicts').length).toBe(1);
		await expect.element(toggle()).not.toBeChecked();
	});

	it('asks first when copies disagree, and stays off on cancel', async () => {
		let conflicts = 1;
		const api = server(() => conflicts);
		await renderWithQuery(RatingSharingSwitch, {}, { client: queryClient });

		await toggle().click();
		const dialog = page.getByRole('dialog', { name: 'Share ratings across copies?' });
		await expect.element(dialog.getByText(`1 recording has ${tail}`)).toBeVisible();
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		await expect.element(toggle()).not.toBeChecked();
		expect(api.calls('PUT /api/v3/me/rating-sharing')).toHaveLength(0);

		conflicts = 3;
		await toggle().click();
		await expect.element(dialog.getByText(`3 recordings have ${tail}`)).toBeVisible();
		await dialog.getByRole('button', { name: 'Turn on sharing' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		expect(api.calls('PUT /api/v3/me/rating-sharing')[0].body).toEqual({ enabled: true });
		await expect.poll(() => api.calls('GET /api/v3/me/rating-sharing').length).toBe(2);
		await expect.element(toggle()).toBeChecked();
	});

	it('says so when the change fails', async () => {
		const api = server(() => 0);
		api.use({ 'PUT /api/v3/me/rating-sharing': apiError(500, 'INTERNAL') });
		await renderWithQuery(RatingSharingSwitch, {}, { client: queryClient });

		await toggle().click();
		await expect
			.poll(() => toastShow.mock.calls[0]?.[0])
			.toEqual({ message: "Couldn't change rating sharing", type: 'error' });
		await expect.element(toggle()).not.toBeChecked();
	});

	it('skips rating-sharing invalidations when another user signs in mid-flight', async () => {
		const gate = Promise.withResolvers<{ enabled: boolean }>();
		const api = server(() => 0);
		api.use({ 'PUT /api/v3/me/rating-sharing': () => gate.promise });
		await renderWithQuery(RatingSharingSwitch, {}, { client: queryClient });

		await expect.element(toggle()).not.toBeChecked();
		const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');
		try {
			await toggle().click();
			await expect.poll(() => api.calls('PUT /api/v3/me/rating-sharing').length).toBe(1);

			auth.user = { id: 'u2', providers: [] };
			invalidateSpy.mockClear();
			gate.resolve({ enabled: true });
			await expect.element(toggle()).toBeEnabled();

			expect(invalidateSpy).not.toHaveBeenCalled();
		} finally {
			invalidateSpy.mockRestore();
		}
	});

	it('forwards caller AbortSignal through fetchRatingSharingConflicts', async () => {
		const gate = Promise.withResolvers<{ conflicts: number }>();
		const api = fakeApi({
			'GET /api/v3/me/rating-sharing/conflicts': () => gate.promise
		});
		const controller = new AbortController();
		const pending = fetchRatingSharingConflicts(controller.signal).catch(() => undefined);
		await vi.waitFor(() =>
			expect(api.calls('GET /api/v3/me/rating-sharing/conflicts')).toHaveLength(1)
		);
		expect(api.calls('GET /api/v3/me/rating-sharing/conflicts')[0]?.signal?.aborted).toBe(false);
		controller.abort();
		expect(api.calls('GET /api/v3/me/rating-sharing/conflicts')[0]?.signal?.aborted).toBe(true);
		gate.resolve({ conflicts: 0 });
		await pending;
	});
});

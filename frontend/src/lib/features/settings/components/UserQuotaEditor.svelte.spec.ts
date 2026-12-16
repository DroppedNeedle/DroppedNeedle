import { page, userEvent } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import type { UserQuotaResponse } from '$lib/features/settings/queries/UserQuotaQueries.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import UserQuotaEditor from './UserQuotaEditor.svelte';

const QUOTA = 'GET /api/v3/admin/users/{id}/quota';
const SAVE = 'PUT /api/v3/admin/users/{id}/quota';

const standing: UserQuotaResponse = {
	exempt: false,
	requests_in_window: 3,
	effective_request_quota_count: 10,
	effective_request_quota_days: 7,
	effective_storage_quota_gb: 50,
	storage_bytes: 5 * 1024 ** 3,
	user_id: 'u-7',
	quota_override: { request_quota_count: 10, request_quota_days: null, storage_quota_gb: 50 }
};

describe('UserQuotaEditor', () => {
	it('saves the numbers typed, and null for a blank field so it inherits the default', async () => {
		const api = fakeApi({
			[QUOTA]: standing,
			[SAVE]: ({ body }) => ({
				...standing,
				quota_override: body as UserQuotaResponse['quota_override']
			})
		});
		await renderWithQuery(UserQuotaEditor, { userId: 'u-7', displayName: 'Jae' });

		await userEvent.fill(page.getByLabelText('Window (days)'), '14');
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Quota saved for Jae.')).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({
			request_quota_count: 10,
			request_quota_days: 14,
			storage_quota_gb: 50
		});

		await userEvent.fill(page.getByLabelText('Requests'), '');
		await userEvent.fill(page.getByLabelText('Window (days)'), '');
		await userEvent.fill(page.getByLabelText('Storage (GB)'), '');
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.poll(() => api.calls(SAVE)).toHaveLength(2);
		expect(api.calls(SAVE)[1].body).toEqual({
			request_quota_count: null,
			request_quota_days: null,
			storage_quota_gb: null
		});
	});
});

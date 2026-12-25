import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type {
	LibraryActivityResponse,
	LibraryWorkItem
} from '$lib/features/library-management/queries/LibraryOperationsTypes';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import LibraryActivityStrip from './LibraryActivityStrip.svelte';

const NOW = 1_700_000_000;

function signIn(id: string) {
	authStore.setUser(
		toAuthUser({
			id,
			display_name: id,
			role: 'admin',
			email: null,
			avatar_url: null,
			username: id,
			username_display: id
		})
	);
}

function failedScan(eventId: string): LibraryWorkItem {
	return {
		id: `scan-${eventId}`,
		kind: 'scan',
		mode: null,
		state: 'failed',
		effect: 'attention',
		priority: 0,
		phase: 'indexing',
		processed: 10,
		total: 20,
		unit: 'files',
		indeterminate: false,
		remaining_count: null,
		subject_count: null,
		new_count: 0,
		changed_count: 0,
		missing_count: 0,
		succeeded_count: 10,
		skipped_count: 0,
		blocked_count: 0,
		failed_count: 1,
		warning_count: 0,
		profile_name: null,
		scope_label: null,
		origin: 'manual',
		started_at: NOW - 120,
		updated_at: NOW - 60,
		failure_event_id: eventId,
		failure_at: NOW - 60,
		synthetic: false
	};
}

function activity(workItems: LibraryWorkItem[]): LibraryActivityResponse {
	return { items: [], revisions: {}, work_items: workItems };
}

beforeEach(() => {
	localStorage.clear();
	signIn('user-1');
});

afterEach(() => {
	authStore.clear();
	localStorage.clear();
	vi.restoreAllMocks();
});

describe('LibraryActivityStrip failure dismissals', () => {
	it('persists dismissal per user without hiding the failure for another account', async () => {
		const data = activity([failedScan('evt-1')]);
		fakeApi({ 'GET /api/v3/library/activity': data });
		const heading = page.getByText('Library scan failed', { exact: true });

		const first = await renderWithQuery(LibraryActivityStrip, {
			activityOverride: data,
			now: NOW,
			adminOverride: true
		});

		await expect.element(heading).toBeVisible();
		await page.getByRole('button', { name: 'Dismiss library failure' }).click();
		await expect.element(heading).not.toBeInTheDocument();
		first.unmount();

		// Same user stays dismissed on remount.
		const remount = await renderWithQuery(LibraryActivityStrip, {
			activityOverride: data,
			now: NOW,
			adminOverride: true
		});
		await expect.element(heading).not.toBeInTheDocument();
		remount.unmount();

		// Another user still sees the failure and can dismiss even if storage throws.
		signIn('user-2');
		const setItem = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
			throw new DOMException('QuotaExceededError');
		});
		await renderWithQuery(LibraryActivityStrip, {
			activityOverride: data,
			now: NOW,
			adminOverride: true
		});
		await expect.element(heading).toBeVisible();
		await page.getByRole('button', { name: 'Dismiss library failure' }).click();
		await expect.element(heading).not.toBeInTheDocument();
		expect(setItem).toHaveBeenCalled();
	});
});

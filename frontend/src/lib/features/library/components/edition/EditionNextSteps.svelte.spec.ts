import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { components } from '$lib/api/v3/openapi';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import '../../../../../app.css';
import EditionNextSteps from './EditionNextSteps.svelte';

type EditionStatus = components['schemas']['EditionStatusView'];
type EditionChoice = components['schemas']['EditionChoiceView'];

const album = { userId: 'user-1', localId: 'local-1', rgMbid: 'group-1' };

function status(overrides: Partial<EditionStatus> = {}): EditionStatus {
	return {
		album_id: 'local-1',
		candidates: [],
		edition_kind: 'release',
		files_by_itself: false,
		keeps_own_tags: false,
		identifying: false,
		identity_revision: 2,
		placing: null,
		reason: { code: 'SUPPORTED', message: 'The files fit this edition.', action: '' },
		release_group_mbid: 'group-1',
		release_mbid: 'release-remaster',
		state: 'chosen',
		undo_available: true,
		writing: false,
		...overrides
	} as EditionStatus;
}

const choice = {
	album_id: 'local-1',
	copy_join_blocked: null,
	extra_track_ids: [],
	joined_copy_count: 0,
	joined_into_album_id: null,
	missing_titles: [],
	release_group_mbid: 'group-1',
	release_mbid: 'release-remaster',
	retag_files: [{ track_id: 'track-1', root_id: 'root-1', rel_path: '01 Lamplight.flac' }],
	status: status()
} as unknown as EditionChoice;

function show(
	edition: EditionStatus,
	overrides: {
		choice?: Partial<EditionChoice>;
		onmerge?: () => void;
		onorganizefiles?: () => void;
	} = {}
) {
	return renderWithQuery(EditionNextSteps, {
		name: '5th anniversary remaster',
		status: edition,
		plan: null,
		choice: { ...choice, ...overrides.choice } as EditionChoice,
		held: false,
		error: null,
		onundo: vi.fn(),
		album,
		group: '',
		gaps: { missing: 0, versions: 0 },
		sourceReady: true,
		tracks: null,
		onacquire: vi.fn(),
		...(overrides.onmerge ? { onmerge: overrides.onmerge } : {}),
		...(overrides.onorganizefiles ? { onorganizefiles: overrides.onorganizefiles } : {})
	});
}

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Tris',
			role: 'trusted',
			email: null,
			avatar_url: null,
			username: 'tris',
			username_display: 'Tris'
		})
	);
});

describe('the Tags step of a new edition', () => {
	it('offers the tag write only in a folder the app writes, and says why not', async () => {
		fakeApi({});
		const kept = await show(status({ keeps_own_tags: true }));
		await expect.element(page.getByText('keeps its own tags')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Preview the new tags' }))
			.not.toBeInTheDocument();
		kept.unmount();

		await show(status());
		await expect.element(page.getByRole('button', { name: 'Preview the new tags' })).toBeVisible();
	});

	it('hides Undo when undo_available is false and shows immediate-join callout', async () => {
		fakeApi({});
		await show(status({ undo_available: false }), {
			choice: {
				joined_copy_count: 1,
				joined_into_album_id: 'local-0',
				status: status({ undo_available: false })
			}
		});

		await expect
			.element(page.getByText('Joined with your other copy. Undo in Album history.'))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Undo this change' }))
			.not.toBeInTheDocument();
	});

	it('explains copy_join_blocked and offers Merge copies to admins', async () => {
		fakeApi({});
		authStore.setUser(
			toAuthUser({
				id: 'admin-1',
				display_name: 'Admin',
				role: 'admin',
				email: null,
				avatar_url: null,
				username: 'admin',
				username_display: 'Admin'
			})
		);
		const onmerge = vi.fn();
		await show(status(), {
			choice: { copy_join_blocked: 'overlapping_tracks' },
			onmerge
		});

		await expect.element(page.getByText(/holds some of the same tracks/)).toBeVisible();
		await page.getByRole('button', { name: 'Merge copies...' }).click();
		expect(onmerge).toHaveBeenCalledOnce();
	});

	it('offers Organize files & folders to admins on manual folders, even with no retag files, and hides it otherwise', async () => {
		fakeApi({});
		const onorganizefiles = vi.fn();

		// Trusted (non-admin) never sees it
		const trustedView = await show(status(), { onorganizefiles });
		await expect
			.element(page.getByRole('button', { name: 'Organize files & folders...' }))
			.not.toBeInTheDocument();
		trustedView.unmount();

		// Admin on keeps_own_tags folder does not see it
		authStore.setUser(
			toAuthUser({
				id: 'admin-1',
				display_name: 'Admin',
				role: 'admin',
				email: null,
				avatar_url: null,
				username: 'admin',
				username_display: 'Admin'
			})
		);
		const keptView = await show(status({ keeps_own_tags: true }), { onorganizefiles });
		await expect
			.element(page.getByRole('button', { name: 'Organize files & folders...' }))
			.not.toBeInTheDocument();
		keptView.unmount();

		// Admin on manual folder with retag_files sees it and triggers callback
		const manualView = await show(status(), { onorganizefiles });
		await page.getByRole('button', { name: 'Organize files & folders...' }).click();
		expect(onorganizefiles).toHaveBeenCalledTimes(1);
		manualView.unmount();

		// Admin on manual folder with 0 retag_files still sees the existing sentence + button
		await show(status(), { choice: { retag_files: [] }, onorganizefiles });
		await expect.element(page.getByText(/still carry their old tags/)).toBeVisible();
		await page.getByRole('button', { name: 'Organize files & folders...' }).click();
		expect(onorganizefiles).toHaveBeenCalledTimes(2);
	});
});

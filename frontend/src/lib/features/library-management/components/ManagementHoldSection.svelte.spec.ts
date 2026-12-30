import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type { AlbumDetailView } from '$lib/features/library/queries/types';

import ManagementHoldSection from './ManagementHoldSection.svelte';

const album = {
	id: 'album-1',
	title: 'Local Signals',
	artist_name: 'Signal Artist',
	release_group_mbid: null,
	release_mbid: null,
	management_hold: null
} as unknown as AlbumDetailView;

type HistoryEntry = RouteData<'GET /api/v3/library/albums/{album_id}/history'>['items'][number];

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/library/albums/{album_id}/history': { items: [] },
		'GET /api/v3/albums/{album_id}/editions': {
			items: [
				{
					release_mbid: 'release-1',
					title: 'Local Signals (Deluxe)',
					date: '2024-01-01',
					country: 'US',
					track_count: 10,
					is_owned: true,
					is_pinned: false
				}
			]
		},
		'POST /api/v3/library/albums/{album_id}/management/hand-back': { handed_back: true },
		'POST /api/v3/library/albums/{album_id}/management/re-enable': { reenabled: true },
		...overrides
	});
}

beforeEach(() => {
	signInAs('admin');
});

describe('an album left unmanaged', () => {
	const heldAt = Date.UTC(2026, 9, 1, 12);
	const renderHeld = (
		hold: NonNullable<AlbumDetailView['management_hold']>,
		overrides: Partial<AlbumDetailView> = {}
	) =>
		renderWithQuery(ManagementHoldSection, {
			album: { ...album, ...overrides, management_hold: hold }
		});

	it.each([
		['files_changed', 'These files were changed outside DroppedNeedle'],
		['retag_followed', 'This album was retagged outside DroppedNeedle'],
		['run_undone', "You undid DroppedNeedle's changes to this album"],
		['replaced_hands_off', 'These files may be your retag of another album'],
		['your_choice', 'You chose to leave this album unmanaged']
	] as const)('says what %s means and offers one button', async (kind, heading) => {
		serve();
		await renderHeld({ kind, held_at: heldAt, handing_back: false, exclusion_revision: 3 });

		const section = page.getByRole('region', { name: 'Left unmanaged' });
		await expect.element(section.getByRole('heading', { name: heading })).toBeVisible();
		await expect.element(section.getByRole('button')).toHaveTextContent('Manage it again');
	});

	it('confirms on paper before handing a stepped-back album back, saying what that overwrites', async () => {
		const api = serve();
		await renderHeld(
			{ kind: 'files_changed', held_at: heldAt, handing_back: false },
			{ release_group_mbid: 'rg-1', release_mbid: 'release-1' }
		);

		const section = page.getByRole('region', { name: 'Left unmanaged' });
		await expect
			.element(section)
			.toHaveTextContent(
				'DroppedNeedle will retag and rename these files from Local Signals (Deluxe). Changes made outside DroppedNeedle are overwritten. The run can be undone from Activity.'
			);
		await section.getByRole('button', { name: 'Manage it again' }).click();

		const dialog = page.getByRole('dialog');
		await expect.element(dialog.getByText('Manage this album again?')).toBeVisible();
		await expect.element(dialog.getByText('Files on disk will change.')).toBeVisible();
		expect(api.calls('POST /api/v3/library/albums/{album_id}/management/hand-back')).toHaveLength(
			0
		);

		await dialog.getByRole('button', { name: 'Manage again' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/library/albums/{album_id}/management/hand-back').length)
			.toBe(1);
		expect(
			api.calls('POST /api/v3/library/albums/{album_id}/management/hand-back')[0]?.params
		).toEqual({ album_id: 'album-1' });
		expect(api.calls('POST /api/v3/library/albums/{album_id}/management/re-enable')).toHaveLength(
			0
		);
	});

	it("lifts the person's own choice with the exclusion's revision", async () => {
		const api = serve();
		await renderHeld({
			kind: 'your_choice',
			held_at: heldAt,
			handing_back: false,
			exclusion_revision: 7
		});

		await page.getByRole('button', { name: 'Manage it again' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/library/albums/{album_id}/management/re-enable').length)
			.toBe(1);
		const [call] = api.calls('POST /api/v3/library/albums/{album_id}/management/re-enable');
		expect(call?.params).toEqual({ album_id: 'album-1' });
		expect(call?.body).toEqual({ expected_exclusion_revision: 7 });
		expect(api.calls('POST /api/v3/library/albums/{album_id}/management/hand-back')).toHaveLength(
			0
		);
	});

	it('says a hand-back stopped since the album was held, and offers it again', async () => {
		serve({
			'GET /api/v3/library/albums/{album_id}/history': {
				items: [
					{ kind: 'hand_back_given_up', at: heldAt + 1000 } as HistoryEntry,
					{ kind: 'hand_back_given_up', at: heldAt - 1000 } as HistoryEntry
				]
			}
		});
		await renderHeld({ kind: 'files_changed', held_at: heldAt, handing_back: false });

		const section = page.getByRole('region', { name: 'Left unmanaged' });
		await expect
			.element(section.getByText("Handing it back stopped: the files couldn't be read."))
			.toBeVisible();
		await expect.element(section.getByRole('button')).toHaveTextContent('Manage it again');
	});
});

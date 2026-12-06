import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import '../../../../../app.css';
import EditionSheet from './EditionSheet.svelte';

const GROUP_MBID = 'b1392450-e666-3926-a536-22c65f834433';
const REL_REMASTER = '11111111-1111-4111-8111-111111111111';
const REL_EXPANDED = '22222222-2222-4222-8222-222222222222';

const editionsResponse: RouteData<'GET /api/v3/albums/{album_id}/editions'> = {
	items: [
		{
			release_mbid: REL_REMASTER,
			title: 'Rumours',
			disambiguation: '2011 Remaster',
			date: '2011-05-01',
			country: 'US',
			media_formats: ['Digital Media'],
			track_count: 11,
			is_owned: false,
			is_pinned: false
		},
		{
			release_mbid: REL_EXPANDED,
			title: 'Rumours',
			disambiguation: 'Expanded Edition',
			date: '2004-03-23',
			country: 'US',
			media_formats: ['CD', 'CD'],
			track_count: 29,
			is_owned: false,
			is_pinned: false
		}
	],
	selected_release_mbid: REL_REMASTER,
	selected_basis: 'preferred'
};

const tracksResponse: RouteData<'GET /api/v3/albums/{album_id}/editions/{release_mbid}/tracks'> = {
	tracks: [
		{
			disc_number: 1,
			position: 1,
			title: 'Second Hand News',
			length: 176000,
			media_format: 'Digital Media',
			recording_id: 'rec-1',
			release_track_id: 'rt-1'
		},
		{
			disc_number: 1,
			position: 2,
			title: 'Dreams',
			length: 257000,
			media_format: 'Digital Media',
			recording_id: 'rec-2',
			release_track_id: 'rt-2'
		}
	],
	total_tracks: 11,
	video_discs: [],
	total_length: 433000,
	selected_release_mbid: REL_REMASTER
};

beforeEach(async () => {
	await page.viewport(1280, 900);
	authStore.setUser(
		toAuthUser({
			id: 'curator-1',
			display_name: 'Curator',
			role: 'trusted',
			email: null,
			avatar_url: null,
			username: 'curator',
			username_display: 'Curator'
		})
	);
});

describe('EditionSheet in request mode', () => {
	it('shows Any edition (best match) pre-request and pins a selected edition', async () => {
		fakeApi({
			'GET /api/v3/albums/{album_id}/editions': editionsResponse,
			'GET /api/v3/albums/{album_id}/editions/{release_mbid}/tracks': tracksResponse
		});
		const pick = vi.fn().mockResolvedValue(undefined);
		const clear = vi.fn();

		await renderWithQuery(EditionSheet, {
			open: true,
			copies: [],
			groupMbid: GROUP_MBID,
			request: {
				release: REL_REMASTER,
				picked: false,
				requested: false,
				locked: false,
				albumTitle: 'Rumours',
				pick,
				clear
			}
		});

		const dialog = page.getByRole('dialog', { name: 'Edition of Rumours' });
		await expect.element(dialog).toBeVisible();
		await expect
			.element(
				dialog.getByText(
					'Automatic matching picks the best copy. Pin only for a specific tracklist or remaster.'
				)
			)
			.toBeVisible();

		const anyCard = dialog.getByRole('button', { name: /Any edition \(best match\)/ });
		await expect.element(anyCard).toBeVisible();
		await expect.element(anyCard).toHaveAttribute('aria-pressed', 'true');
		await expect.element(anyCard.getByText('Best official copy of this album')).toBeVisible();
		await expect.element(anyCard.getByText('Default', { exact: true })).toBeVisible();

		const remasterRow = dialog.getByRole('button', { name: /2011 Remaster/ });
		const expandedRow = dialog.getByRole('button', { name: /Expanded Edition/ });
		await expect.element(remasterRow).toBeVisible();
		await expect.element(expandedRow).toBeVisible();
		expect(
			remasterRow.element().compareDocumentPosition(expandedRow.element()) &
				Node.DOCUMENT_POSITION_FOLLOWING
		).toBeTruthy();

		await remasterRow.click();
		await expect.element(dialog.getByText('Second Hand News')).toBeVisible();
		const pinButton = dialog.getByRole('button', { name: 'Pin this edition' });
		await expect.element(pinButton).toBeVisible();
		await pinButton.click();

		expect(pick).toHaveBeenCalledWith(REL_REMASTER);
		await expect.element(dialog).not.toBeInTheDocument();
	});

	it('clears a pre-request pin via Any edition (best match) and Use any edition', async () => {
		fakeApi({
			'GET /api/v3/albums/{album_id}/editions': editionsResponse,
			'GET /api/v3/albums/{album_id}/editions/{release_mbid}/tracks': tracksResponse
		});
		const pick = vi.fn().mockResolvedValue(undefined);
		const clear = vi.fn();

		await renderWithQuery(EditionSheet, {
			open: true,
			copies: [],
			groupMbid: GROUP_MBID,
			request: {
				release: REL_REMASTER,
				picked: true,
				requested: false,
				locked: false,
				albumTitle: 'Rumours',
				pick,
				clear
			}
		});

		const dialog = page.getByRole('dialog', { name: 'Edition of Rumours' });
		const anyCard = dialog.getByRole('button', { name: /Any edition \(best match\)/ });
		await expect.element(anyCard).toHaveAttribute('aria-pressed', 'false');

		await anyCard.click();
		await expect.element(anyCard).toHaveAttribute('aria-pressed', 'true');
		await expect.element(anyCard.getByText('Default', { exact: true })).toBeVisible();

		await dialog.getByRole('button', { name: 'Use any edition' }).click();
		expect(clear).toHaveBeenCalledTimes(1);
		await expect.element(dialog).not.toBeInTheDocument();
	});

	it('hides reset-to-any on already-requested pending albums and switches releases instead', async () => {
		fakeApi({
			'GET /api/v3/albums/{album_id}/editions': editionsResponse,
			'GET /api/v3/albums/{album_id}/editions/{release_mbid}/tracks': tracksResponse
		});
		const pick = vi.fn().mockResolvedValue(undefined);

		await renderWithQuery(EditionSheet, {
			open: true,
			copies: [],
			groupMbid: GROUP_MBID,
			request: {
				release: REL_REMASTER,
				picked: true,
				requested: true,
				locked: false,
				albumTitle: 'Rumours',
				pick
			}
		});

		const dialog = page.getByRole('dialog', { name: 'Edition of Rumours' });
		await expect.element(dialog).toBeVisible();
		await expect
			.element(dialog.getByRole('button', { name: /Any edition \(best match\)/ }))
			.not.toBeInTheDocument();
		await expect
			.element(dialog.getByRole('button', { name: 'Use any edition' }))
			.not.toBeInTheDocument();

		await dialog.getByRole('button', { name: /Expanded Edition/ }).click();
		const switchButton = dialog.getByRole('button', { name: 'Switch to this edition' });
		await expect.element(switchButton).toBeVisible();
		await switchButton.click();

		expect(pick).toHaveBeenCalledWith(REL_EXPANDED);
		await expect.element(dialog).not.toBeInTheDocument();
	});
});

import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { MusicBrainzSettingsResponse } from '$lib/features/settings/queries/musicbrainz/types';
import { resetMusicBrainzSourceScope } from '$lib/queries/musicbrainz/sourceScope.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import SettingsMusicBrainz from './SettingsMusicBrainz.svelte';

function initialSettings(): MusicBrainzSettingsResponse {
	return {
		source_mode: 'brainzmash',
		api_url: 'https://api.brainzmash.cc/ws/2',
		rate_limit: 10,
		community_acknowledged: null,
		selected_source_mode: 'brainzmash',
		source_id: 'brainzmash-default',
		generation: 1,
		pending_brainzmash: null,
		clamped_to_official_limits: false
	};
}

function settings(
	overrides: Partial<MusicBrainzSettingsResponse> = {}
): MusicBrainzSettingsResponse {
	const base = initialSettings();
	return {
		...base,
		...overrides,
		pending_brainzmash: overrides.pending_brainzmash
			? { ...overrides.pending_brainzmash }
			: overrides.pending_brainzmash === null
				? null
				: base.pending_brainzmash
	};
}

function binding(
	overrides: Partial<NonNullable<MusicBrainzSettingsResponse['pending_brainzmash']>> = {}
) {
	return {
		access_revision: 'access-1',
		source_id: 'source-1',
		generation: 1,
		disclosure_version: '2026-08-31',
		...overrides
	};
}

function wire(data: MusicBrainzSettingsResponse): RouteData<'GET /api/v3/settings/musicbrainz'> {
	return data as unknown as RouteData<'GET /api/v3/settings/musicbrainz'>;
}

beforeEach(() => {
	queryClient.clear();
	resetMusicBrainzSourceScope();
	signInAs('admin', { id: 'admin-1' });
});

afterEach(async () => {
	vi.restoreAllMocks();
	await page.viewport(1280, 720);
});

describe('MusicBrainz source row', () => {
	it('switches back to BrainzMash without consent, verification, or activation', async () => {
		const current = settings({
			source_mode: 'mirror',
			selected_source_mode: 'mirror',
			api_url: 'http://mirror.test/ws/2',
			source_id: 'mirror-source',
			generation: 4,
			pending_brainzmash: null
		});
		const active = settings({
			source_mode: 'brainzmash',
			selected_source_mode: 'brainzmash',
			api_url: 'https://api.brainzmash.cc/ws/2',
			pending_brainzmash: null
		});
		const api = fakeApi({
			'GET /api/v3/settings/musicbrainz': wire(current),
			'POST /api/v3/settings/musicbrainz/brainzmash/stage': wire(active)
		});
		await renderWithQuery(SettingsMusicBrainz, {}, { client: queryClient });

		await page.getByRole('button', { name: 'Reset to BrainzMash' }).click();
		await expect.element(page.getByText(/BrainzMash is active\./)).toBeVisible();

		expect(api.calls('POST /api/v3/settings/musicbrainz/brainzmash/stage')).toHaveLength(1);
		expect(api.calls('PUT /api/v3/settings/musicbrainz')).toHaveLength(0);
		expect(api.calls('POST /api/v3/settings/musicbrainz/brainzmash/consent')).toHaveLength(0);
		expect(api.calls('POST /api/v3/settings/musicbrainz/verify')).toHaveLength(0);
		expect(api.calls('POST /api/v3/settings/musicbrainz/activate')).toHaveLength(0);
	});

	it('uses the optional disclosure flow only when a pending proposal is supplied', async () => {
		const staged = settings({
			pending_brainzmash: {
				endpoint: 'https://api.brainzmash.cc/ws/2',
				access_revision: 'access-2',
				source_id: 'source-2',
				generation: 2,
				disclosure_version: '2026-08-31',
				consented: false,
				verified: false
			}
		});
		const consented = settings({
			pending_brainzmash: { ...staged.pending_brainzmash!, consented: true }
		});
		const verified = settings({
			pending_brainzmash: { ...consented.pending_brainzmash!, verified: true }
		});
		const active = settings({
			source_mode: 'brainzmash',
			selected_source_mode: 'brainzmash',
			api_url: 'https://api.brainzmash.cc/ws/2',
			pending_brainzmash: null
		});
		const api = fakeApi({
			'GET /api/v3/settings/musicbrainz': wire(staged),
			'POST /api/v3/settings/musicbrainz/brainzmash/consent': wire(consented),
			'POST /api/v3/settings/musicbrainz/verify': wire(verified),
			'POST /api/v3/settings/musicbrainz/activate': wire(active)
		});

		await renderWithQuery(SettingsMusicBrainz, {}, { client: queryClient });
		// A pending proposal is visible as optional disclosure metadata; runtime
		// BrainzMash remains selected and active throughout the flow.
		await expect
			.element(page.getByRole('checkbox', { name: /Accept BrainzMash privacy/ }))
			.toBeVisible();
		await page.getByRole('checkbox', { name: /Accept BrainzMash privacy/ }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/settings/musicbrainz/brainzmash/consent'))
			.toHaveLength(1);
		const expectedBinding = binding({
			access_revision: 'access-2',
			source_id: 'source-2',
			generation: 2,
			disclosure_version: '2026-08-31'
		});
		expect(api.calls('POST /api/v3/settings/musicbrainz/brainzmash/consent')[0]?.body).toEqual(
			expectedBinding
		);

		await page.getByRole('button', { name: 'Test connection' }).click();
		await expect.poll(() => api.calls('POST /api/v3/settings/musicbrainz/verify')).toHaveLength(1);
		expect(api.calls('POST /api/v3/settings/musicbrainz/verify')[0]?.body).toEqual(expectedBinding);

		await page.getByRole('button', { name: 'Activate BrainzMash' }).click();
		await expect.element(page.getByText('BrainzMash is active.')).toBeVisible();
		expect(api.calls('POST /api/v3/settings/musicbrainz/activate')[0]?.body).toEqual(
			expectedBinding
		);
	});

	it('invalidates provider memory and persisted caches only after an active source change', async () => {
		const current = settings({
			source_mode: 'mirror',
			selected_source_mode: 'mirror',
			api_url: 'http://mirror.test/ws/2',
			source_id: 'mirror-source',
			generation: 4,
			pending_brainzmash: null
		});
		const next = settings({
			source_mode: 'brainzmash',
			selected_source_mode: 'brainzmash',
			api_url: 'https://api.brainzmash.cc/ws/2',
			source_id: 'brainzmash-next',
			generation: 5,
			pending_brainzmash: null
		});
		const api = fakeApi({
			'GET /api/v3/settings/musicbrainz': wire(current),
			'POST /api/v3/settings/musicbrainz/verify': wire(current),
			'PUT /api/v3/settings/musicbrainz': wire(next)
		});
		const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');
		await renderWithQuery(SettingsMusicBrainz, {}, { client: queryClient });

		await page.getByRole('radio', { name: 'Official' }).click();
		await page.getByRole('button', { name: 'Test connection' }).click();
		await expect.element(page.getByText('MusicBrainz connection verified.')).toBeVisible();
		expect(invalidateSpy).not.toHaveBeenCalled();

		await page.getByRole('button', { name: 'Save', exact: true }).click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/musicbrainz')).toHaveLength(1);
		expect(api.calls('PUT /api/v3/settings/musicbrainz')[0]?.body).toEqual({
			source_mode: 'official',
			api_url: 'https://musicbrainz.org/ws/2',
			rate_limit: 1,
			community_acknowledged: null
		});
		await expect.poll(() => invalidateSpy.mock.calls.length).toBe(1);
	});

	it('sweeps provider caches when source generation changes on the same endpoint', async () => {
		const current = settings({
			source_mode: 'mirror',
			selected_source_mode: 'mirror',
			api_url: 'http://mirror.test/ws/2',
			source_id: 'mirror-source',
			generation: 10,
			pending_brainzmash: null
		});
		const next = { ...current, generation: 11 };
		fakeApi({
			'GET /api/v3/settings/musicbrainz': wire(current),
			'POST /api/v3/settings/musicbrainz/verify': wire(current),
			'PUT /api/v3/settings/musicbrainz': wire(next)
		});
		const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');
		await renderWithQuery(SettingsMusicBrainz, {}, { client: queryClient });

		await page.getByRole('spinbutton', { name: 'Requests a second' }).fill('2');
		await page.getByRole('button', { name: 'Test connection' }).click();
		await expect.element(page.getByText('MusicBrainz connection verified.')).toBeVisible();
		await page.getByRole('button', { name: 'Save', exact: true }).click();
		await expect.element(page.getByText('MusicBrainz settings saved.')).toBeVisible();

		await expect.poll(() => invalidateSpy.mock.calls.length).toBe(1);
	});
});

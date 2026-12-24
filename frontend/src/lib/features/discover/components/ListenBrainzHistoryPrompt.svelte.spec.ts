import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { IntegrationStatus } from '$lib/features/home/queries/home.svelte';
import type { ListeningHistory } from '$lib/features/profile/queries/listening-history.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import ListenBrainzHistoryPrompt from './ListenBrainzHistoryPrompt.svelte';

const nothing: ListeningHistory = {
	state: null,
	source: null,
	account: null,
	imported_listens: 0,
	plays: 0,
	oldest_listened_at: null,
	newest_listened_at: null,
	last_synced_at: null
};

const integrations = (listenbrainz: boolean): IntegrationStatus => ({
	download_client: false,
	jellyfin: false,
	lastfm: false,
	library: false,
	listenbrainz,
	localfiles: false,
	navidrome: false,
	plex: false,
	sound_analysis: false,
	youtube: false,
	youtube_api: false
});

const linked = { connections: [{ service: 'listenbrainz', enabled: true, username: 'ada' }] };

function signIn(id = 'u1') {
	authStore.setUser(
		toAuthUser({
			id,
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'ada'
		})
	);
}

beforeEach(() => {
	localStorage.clear();
	signIn('u1');
});

afterEach(() => {
	vi.restoreAllMocks();
	queryClient.clear();
});

describe('ListenBrainzHistoryPrompt', () => {
	it('shows the opt-in callout when linked with no history and switches to inline progress on click', async () => {
		let started = false;
		const api = fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/home/integration-status': integrations(true),
			'GET /api/v3/me/listening-history': () =>
				started ? { ...nothing, state: 'pending', source: 'export', account: 'ada' } : nothing,
			'POST /api/v3/me/listening-history/import': () => {
				started = true;
				return { ...nothing, state: 'pending', source: 'export', account: 'ada' };
			}
		});
		await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });

		await expect
			.element(page.getByText('ListenBrainz connected · history not imported'))
			.toBeVisible();
		await expect
			.element(page.getByRole('heading', { name: 'Pull in your listening history' }))
			.toBeVisible();
		await expect
			.element(
				page.getByText(
					'Asks ListenBrainz for a data export (they will email you), then keeps new listens in sync.'
				)
			)
			.toBeVisible();

		await page.getByRole('button', { name: 'Import listening history' }).click();
		await expect.poll(() => api.calls('POST /api/v3/me/listening-history/import').length).toBe(1);
		await expect
			.element(
				page.getByText(
					'Importing your ListenBrainz history · ListenBrainz will email you when the export is ready.'
				)
			)
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Import listening history' }))
			.not.toBeInTheDocument();
	});

	it('shows an inline error when starting the import fails', async () => {
		fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/home/integration-status': integrations(true),
			'GET /api/v3/me/listening-history': nothing,
			'POST /api/v3/me/listening-history/import': apiError(
				409,
				'CONFLICT',
				'ListenBrainz is switched off on this server.'
			)
		});
		await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });

		await page.getByRole('button', { name: 'Import listening history' }).click();
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('ListenBrainz is switched off on this server.');
	});

	it('dismisses per user id on Not now and never crashes if localStorage throws', async () => {
		fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/home/integration-status': integrations(true),
			'GET /api/v3/me/listening-history': nothing
		});
		const first = await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });

		await expect
			.element(page.getByRole('button', { name: 'Import listening history' }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Not now' }).click();
		await expect
			.element(page.getByRole('button', { name: 'Import listening history' }))
			.not.toBeInTheDocument();
		expect(localStorage.getItem('dn:lb-history-prompt-dismissed:u1')).toBe('1');
		first.unmount();

		// Another user still sees the prompt.
		signIn('u2');
		const setItem = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
			throw new DOMException('QuotaExceededError');
		});
		await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });
		await expect
			.element(page.getByRole('button', { name: 'Import listening history' }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Not now' }).click();
		await expect
			.element(page.getByRole('button', { name: 'Import listening history' }))
			.not.toBeInTheDocument();
		expect(setItem).toHaveBeenCalled();
	});

	it.each(['pending', 'exporting', 'importing'] as const)(
		'shows the inline progress strip while %s even if previously dismissed',
		async (state) => {
			localStorage.setItem('dn:lb-history-prompt-dismissed:u1', '1');
			fakeApi({
				'GET /api/v3/me/connections': linked,
				'GET /api/v3/home/integration-status': integrations(true),
				'GET /api/v3/me/listening-history': {
					...nothing,
					state,
					source: 'export',
					account: 'ada'
				}
			});
			await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });

			await expect
				.element(
					page.getByText(
						'Importing your ListenBrainz history · ListenBrainz will email you when the export is ready.'
					)
				)
				.toBeVisible();
		}
	);

	it('renders nothing when ListenBrainz is not linked', async () => {
		const api = fakeApi({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/home/integration-status': integrations(true)
		});
		await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });

		await expect.poll(() => api.calls('GET /api/v3/me/connections').length).toBe(1);
		await expect
			.element(page.getByRole('heading', { name: 'Pull in your listening history' }))
			.not.toBeInTheDocument();
	});

	it('renders nothing when ListenBrainz reads are off on the server', async () => {
		const api = fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/home/integration-status': integrations(false)
		});
		await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });

		await expect.poll(() => api.calls('GET /api/v3/home/integration-status').length).toBe(1);
		await expect
			.element(page.getByRole('heading', { name: 'Pull in your listening history' }))
			.not.toBeInTheDocument();
	});

	it.each(['current', 'forgotten', 'failed'] as const)(
		'renders nothing when history state is %s',
		async (state) => {
			const api = fakeApi({
				'GET /api/v3/me/connections': linked,
				'GET /api/v3/home/integration-status': integrations(true),
				'GET /api/v3/me/listening-history': { ...nothing, state }
			});
			await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });

			await expect.poll(() => api.calls('GET /api/v3/me/listening-history').length).toBe(1);
			await expect
				.element(page.getByRole('heading', { name: 'Pull in your listening history' }))
				.not.toBeInTheDocument();
		}
	);

	it('wraps action buttons inside the banner without clipping on a narrow phone width', async () => {
		await page.viewport(240, 844);
		fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/home/integration-status': integrations(true),
			'GET /api/v3/me/listening-history': nothing
		});
		await renderWithQuery(ListenBrainzHistoryPrompt, {}, { client: queryClient });

		const region = page.getByRole('region', { name: 'Pull in your listening history' });
		const importBtn = page.getByRole('button', { name: 'Import listening history' });
		const dismissBtn = page.getByRole('button', { name: 'Not now' });
		await expect.element(importBtn).toBeVisible();
		await expect.element(dismissBtn).toBeVisible();

		const box = region.element().getBoundingClientRect();
		expect(importBtn.element().getBoundingClientRect().right).toBeLessThanOrEqual(box.right);
		expect(dismissBtn.element().getBoundingClientRect().right).toBeLessThanOrEqual(box.right);
	});
});

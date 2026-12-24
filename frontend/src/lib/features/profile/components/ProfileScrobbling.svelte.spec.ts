import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type FakeRequest } from '$lib/test/api';
import { queryClient } from '$lib/queries/QueryClient';
import { renderWithQuery } from '$lib/test/render';
import type {
	ScrobblePreferences,
	ScrobbleStatus
} from '$lib/features/profile/queries/scrobble-preferences.svelte';
import type { IntegrationStatus } from '$lib/features/home/queries/home.svelte';
import type { ListeningHistory } from '$lib/features/profile/queries/listening-history.svelte';
import { confirmLeave, hasUnsavedSettings, unsavedLeave } from '$lib/ui/settingsSection.svelte';

// The preferences read waits for a signed-in user.
vi.mock('$lib/stores/authStore.svelte', () => ({
	LAST_USER_ID_KEY: 'test:last-user',
	authStore: { user: { id: 'u1', providers: ['oidc'] }, isAuthenticated: true }
}));

import ProfileScrobbling from './ProfileScrobbling.svelte';

// The scrobble-server roster is read alongside the other scrobbling rows;
// tests about it override this route.
const fakeApiWithServers = (routes: Parameters<typeof fakeApi>[0]) =>
	fakeApi({ 'GET /api/v3/me/connections/scrobble-servers': [], ...routes });

const prefs: ScrobblePreferences = {
	scrobble_to_lastfm: false,
	scrobble_to_listenbrainz: false,
	navidrome_handles_external_scrobbles: true,
	now_playing_visibility: 'full',
	auto_request_personal_mix: false
};

// Nothing imported from ListenBrainz yet.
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

// This server has no Navidrome, so its scrobble switch is not shown.
const navidromeOff = {
	'GET /api/v3/remotes/{source}/connection': {
		source: 'navidrome' as const,
		configured: false,
		connected: false,
		link: 'none' as const,
		account_label: ''
	}
};

// ListenBrainz linked as `username`.
const linkedAs = (username: string) => ({
	connections: [{ service: 'listenbrainz', enabled: true, username }]
});

const emptyStatus: ScrobbleStatus = {
	lastfm: { last_scrobbled_at: null, waiting: 0, issue: null },
	listenbrainz: { last_scrobbled_at: null, waiting: 0, issue: null }
};

const integrations = (lastfm: boolean, listenbrainz = true): IntegrationStatus => ({
	download_client: false,
	jellyfin: false,
	lastfm,
	library: false,
	listenbrainz,
	localfiles: false,
	navidrome: false,
	plex: false,
	sound_analysis: false,
	youtube: false,
	youtube_api: false
});

// The history row's body is drawn when it opens; forgetting is folded in it.
const openHistory = () => page.getByRole('button', { name: 'Listening history' }).click();
async function openForget() {
	await openHistory();
	await page.getByText('Forget my history', { exact: true }).first().click();
}

afterEach(() => {
	vi.restoreAllMocks();
	// The switch is read through the app's own query client.
	queryClient.clear();
});

describe('Last.fm link on the profile', () => {
	it('finishes a sign-in that saved the user’s own API key pair first', async () => {
		const open = vi.spyOn(window, 'open').mockReturnValue(null);
		const exchanged: unknown[] = [];
		fakeApiWithServers({
			// The own key pair is stored as the Last.fm connection, without an
			// account name until the session exists.
			'GET /api/v3/me/connections': {
				connections: [{ service: 'lastfm', enabled: true, username: '' }]
			},
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'POST /api/v3/me/connections/lastfm/token': {
				token: 'lfm-token',
				auth_url: 'https://www.last.fm/api/auth/?api_key=k&token=lfm-token'
			},
			'POST /api/v3/me/connections/lastfm/session': (request: FakeRequest) => {
				exchanged.push(request.body);
				return { username: 'jane', linked: true };
			}
		});
		await renderWithQuery(ProfileScrobbling, {});

		// Closed, the row says it is not linked yet; open, Connect leaves for Last.fm.
		await expect.element(page.getByText('Scrobbling and Now Playing')).toBeVisible();
		await page.getByRole('button', { name: 'Last.fm' }).click();
		await page.getByRole('button', { name: 'Connect Last.fm' }).click();
		expect(open).toHaveBeenCalledWith(
			'https://www.last.fm/api/auth/?api_key=k&token=lfm-token',
			'_blank',
			'popup=yes,noopener,noreferrer'
		);
		// While it waits for Finish, the row says so.
		await expect.element(page.getByText('Waiting', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Finish' }).click();

		// The connections refresh runs through the app's own query client;
		// here the exchange itself is the proof.
		await expect.poll(() => exchanged).toEqual([{ token: 'lfm-token' }]);
		await expect.element(page.getByRole('button', { name: 'Finish' })).not.toBeInTheDocument();
	});

	it('says Last.fm is off instead of offering Connect while the admin left it off', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(false),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing
		});
		await renderWithQuery(ProfileScrobbling, {});

		// Closed, the row says why; open, it offers no Connect.
		await expect.element(page.getByText('Off on this server', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Off', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Last.fm' }).click();
		await expect.element(page.getByText('Last.fm is off on this server.')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Connect Last.fm' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByText('Primary source')).not.toBeInTheDocument();
	});

	it('asks for the user’s own key pair when no key pair is set up', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'POST /api/v3/me/connections/lastfm/token': apiError(
				409,
				'PROVIDER_NOT_CONFIGURED',
				'Last.fm is not set up yet.',
				{ provider: 'lastfm' }
			)
		});
		await renderWithQuery(ProfileScrobbling, {});

		await page.getByRole('button', { name: 'Last.fm' }).click();
		await page.getByRole('button', { name: 'Connect Last.fm' }).click();
		await expect.element(page.getByLabelText('Last.fm API key')).toBeVisible();
		await expect
			.element(
				page.getByText(
					'Existing keys scrobble free; creating a new key requires Last.fm Pro once.',
					{ exact: false }
				)
			)
			.toBeVisible();
	});
});

describe('Your history on the profile', () => {
	it('says what is kept and forgets it once confirmed', async () => {
		const api = fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'DELETE /api/v3/discover/history': undefined
		});
		const forgotten = () => api.calls('DELETE /api/v3/discover/history').length;
		await renderWithQuery(ProfileScrobbling, {});
		await openForget();

		await expect
			.element(
				page.getByText(
					'Kept for you: your plays here, a copy of your ListenBrainz history, what you told',
					{ exact: false }
				)
			)
			.toBeVisible();
		await page.getByRole('button', { name: 'Forget my history' }).click();
		await expect
			.element(
				page.getByText('This removes the picks, the play endings and the copy of your', {
					exact: false
				})
			)
			.toBeVisible();
		expect(forgotten()).toBe(0);

		await page.getByRole('button', { name: 'Forget', exact: true }).click();
		await expect.poll(forgotten).toBe(1);
		await expect
			.element(page.getByRole('button', { name: 'Forget', exact: true }))
			.not.toBeInTheDocument();
	});

	it.each([
		[500, 'INTERNAL_ERROR', 'Not all of it was removed. Forget again to finish.'],
		[429, 'RATE_LIMITED', 'Too many tries just now. Try again in a minute.']
	])('says what to do when the forget answers %i', async (status, code, line) => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'DELETE /api/v3/discover/history': apiError(status, code)
		});
		await renderWithQuery(ProfileScrobbling, {});
		await openForget();

		await page.getByRole('button', { name: 'Forget my history' }).click();
		await page.getByRole('button', { name: 'Forget', exact: true }).click();
		await expect.element(page.getByText(line)).toBeVisible();
	});
});

describe('Listening history on the profile', () => {
	it('says what is imported and sends a chosen export file', async () => {
		let uploaded = false;
		const api = fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': () =>
				uploaded
					? { ...nothing, state: 'importing', source: 'upload', imported_listens: 4512 }
					: { ...nothing, state: 'current', source: 'upload', imported_listens: 4512 },
			'POST /api/v3/me/listening-history/upload': () => {
				uploaded = true;
				return { ...nothing, state: 'importing', source: 'upload', imported_listens: 4512 };
			}
		});
		const sent = () => api.calls('POST /api/v3/me/listening-history/upload').length;
		// The upload's effect refreshes the status on the app's own client.
		await renderWithQuery(ProfileScrobbling, {}, { client: queryClient });

		await expect.element(page.getByText('4,512 listens from ListenBrainz')).toBeVisible();
		await openHistory();
		await expect
			.element(page.getByRole('button', { name: 'Add a ListenBrainz export file' }))
			.toBeVisible();
		expect(sent()).toBe(0);

		await page
			.getByLabelText('Choose a ListenBrainz export file')
			.upload(new File(['PK'], 'listenbrainz_export.zip', { type: 'application/zip' }));
		await expect.poll(sent).toBe(1);
		await expect.element(page.getByText('Reading your file')).toBeVisible();
	});

	it('says nothing is imported, and why a file was refused', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'POST /api/v3/me/listening-history/upload': apiError(
				400,
				'INVALID_INPUT',
				'That file is not a ListenBrainz export.'
			),
			'DELETE /api/v3/discover/history': undefined
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('Nothing imported yet.')).toBeVisible();
		await openHistory();
		await page
			.getByLabelText('Choose a ListenBrainz export file')
			.upload(new File(['not a zip'], 'notes.zip', { type: 'application/zip' }));
		const refused = page.getByText('That file is not a ListenBrainz export.');
		await expect.element(refused).toBeVisible();

		// A forget clears the line.
		await page.getByText('Forget my history', { exact: true }).first().click();
		await page.getByRole('button', { name: 'Forget my history' }).click();
		await page.getByRole('button', { name: 'Forget', exact: true }).click();
		await expect.element(refused).not.toBeInTheDocument();
	});

	it('says an export from ListenBrainz is on its way', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': linkedAs('ada'),
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': emptyStatus,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': {
				...nothing,
				state: 'exporting',
				source: 'export',
				account: 'ada'
			}
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('Importing your ListenBrainz history')).toBeVisible();
	});

	it('says how many listens are kept and when they were last checked', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': linkedAs('ada'),
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': emptyStatus,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': {
				...nothing,
				state: 'current',
				source: 'export',
				account: 'ada',
				imported_listens: 4512,
				last_synced_at: Math.floor(Date.now() / 1000) - 2 * 3600 - 60
			}
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect
			.element(page.getByText('4,512 listens from ListenBrainz, checked 2 hours ago'))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Import again' }))
			.not.toBeInTheDocument();
	});

	it('imports again after a forget', async () => {
		let asked = false;
		const api = fakeApiWithServers({
			'GET /api/v3/me/connections': linkedAs('ada'),
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': emptyStatus,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': () =>
				asked
					? { ...nothing, state: 'pending', source: 'export', account: 'ada' }
					: { ...nothing, state: 'forgotten' },
			'POST /api/v3/me/listening-history/import': () => {
				asked = true;
				return { ...nothing, state: 'pending', source: 'export', account: 'ada' };
			}
		});
		await renderWithQuery(ProfileScrobbling, {}, { client: queryClient });

		await expect
			.element(page.getByText('Forgotten. Nothing is imported until you ask.'))
			.toBeVisible();
		await openHistory();
		await page.getByRole('button', { name: 'Import again' }).click();
		await expect.poll(() => api.calls('POST /api/v3/me/listening-history/import').length).toBe(1);
		await expect.element(page.getByText('Importing your ListenBrainz history')).toBeVisible();
	});

	it('offers a bright Import from ListenBrainz button when linked with no history and starts the import on click', async () => {
		let asked = false;
		const api = fakeApiWithServers({
			'GET /api/v3/me/connections': linkedAs('ada'),
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': emptyStatus,
			'GET /api/v3/home/integration-status': integrations(true, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': () =>
				asked ? { ...nothing, state: 'pending', source: 'export', account: 'ada' } : nothing,
			'POST /api/v3/me/listening-history/import': () => {
				asked = true;
				return { ...nothing, state: 'pending', source: 'export', account: 'ada' };
			}
		});
		await renderWithQuery(ProfileScrobbling, {}, { client: queryClient });
		await openHistory();

		await expect
			.element(
				page.getByText(
					'Asks ListenBrainz for a data export (they will email you), then keeps new listens in sync.'
				)
			)
			.toBeVisible();
		await page.getByRole('button', { name: 'Import from ListenBrainz' }).click();
		await expect.poll(() => api.calls('POST /api/v3/me/listening-history/import').length).toBe(1);
		await expect.element(page.getByText('Importing your ListenBrainz history')).toBeVisible();
	});

	it('hides Import from ListenBrainz while ListenBrainz reads are off on the server', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': linkedAs('ada'),
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': emptyStatus,
			'GET /api/v3/home/integration-status': integrations(true, false),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('Nothing imported yet.')).toBeVisible();
		await openHistory();
		await expect
			.element(page.getByRole('button', { name: 'Add a ListenBrainz export file' }))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Import from ListenBrainz' }))
			.not.toBeInTheDocument();
	});

	it('keeps import_history unchecked by default on the Link ListenBrainz form and sends true when ticked', async () => {
		const sent: unknown[] = [];
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'PUT /api/v3/me/connections/listenbrainz': (request: FakeRequest) => {
				sent.push(request.body);
				return { service: 'listenbrainz', enabled: true, username: 'ada' };
			}
		});
		await renderWithQuery(ProfileScrobbling, {});

		await page.getByRole('button', { name: 'ListenBrainz' }).click();
		const checkbox = page.getByRole('checkbox', { name: /Also import my listening history/ });
		await expect.element(checkbox).not.toBeChecked();
		await checkbox.click();
		await expect.element(checkbox).toBeChecked();

		// Discard resets the checkbox to unchecked.
		await page.getByRole('button', { name: 'Discard' }).click();
		await expect.element(checkbox).not.toBeChecked();

		await page.getByRole('textbox', { name: 'ListenBrainz user token' }).fill('tok');
		await page.getByLabelText('ListenBrainz username').fill('ada');
		await checkbox.click();
		await page.getByRole('button', { name: 'Link account' }).click();
		await expect.poll(() => sent.length).toBe(1);
		expect(sent).toEqual([
			{ user_token: 'tok', username: 'ada', replace_history: false, import_history: true }
		]);
	});

	it('asks before a link to another account clears or replaces the kept history', async () => {
		const sent: unknown[] = [];
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': {
				...nothing,
				state: 'current',
				source: 'export',
				account: 'ada',
				imported_listens: 12
			},
			'PUT /api/v3/me/connections/listenbrainz': (request: FakeRequest) => {
				sent.push(request.body);
				return sent.length === 1
					? apiError(
							409,
							'HISTORY_ACCOUNT_DIFFERS',
							'Linking bea replaces the history kept from ada.',
							{ kept_account: 'ada' }
						)
					: { service: 'listenbrainz', enabled: true, username: 'bea' };
			}
		});
		await renderWithQuery(ProfileScrobbling, {});

		await page.getByRole('button', { name: 'ListenBrainz' }).click();
		await page.getByRole('textbox', { name: 'ListenBrainz user token' }).fill('token');
		await page.getByLabelText('ListenBrainz username').fill('bea');
		await page.getByRole('button', { name: 'Link account' }).click();
		await expect
			.element(page.getByText('Linking bea clears the history kept from ada.'))
			.toBeVisible();
		await page.getByRole('button', { name: 'Clear and link', exact: true }).click();
		await expect.poll(() => sent.length).toBe(2);
		expect(sent).toEqual([
			{ user_token: 'token', username: 'bea', replace_history: false, import_history: false },
			{ user_token: 'token', username: 'bea', replace_history: true, import_history: false }
		]);
	});

	it('says when the history could not be checked, and offers to try again', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': apiError(500, 'INTERNAL_ERROR')
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('Not loaded', { exact: true })).toBeVisible();
		await openHistory();
		await expect.element(page.getByText("Couldn't check your history.")).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Try again' })).toBeVisible();
	});

	it('links to the ListenBrainz Last.fm importer when no history is imported yet', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(false, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing
		});
		await renderWithQuery(ProfileScrobbling, {});
		await openHistory();

		await expect.element(page.getByText('Coming from Last.fm?')).toBeVisible();
		const importLink = page.getByRole('link', { name: 'Import it into ListenBrainz first' });
		await expect.element(importLink).toBeVisible();
		await expect
			.element(importLink)
			.toHaveAttribute('href', 'https://listenbrainz.org/settings/import/');
		await expect.element(importLink).toHaveAttribute('target', '_blank');
		await expect.element(importLink).toHaveAttribute('rel', 'noopener noreferrer');
	});

	it('also shows the Last.fm importer hint when listening history was forgotten', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(false, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': {
				...nothing,
				state: 'forgotten'
			}
		});
		await renderWithQuery(ProfileScrobbling, {});
		await openHistory();

		await expect.element(page.getByText('Coming from Last.fm?')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Import it into ListenBrainz first' }))
			.toBeVisible();
	});

	it('hides the Last.fm importer hint once listening history has a state', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': linkedAs('ada'),
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': emptyStatus,
			'GET /api/v3/home/integration-status': integrations(false, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': {
				...nothing,
				state: 'current',
				source: 'export',
				account: 'ada',
				imported_listens: 120
			}
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('120 listens from ListenBrainz')).toBeVisible();
		await openHistory();
		await expect.element(page.getByText('Coming from Last.fm?')).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Import it into ListenBrainz first' }))
			.not.toBeInTheDocument();
	});
});

describe('Scrobble health on the profile', () => {
	const bothLinked = {
		connections: [
			{ service: 'listenbrainz', enabled: true, username: 'ada' },
			{ service: 'lastfm', enabled: true, username: 'ada_lfm' }
		]
	};

	it('shows last scrobbled time when healthy and retrying count when waiting', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': bothLinked,
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': {
				lastfm: {
					last_scrobbled_at: Math.floor(Date.now() / 1000) - 5 * 60 - 10,
					waiting: 0,
					issue: null
				},
				listenbrainz: {
					last_scrobbled_at: null,
					waiting: 3,
					issue: 'retrying'
				}
			},
			'GET /api/v3/home/integration-status': integrations(true, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('Last scrobbled 5 minutes ago')).toBeVisible();
		await expect.element(page.getByText('3 scrobbles waiting · retrying')).toBeVisible();
	});

	it('warns with a chip on the closed row when sessions or tokens are rejected', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': bothLinked,
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': {
				lastfm: {
					last_scrobbled_at: null,
					waiting: 0,
					issue: 'session_disconnected'
				},
				listenbrainz: {
					last_scrobbled_at: null,
					waiting: 0,
					issue: 'session_disconnected'
				}
			},
			'GET /api/v3/home/integration-status': integrations(true, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect
			.element(page.getByText('Session disconnected · reconnect to scrobble'))
			.toBeVisible();
		await expect.element(page.getByText('Token rejected · reconnect to scrobble')).toBeVisible();
		expect(page.getByText('Reconnect', { exact: true }).elements()).toHaveLength(2);
	});

	it('warns when Last.fm rejects the server API key with waiting scrobbles', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': bothLinked,
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': {
				lastfm: {
					last_scrobbled_at: null,
					waiting: 2,
					issue: 'server_key_rejected'
				},
				listenbrainz: {
					last_scrobbled_at: null,
					waiting: 0,
					issue: null
				}
			},
			'GET /api/v3/home/integration-status': integrations(true, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect
			.element(page.getByText('2 scrobbles waiting · server API key rejected'))
			.toBeVisible();
		expect(page.getByText('Not sending', { exact: true }).elements()).toHaveLength(1);
		expect(page.getByText('Linked', { exact: true }).elements()).toHaveLength(1);
	});

	it('stays quiet when newly linked with no scrobbles or issues yet', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': bothLinked,
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/me/scrobble-status': emptyStatus,
			'GET /api/v3/home/integration-status': integrations(true, true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText(/^@ada not scrobbling$/)).toBeVisible();
		await expect.element(page.getByText('Last scrobbled')).not.toBeInTheDocument();
		await expect.element(page.getByText('waiting')).not.toBeInTheDocument();
		expect(page.getByText('Linked', { exact: true }).elements()).toHaveLength(2);
	});
});

describe('Scrobble servers on the profile', () => {
	it('links a server with no token check and shows the unconfirmed note', async () => {
		let roster = [
			{
				id: 's1',
				name: 'Koito',
				server_on: true,
				linked: false,
				scrobbling: false,
				confirmed: false,
				last_sent_at: null,
				problem: null,
				waiting: 0
			}
		];
		const api = fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'GET /api/v3/me/connections/scrobble-servers': () => roster,
			'PUT /api/v3/me/connections/scrobble-servers/{id}': (request: FakeRequest) => {
				expect(request.body).toEqual({ user_token: 'tok' });
				roster = [{ ...roster[0]!, linked: true, scrobbling: true }];
				return { server: roster[0]!, token_check: 'unchecked' as const };
			}
		});
		await renderWithQuery(ProfileScrobbling, {}, { client: queryClient });

		await expect.element(page.getByText('1 server')).toBeVisible();
		await page.getByRole('button', { name: 'Scrobble servers' }).click();
		await page.getByRole('textbox', { name: 'Koito API token' }).fill('tok');
		await page.getByRole('button', { name: 'Link' }).click();
		await expect
			.poll(() => api.calls('PUT /api/v3/me/connections/scrobble-servers/{id}').length)
			.toBe(1);
		await expect
			.element(page.getByText("This server can't check tokens. Your first play will confirm it."))
			.toBeVisible();
	});

	it('says a token cannot be read after a key reset and offers to relink it', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'GET /api/v3/me/connections/scrobble-servers': [
				{
					id: 's1',
					name: 'Koito',
					server_on: true,
					linked: true,
					scrobbling: true,
					confirmed: false,
					last_sent_at: null,
					problem: 'token_unreadable',
					waiting: 0
				}
			]
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('Needs you')).toBeVisible();
		await page.getByRole('button', { name: 'Scrobble servers' }).click();
		await expect
			.element(page.getByText("Token can't be read after a key reset · add it again"))
			.toBeVisible();
		await expect.element(page.getByRole('textbox', { name: 'Koito API token' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Link' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Disconnect' })).toBeVisible();
	});

	it('shows a server turned off by the admin without a token form', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'GET /api/v3/me/connections/scrobble-servers': [
				{
					id: 's1',
					name: 'Koito',
					server_on: false,
					linked: false,
					scrobbling: false,
					confirmed: false,
					last_sent_at: null,
					problem: null,
					waiting: 0
				}
			]
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('1 server')).toBeVisible();
		await page.getByRole('button', { name: 'Scrobble servers' }).click();
		await expect.element(page.getByText('Off on this server')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Disconnect' })).toBeVisible();
		await expect
			.element(page.getByRole('textbox', { name: 'Koito API token' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Link' })).not.toBeInTheDocument();
	});

	it('shows the roster error and retries instead of hiding the row', async () => {
		let calls = 0;
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'GET /api/v3/me/connections/scrobble-servers': () => {
				calls += 1;
				return apiError(500, 'INTERNAL_ERROR');
			}
		});
		await renderWithQuery(ProfileScrobbling, {});

		await expect.element(page.getByText('Not loaded', { exact: true })).toBeVisible();
		await expect.element(page.getByText("Couldn't load", { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Scrobble servers' }).click();
		await expect.element(page.getByText("Your scrobble servers didn't load")).toBeVisible();
		await page.getByRole('button', { name: 'Try again' }).click();
		await expect.poll(() => calls).toBeGreaterThan(1);
	});

	it('keeps a typed token under the unsaved guard and clears it when leaving', async () => {
		fakeApiWithServers({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/scrobble-preferences': prefs,
			'GET /api/v3/home/integration-status': integrations(true),
			...navidromeOff,
			'GET /api/v3/me/listening-history': nothing,
			'GET /api/v3/me/connections/scrobble-servers': [
				{
					id: 's1',
					name: 'Koito',
					server_on: true,
					linked: false,
					scrobbling: false,
					confirmed: false,
					last_sent_at: null,
					problem: null,
					waiting: 0
				}
			]
		});
		await renderWithQuery(ProfileScrobbling, {});
		await page.getByRole('button', { name: 'Scrobble servers' }).click();
		const field = page.getByRole('textbox', { name: 'Koito API token' });
		await field.fill('tok');
		expect(hasUnsavedSettings()).toBe(true);

		confirmLeave(() => {});
		unsavedLeave.confirm();
		expect(hasUnsavedSettings()).toBe(false);
		await expect.element(field).toHaveValue('');
	});
});

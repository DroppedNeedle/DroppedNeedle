import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { problemKey } from '$lib/features/health/queries/problems.svelte';
import { fakeApi, type FakeRoutes } from '$lib/test/api';

// The setup checklist's reads, which these tests are not about.
const waits = () => new Promise<never>(() => {});
const CHECKLIST_WAITS: FakeRoutes = {
	'GET /api/v3/settings/library': waits,
	'GET /api/v3/library/scan/runs/history': waits,
	'GET /api/v3/settings/download-client/config': waits,
	'GET /api/v3/acquire/slskd/status': waits,
	'GET /api/v3/settings/download-clients/sabnzbd': waits,
	'GET /api/v3/settings/download-clients/nzbget': waits,
	'GET /api/v3/settings/download-clients/deemix': waits,
	'GET /api/v3/home/integration-status': waits
};
import { renderWithQuery } from '$lib/test/render';
import SettingsHealth from './SettingsHealth.svelte';

describe('the Health tab', () => {
	beforeEach(() =>
		authStore.setUser(
			toAuthUser({
				id: 'admin-1',
				display_name: 'Ada',
				role: 'admin',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'Ada'
			})
		)
	);
	afterEach(() => authStore.clear());

	it('says nothing is wrong when the list is empty', async () => {
		fakeApi({
			...CHECKLIST_WAITS,
			'GET /api/v3/admin/problems': { checked_at: Date.now(), problems: [] }
		});
		await renderWithQuery(SettingsHealth, {});

		await expect.element(page.getByText('Nothing is wrong.')).toBeInTheDocument();
	});

	it('puts a broken row under Needs you with its fix', async () => {
		fakeApi({
			...CHECKLIST_WAITS,
			'GET /api/v3/admin/problems': {
				checked_at: Date.now(),
				problems: [
					{
						kind: 'publish_needs_attention',
						severity: 'broken',
						subject: null,
						count: 2,
						since_at: null,
						accept_folder: null,
						stale: false
					}
				]
			}
		});
		await renderWithQuery(SettingsHealth, {});

		await expect.element(page.getByRole('heading', { name: 'Needs you' })).toBeInTheDocument();
		await expect.element(page.getByText('2 file changes need you.')).toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Fix' }))
			.toHaveAttribute('href', expect.stringContaining('/library/management'));
	});

	it('puts a signed-out Deemix under Needs you with its fix', async () => {
		fakeApi({
			...CHECKLIST_WAITS,
			'GET /api/v3/admin/problems': {
				checked_at: Date.now(),
				problems: [
					{
						kind: 'download_client_not_signed_in',
						severity: 'broken',
						subject: 'deemix',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false
					}
				]
			}
		});
		await renderWithQuery(SettingsHealth, {});

		await expect.element(page.getByRole('heading', { name: 'Needs you' })).toBeInTheDocument();
		await expect
			.element(page.getByText("Deemix isn't signed in to Deezer. Sign in on Deemix's page."))
			.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Fix' }))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=sources#deemix'));
	});

	it('shows disk details and TMPDIR hint for a low temp disk with no Fix link', async () => {
		const MIB = 1024 * 1024;
		const GIB = 1024 * MIB;
		fakeApi({
			...CHECKLIST_WAITS,
			'GET /api/v3/admin/problems': {
				checked_at: Date.now(),
				problems: [
					{
						kind: 'disk_low',
						severity: 'warning',
						subject: 'temp',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false,
						disk: {
							path: '/tmp',
							free_bytes: 200 * MIB,
							total_bytes: GIB,
							filesystem: 'tmpfs'
						}
					}
				]
			}
		});
		await renderWithQuery(SettingsHealth, {});

		await expect.element(page.getByText('The temp disk is running low.')).toBeInTheDocument();
		await expect
			.element(page.getByText('/tmp · 200 MB free of 1.0 GB (tmpfs) · Set TMPDIR to move it.'))
			.toBeInTheDocument();
		await expect.element(page.getByRole('link', { name: 'Fix' })).not.toBeInTheDocument();
	});

	it('routes disk_low Fix links by folder role and omits unknown filesystem kind', async () => {
		const MIB = 1024 * 1024;
		const GIB = 1024 * MIB;
		fakeApi({
			...CHECKLIST_WAITS,
			'GET /api/v3/admin/problems': {
				checked_at: Date.now(),
				problems: [
					{
						kind: 'disk_low',
						severity: 'warning',
						subject: 'data',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false,
						disk: {
							path: '/app/cache',
							free_bytes: 900 * MIB,
							total_bytes: 100 * GIB,
							filesystem: 'ext4'
						}
					},
					{
						kind: 'disk_low',
						severity: 'warning',
						subject: 'library',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false,
						disk: {
							path: '/music',
							free_bytes: 500 * MIB,
							total_bytes: 50 * GIB,
							filesystem: 'other'
						}
					},
					{
						kind: 'disk_low',
						severity: 'warning',
						subject: 'recycle_bin',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false,
						disk: {
							path: '/trash',
							free_bytes: 500 * MIB,
							total_bytes: 10 * GIB,
							filesystem: 'ext4'
						}
					},
					{
						kind: 'disk_low',
						severity: 'warning',
						subject: 'downloads',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false,
						disk: {
							path: '/downloads',
							free_bytes: 500 * MIB,
							total_bytes: 10 * GIB,
							filesystem: 'ext4'
						}
					}
				]
			}
		});
		await renderWithQuery(SettingsHealth, {});

		await expect
			.element(page.getByText('/app/cache · 900 MB free of 100 GB (ext4)'))
			.toBeInTheDocument();
		await expect.element(page.getByText('/music · 500 MB free of 50 GB')).toBeInTheDocument();

		const links = page.getByRole('link', { name: 'Fix' });
		await expect
			.element(links.nth(0))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=backups'));
		await expect
			.element(links.nth(1))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=library'));
		await expect
			.element(links.nth(2))
			.toHaveAttribute('href', expect.stringContaining('/library/management'));
		await expect
			.element(links.nth(3))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=sources'));
	});

	it('renders two low library disks on separate paths and shows disk could_not_check path', async () => {
		const MIB = 1024 * 1024;
		const GIB = 1024 * MIB;
		fakeApi({
			...CHECKLIST_WAITS,
			'GET /api/v3/admin/problems': {
				checked_at: Date.now(),
				problems: [
					{
						kind: 'disk_low',
						severity: 'warning',
						subject: 'library',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false,
						disk: {
							path: '/music/a',
							free_bytes: 400 * MIB,
							total_bytes: 20 * GIB,
							filesystem: 'ext4'
						}
					},
					{
						kind: 'disk_low',
						severity: 'warning',
						subject: 'library',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false,
						disk: {
							path: '/music/b',
							free_bytes: 300 * MIB,
							total_bytes: 20 * GIB,
							filesystem: 'nfs'
						}
					},
					{
						kind: 'could_not_check',
						severity: 'warning',
						subject: 'library',
						count: 1,
						since_at: null,
						accept_folder: null,
						stale: false,
						disk: {
							path: '/data/music',
							free_bytes: null,
							total_bytes: null,
							filesystem: 'unknown'
						}
					}
				]
			}
		});
		await renderWithQuery(SettingsHealth, {});

		await expect
			.element(page.getByText('/music/a · 400 MB free of 20 GB (ext4)'))
			.toBeInTheDocument();
		await expect
			.element(page.getByText('/music/b · 300 MB free of 20 GB (nfs)'))
			.toBeInTheDocument();
		await expect.element(page.getByText("A library disk couldn't be checked.")).toBeInTheDocument();
		await expect.element(page.getByText('/data/music', { exact: true })).toBeInTheDocument();
	});

	it('marks current problems seen and uses singular grammar for one broken problem', async () => {
		authStore.setUser(
			toAuthUser({
				id: 'admin-health-seen',
				display_name: 'Ada',
				role: 'admin',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'Ada'
			})
		);
		const problem = {
			kind: 'download_client_not_signed_in' as const,
			severity: 'broken' as const,
			subject: 'deemix',
			count: 1,
			since_at: null,
			accept_folder: null,
			stale: false
		};
		fakeApi({
			...CHECKLIST_WAITS,
			'GET /api/v3/admin/problems': { checked_at: Date.now(), problems: [problem] }
		});
		await renderWithQuery(SettingsHealth, {});

		await expect
			.element(page.getByText("Deemix isn't signed in to Deezer. Sign in on Deemix's page."))
			.toBeVisible();
		await expect.element(page.getByText('1 needs you')).toBeVisible();
		await expect
			.poll(() => localStorage.getItem('droppedneedle_health_seen:admin-health-seen'))
			.toBe(JSON.stringify([problemKey(problem)]));
	});
});

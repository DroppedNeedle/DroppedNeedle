import { page, userEvent } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { cleanup } from 'vitest-browser-svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { ProblemsQueryKeyFactory } from '$lib/queries/featureKeys';
import { problemKey } from '$lib/features/health/queries/problems.svelte';
import ServiceHealthIndicator from './ServiceHealthIndicator.svelte';

type Problems = RouteData<'GET /api/v3/admin/problems'>;
type Problem = Problems['problems'][number];
type Health = RouteData<'GET /api/v3/system/health'>;

function makeProblem(overrides: Partial<Problem> = {}): Problem {
	return {
		kind: 'audio_health_attention',
		severity: 'warning',
		subject: null,
		count: 16,
		since_at: null,
		accept_folder: null,
		stale: false,
		...overrides
	};
}

function problemsResponse(...problems: Problem[]): Problems {
	return { checked_at: 1_000, problems };
}

const degraded: Health = {
	degraded: [
		{
			service: 'musicbrainz',
			capability: 'metadata',
			severity: 'degraded',
			message: 'MusicBrainz is slow.',
			fallback: null,
			degraded_seconds: 5
		}
	]
};

describe('the header mark', () => {
	it('opens a loud CTA into a popover with New and Fix, then calms to a quiet Bell with focus kept', async () => {
		signInAs('admin', { id: 'admin-mark-calm' });
		const warning = makeProblem();
		fakeApi({
			'GET /api/v3/admin/problems': problemsResponse(warning),
			'GET /api/v3/system/health': { degraded: [] }
		});
		await renderWithQuery(ServiceHealthIndicator, { compact: true });

		const loud = page.getByRole('button', { name: '1 to look at' });
		await expect.element(loud).toBeVisible();
		await loud.click();

		const dialog = page.getByRole('dialog', { name: 'What is wrong' });
		await expect.element(dialog).toBeVisible();
		await expect.element(page.getByText('16 tracks need an audio health check.')).toBeVisible();
		await expect.element(page.getByText('New', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Fix' }))
			.toHaveAttribute('href', expect.stringContaining('/library/management?tab=audio-health'));
		await expect
			.element(page.getByRole('link', { name: 'See all problems' }))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=health'));
		await expect.element(loud).toHaveAttribute('aria-expanded', 'true');

		await userEvent.keyboard('{Escape}');
		await expect.element(dialog).not.toBeInTheDocument();
		const quiet = page.getByRole('button', { name: 'Health notifications: 1 worth a look' });
		await expect.element(quiet).toBeVisible();
		await expect.element(quiet).toHaveFocus();
		await expect.element(loud).not.toBeInTheDocument();
		await expect
			.poll(() => localStorage.getItem('droppedneedle_health_seen:admin-mark-calm'))
			.toBe(JSON.stringify([problemKey(warning)]));
	});

	it('stays quiet across reload and count drift, re-louds on new or returning problems', async () => {
		signInAs('admin', { id: 'admin-mark-drift' });
		let current = problemsResponse(makeProblem({ count: 16 }));
		fakeApi({
			'GET /api/v3/admin/problems': () => current,
			'GET /api/v3/system/health': { degraded: [] }
		});

		await renderWithQuery(ServiceHealthIndicator, {});
		await page.getByRole('button', { name: '1 to look at' }).click();
		await expect.element(page.getByRole('dialog', { name: 'What is wrong' })).toBeVisible();
		await page.getByRole('button', { name: '1 to look at' }).click();
		await expect
			.element(page.getByRole('button', { name: 'Health notifications: 1 worth a look' }))
			.toBeVisible();

		cleanup();
		const { client } = await renderWithQuery(ServiceHealthIndicator, {});
		await expect
			.element(page.getByRole('button', { name: 'Health notifications: 1 worth a look' }))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: '1 to look at' }))
			.not.toBeInTheDocument();

		for (const [checkedAt, count] of [
			[2_000, 17],
			[3_000, 15]
		] as const) {
			current = { checked_at: checkedAt, problems: [makeProblem({ count })] };
			await client.refetchQueries({ queryKey: ProblemsQueryKeyFactory.list() });
			await expect
				.element(page.getByRole('button', { name: 'Health notifications: 1 worth a look' }))
				.toBeVisible();
		}

		const broken = makeProblem({
			kind: 'download_client_down',
			severity: 'broken',
			subject: 'slskd',
			count: 1
		});
		current = problemsResponse(broken, makeProblem({ count: 16 }));
		await client.refetchQueries({ queryKey: ProblemsQueryKeyFactory.list() });
		const loud = page.getByRole('button', { name: '1 needs you' });
		await expect.element(loud).toBeVisible();
		await loud.click();
		await expect.element(page.getByText("slskd isn't answering.")).toBeVisible();
		await expect.element(page.getByText('New', { exact: true })).toBeVisible();
		const brokenRow = page.getByRole('listitem').filter({ hasText: "slskd isn't answering." });
		await expect
			.element(brokenRow.getByRole('link', { name: 'Fix' }))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=sources#slskd'));
		await userEvent.keyboard('{Escape}');
		await expect
			.element(
				page.getByRole('button', { name: 'Health notifications: 1 needs you, 1 worth a look' })
			)
			.toBeVisible();

		current = problemsResponse();
		await client.refetchQueries({ queryKey: ProblemsQueryKeyFactory.list() });
		await expect
			.poll(() => localStorage.getItem('droppedneedle_health_seen:admin-mark-drift'))
			.toBe('[]');
		expect(page.getByRole('button').all()).toHaveLength(0);

		current = problemsResponse(makeProblem({ count: 16 }));
		await client.refetchQueries({ queryKey: ProblemsQueryKeyFactory.list() });
		await expect.element(page.getByRole('button', { name: '1 to look at' })).toBeVisible();
	});

	it('starts info-only problems quiet and hides the mark when healthy', async () => {
		signInAs('admin', { id: 'admin-mark-info' });
		let current = problemsResponse(
			makeProblem({
				kind: 'provider_degraded',
				severity: 'info',
				subject: 'musicbrainz',
				count: 1
			})
		);
		fakeApi({
			'GET /api/v3/admin/problems': () => current,
			'GET /api/v3/system/health': { degraded: [] }
		});
		const { client } = await renderWithQuery(ServiceHealthIndicator, {});

		const quiet = page.getByRole('button', {
			name: 'Health notifications: 1 for your information'
		});
		await expect.element(quiet).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /needs you|to look at/ }))
			.not.toBeInTheDocument();
		await quiet.click();
		await expect.element(page.getByText("MusicBrainz isn't answering.")).toBeVisible();
		await expect.element(page.getByText('Info', { exact: true })).toBeVisible();
		await expect.element(page.getByText('New', { exact: true })).toBeVisible();
		await userEvent.keyboard('{Escape}');

		current = problemsResponse();
		await client.refetchQueries({ queryKey: ProblemsQueryKeyFactory.list() });
		await expect
			.element(page.getByRole('button', { name: /Health notifications/ }))
			.not.toBeInTheDocument();
		expect(page.getByRole('button').all()).toHaveLength(0);
	});

	it('shows an overflow row past three problems', async () => {
		signInAs('admin', { id: 'admin-mark-overflow' });
		const disk = (subject: string, path: string) =>
			makeProblem({
				kind: 'disk_low',
				severity: 'warning',
				subject,
				count: 1,
				disk: { path, filesystem: 'ext4' }
			});
		let current = problemsResponse(
			disk('library', '/music'),
			disk('downloads', '/downloads'),
			disk('recycle_bin', '/trash'),
			disk('import_folder', '/imports')
		);
		fakeApi({
			'GET /api/v3/admin/problems': () => current,
			'GET /api/v3/system/health': { degraded: [] }
		});
		const { client } = await renderWithQuery(ServiceHealthIndicator, {});

		await page.getByRole('button', { name: '4 to look at' }).click();
		await expect.element(page.getByRole('dialog', { name: 'What is wrong' })).toBeVisible();
		await expect.element(page.getByText('1 more problem', { exact: true })).toBeVisible();

		current = problemsResponse(
			disk('library', '/music'),
			disk('downloads', '/downloads'),
			disk('recycle_bin', '/trash'),
			disk('import_folder', '/imports'),
			disk('temp', '/tmp')
		);
		await client.refetchQueries({ queryKey: ProblemsQueryKeyFactory.list() });
		await expect.element(page.getByText('2 more problems', { exact: true })).toBeVisible();
		await userEvent.keyboard('{Escape}');
	});

	it('keeps the trigger pinned while open, then re-louds for a problem that arrives', async () => {
		signInAs('admin', { id: 'admin-mark-arrival' });
		let current = problemsResponse(makeProblem());
		fakeApi({
			'GET /api/v3/admin/problems': () => current,
			'GET /api/v3/system/health': { degraded: [] }
		});
		const { client } = await renderWithQuery(ServiceHealthIndicator, {});

		const loud = page.getByRole('button', { name: '1 to look at' });
		await loud.click();
		await expect.element(page.getByRole('dialog', { name: 'What is wrong' })).toBeVisible();
		await expect.element(loud).toHaveAttribute('aria-expanded', 'true');

		current = problemsResponse(
			makeProblem({
				kind: 'download_client_down',
				severity: 'broken',
				subject: 'slskd',
				count: 1
			}),
			makeProblem()
		);
		await client.refetchQueries({ queryKey: ProblemsQueryKeyFactory.list() });
		await expect.element(page.getByText("slskd isn't answering.")).toBeVisible();
		await expect.element(loud).toHaveAttribute('aria-expanded', 'true');
		await expect.element(page.getByRole('button', { name: '1 needs you' })).not.toBeInTheDocument();

		await userEvent.keyboard('{Escape}');
		await expect.element(page.getByRole('button', { name: '1 needs you' })).toBeVisible();
	});

	it('shows a plain user only the outside services', async () => {
		signInAs('user');
		const api = fakeApi({ 'GET /api/v3/system/health': degraded });
		await renderWithQuery(ServiceHealthIndicator, {});

		await expect
			.element(page.getByRole('button', { name: 'Service status: 1 degraded' }))
			.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: /Health notifications/ }))
			.not.toBeInTheDocument();
		await expect.element(page.getByText('need you')).not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/admin/problems')).toHaveLength(0);
	});
});

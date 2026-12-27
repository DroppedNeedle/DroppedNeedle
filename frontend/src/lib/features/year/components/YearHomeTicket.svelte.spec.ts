import { page } from 'vitest/browser';
import '../../../../app.css';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import YearHomeTicket from './YearHomeTicket.svelte';

type Years = RouteData<'GET /api/v3/me/year-in-review'>;

function setClock(year: number, month: number, day: number, hour = 12, minute = 0) {
	vi.useFakeTimers({ toFake: ['Date'] });
	vi.setSystemTime(new Date(year, month - 1, day, hour, minute, 0));
}

type YearEntryInput = Omit<Years['years'][number], 'listened_ms' | 'includes_listens'> &
	Partial<Pick<Years['years'][number], 'listened_ms' | 'includes_listens'>>;

function yearsPayload(entries: YearEntryInput[]): Years {
	return {
		zone: 'Europe/London',
		years: entries.map((entry) => ({
			listened_ms: 0,
			includes_listens: false,
			...entry
		})),
		has_imported_listens: false,
		listens_enabled: false
	};
}

beforeEach(() => {
	localStorage.clear();
	signInAs('user', { id: 'user-1' });
});

afterEach(() => {
	vi.useRealTimers();
	localStorage.clear();
});

describe('the seasonal year-in-review ticket on Home', () => {
	it('stays hidden and skips the years request on 30 November', async () => {
		setClock(2026, 11, 30, 23, 59);
		const api = fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([
				{ year: 2026, plays: 240, state: 'in_progress' }
			])
		});

		await renderWithQuery(YearHomeTicket, {});

		await expect
			.element(page.getByRole('link', { name: /your year is ready/i }))
			.not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/me/year-in-review')).toHaveLength(0);
	});

	it('shows on 1 December and links to /your-year', async () => {
		setClock(2026, 12, 1, 0, 5);
		fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([
				{ year: 2026, plays: 240, state: 'in_progress' }
			])
		});

		await renderWithQuery(YearHomeTicket, {});

		const link = page.getByRole('link', { name: /2026.*your year is ready/i });
		await expect.element(link).toBeVisible();
		await expect.element(link).toHaveAttribute('href', '/your-year');
		const dismiss = page.getByRole('button', { name: 'Dismiss 2026 year in review' });
		await expect.element(dismiss).toBeVisible();
		expect(link.element().contains(dismiss.element())).toBe(false);
	});

	it('shows on 31 December and links to /your-year', async () => {
		setClock(2026, 12, 31, 23, 55);
		fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([
				{ year: 2026, plays: 410, state: 'in_progress' }
			])
		});

		await renderWithQuery(YearHomeTicket, {});

		const link = page.getByRole('link', { name: /2026.*your year is ready/i });
		await expect.element(link).toBeVisible();
		await expect.element(link).toHaveAttribute('href', '/your-year');
	});

	it('shows on 1 January for the year that just finished and links to /your-year/<prev>', async () => {
		setClock(2027, 1, 1, 0, 5);
		fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([
				{ year: 2027, plays: 2, state: 'too_few_plays' },
				{ year: 2026, plays: 520, state: 'complete' }
			])
		});

		await renderWithQuery(YearHomeTicket, {});

		const link = page.getByRole('link', { name: /2026.*your year is ready/i });
		await expect.element(link).toBeVisible();
		await expect.element(link).toHaveAttribute('href', '/your-year/2026');
	});

	it('shows on 15 January for the previous year and links to /your-year/<prev>', async () => {
		setClock(2027, 1, 15, 23, 59);
		fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([
				{ year: 2027, plays: 18, state: 'too_few_plays' },
				{ year: 2026, plays: 520, state: 'complete' }
			])
		});

		await renderWithQuery(YearHomeTicket, {});

		const link = page.getByRole('link', { name: /2026.*your year is ready/i });
		await expect.element(link).toBeVisible();
		await expect.element(link).toHaveAttribute('href', '/your-year/2026');
	});

	it('stays hidden and skips the years request on 16 January', async () => {
		setClock(2027, 1, 16, 0, 1);
		const api = fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([{ year: 2026, plays: 520, state: 'complete' }])
		});

		await renderWithQuery(YearHomeTicket, {});

		await expect
			.element(page.getByRole('link', { name: /your year is ready/i }))
			.not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/me/year-in-review')).toHaveLength(0);
	});

	it('stays hidden when the target year has too few plays', async () => {
		setClock(2026, 12, 10);
		const api = fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([
				{ year: 2026, plays: 12, state: 'too_few_plays' },
				{ year: 2025, plays: 900, state: 'complete' }
			])
		});

		await renderWithQuery(YearHomeTicket, {});

		await expect.poll(() => api.calls('GET /api/v3/me/year-in-review').length).toBe(1);
		await expect
			.element(page.getByRole('link', { name: /your year is ready/i }))
			.not.toBeInTheDocument();
	});

	it('stays hidden when the target year is missing from the response', async () => {
		setClock(2027, 1, 5);
		const api = fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([
				{ year: 2027, plays: 50, state: 'in_progress' }
			])
		});

		await renderWithQuery(YearHomeTicket, {});

		await expect.poll(() => api.calls('GET /api/v3/me/year-in-review').length).toBe(1);
		await expect
			.element(page.getByRole('link', { name: /your year is ready/i }))
			.not.toBeInTheDocument();
	});

	it('persists dismissal per user and year without hiding another year or another user', async () => {
		setClock(2026, 12, 12);
		const api = fakeApi({
			'GET /api/v3/me/year-in-review': yearsPayload([
				{ year: 2027, plays: 300, state: 'in_progress' },
				{ year: 2026, plays: 400, state: 'in_progress' }
			])
		});

		const first = await renderWithQuery(YearHomeTicket, {});
		const dismiss = page.getByRole('button', { name: 'Dismiss 2026 year in review' });
		await expect.element(dismiss).toBeVisible();
		await dismiss.click();

		await expect
			.element(page.getByRole('link', { name: /2026.*your year is ready/i }))
			.not.toBeInTheDocument();
		first.unmount();

		// Remounting for the same user and year keeps it hidden with no new request.
		const callsAfterDismiss = api.calls('GET /api/v3/me/year-in-review').length;
		const remount = await renderWithQuery(YearHomeTicket, {});
		await expect
			.element(page.getByRole('link', { name: /2026.*your year is ready/i }))
			.not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/me/year-in-review')).toHaveLength(callsAfterDismiss);
		remount.unmount();

		// Next year shows again for the same user.
		setClock(2027, 12, 12);
		const nextYear = await renderWithQuery(YearHomeTicket, {});
		await expect
			.element(page.getByRole('link', { name: /2027.*your year is ready/i }))
			.toBeVisible();
		nextYear.unmount();

		// Another user still sees 2026.
		setClock(2026, 12, 12);
		signInAs('user', { id: 'user-2' });
		await renderWithQuery(YearHomeTicket, {});
		await expect
			.element(page.getByRole('link', { name: /2026.*your year is ready/i }))
			.toBeVisible();
	});
});

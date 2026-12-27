import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { cleanup } from 'vitest-browser-svelte';
import { renderWithQuery } from '$lib/test/render';

import Login from './+page.svelte';

const providers = {
	local: false,
	plex: true,
	jellyfin: false,
	oidc: false,
	oidc_auto_redirect: false,
	min_password_length: 8
};

afterEach(() => {
	vi.useRealTimers();
});

describe('signing in with Plex while requests are limited', () => {
	it('rides out a 429: keeps polling through one, and says to wait when the start is limited', async () => {
		{
			// Keeps polling through a 429 on a poll.
			vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
			const openSpy = vi.fn();
			vi.stubGlobal('open', openSpy);
			let polls = 0;
			fakeApi({
				'GET /api/v3/auth/providers': providers,
				'POST /api/v3/auth/plex/start': {
					pin_id: 1,
					pin_secret: 'secret',
					authorize_url: 'https://plex.test/auth'
				},
				'POST /api/v3/auth/plex/poll/login': () => {
					polls += 1;
					return polls === 1
						? apiError(429, 'RATE_LIMITED', 'Too many requests')
						: { completed: false, user: null, token: null };
				}
			});
			await renderWithQuery(Login, {});

			await page.getByRole('button', { name: /plex/i }).last().click();
			await expect.poll(() => openSpy.mock.calls.length).toBe(1);
			expect(openSpy).toHaveBeenCalledWith(
				'https://plex.test/auth',
				'_blank',
				'width=800,height=600,noopener,noreferrer'
			);

			await vi.advanceTimersByTimeAsync(2000);
			await expect.poll(() => polls).toBe(1);
			await vi.advanceTimersByTimeAsync(2000);
			await expect.poll(() => polls).toBeGreaterThanOrEqual(2);
			await expect.element(page.getByText('Plex access denied')).not.toBeInTheDocument();
			await expect.element(page.getByText('Waiting for Plex')).toBeInTheDocument();
			vi.useRealTimers();
		}

		{
			// Says to wait when the start is limited.
			cleanup();
			fakeApi({
				'GET /api/v3/auth/providers': providers,
				'POST /api/v3/auth/plex/start': apiError(429, 'RATE_LIMITED', 'Too many requests')
			});
			await renderWithQuery(Login, {});

			await page.getByRole('button', { name: /plex/i }).last().click();

			await expect
				.element(page.getByText('Too many attempts. Wait a moment and try again.'))
				.toBeInTheDocument();
		}
	});
});

describe('signing in with Plex while first-admin setup is required', () => {
	const setupRequired = 'Finish first-admin setup with the code from the server log';

	it('shows the server message when the start is refused', async () => {
		fakeApi({
			'GET /api/v3/auth/providers': providers,
			'POST /api/v3/auth/plex/start': apiError(403, 'FORBIDDEN', setupRequired)
		});
		await renderWithQuery(Login, {});

		await page.getByRole('button', { name: /plex/i }).last().click();

		await expect.element(page.getByText(setupRequired)).toBeVisible();
		await expect.element(page.getByText('Plex login unavailable')).not.toBeInTheDocument();
	});

	it('shows the server message when the poll is refused', async () => {
		vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
		const openSpy = vi.fn();
		vi.stubGlobal('open', openSpy);
		fakeApi({
			'GET /api/v3/auth/providers': providers,
			'POST /api/v3/auth/plex/start': {
				pin_id: 1,
				pin_secret: 'secret',
				authorize_url: 'https://plex.test/auth'
			},
			'POST /api/v3/auth/plex/poll/login': apiError(403, 'FORBIDDEN', setupRequired)
		});
		await renderWithQuery(Login, {});

		await page.getByRole('button', { name: /plex/i }).last().click();
		await expect.poll(() => openSpy.mock.calls.length).toBe(1);
		await vi.advanceTimersByTimeAsync(2000);

		await expect.element(page.getByText(setupRequired)).toBeVisible();
		await expect.element(page.getByText('Plex access denied')).not.toBeInTheDocument();
	});
});

describe('Plex sign-in cancellation and timeout', () => {
	it('offers a fallback sign-in link and Cancel button while waiting, and stops after 60 attempts', async () => {
		vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
		const openSpy = vi.fn();
		vi.stubGlobal('open', openSpy);
		let polls = 0;
		fakeApi({
			'GET /api/v3/auth/providers': providers,
			'POST /api/v3/auth/plex/start': {
				pin_id: 2,
				pin_secret: 'secret',
				authorize_url: 'https://plex.test/auth'
			},
			'POST /api/v3/auth/plex/poll/login': () => {
				polls += 1;
				return { completed: false, user: null, token: null };
			}
		});
		await renderWithQuery(Login, {});

		await page.getByRole('button', { name: /plex/i }).last().click();
		await expect.poll(() => openSpy.mock.calls.length).toBe(1);

		const fallback = page.getByRole('link', { name: 'Open sign-in page' });
		await expect.element(fallback).toHaveAttribute('href', 'https://plex.test/auth');

		await page.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(page.getByRole('button', { name: 'Cancel' })).not.toBeInTheDocument();

		// Restart and let it exceed 60 poll attempts.
		await page.getByRole('button', { name: /plex/i }).last().click();
		await expect.poll(() => openSpy.mock.calls.length).toBe(2);
		await vi.advanceTimersByTimeAsync(2000 * 61);

		await expect.element(page.getByText('Plex sign-in timed out. Try again.')).toBeVisible();
		expect(polls).toBe(60);
	});

	it('does not open a popup or start polling if cancelled while plex/start is in flight', async () => {
		vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
		const openSpy = vi.fn();
		vi.stubGlobal('open', openSpy);
		let resolveStart!: (value: {
			pin_id: number;
			pin_secret: string;
			authorize_url: string;
		}) => void;
		let polls = 0;
		fakeApi({
			'GET /api/v3/auth/providers': providers,
			'POST /api/v3/auth/plex/start': () =>
				new Promise((resolve) => {
					resolveStart = resolve;
				}),
			'POST /api/v3/auth/plex/poll/login': () => {
				polls += 1;
				return { completed: false, user: null, token: null };
			}
		});
		await renderWithQuery(Login, {});

		await page.getByRole('button', { name: /plex/i }).last().click();
		await expect.element(page.getByRole('button', { name: 'Cancel' })).toBeVisible();

		await page.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(page.getByRole('button', { name: 'Cancel' })).not.toBeInTheDocument();

		// Late resolution from the cancelled start request must be ignored.
		resolveStart({
			pin_id: 99,
			pin_secret: 'late-secret',
			authorize_url: 'https://plex.test/late-auth'
		});
		await vi.advanceTimersByTimeAsync(2000 * 3);

		expect(openSpy).not.toHaveBeenCalled();
		expect(polls).toBe(0);
	});
});

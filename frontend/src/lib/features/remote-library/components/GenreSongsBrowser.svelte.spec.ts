import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { renderWithQuery } from '$lib/test/render';
import GenreSongsBrowser, { type BrowseTrack } from './GenreSongsBrowser.svelte';

function makeTracks(prefix: string, count: number, start = 1): BrowseTrack[] {
	return Array.from({ length: count }, (_, i) => ({
		id: `${prefix}-${start + i}`,
		title: `${prefix} Track ${start + i}`,
		artist_name: `${prefix} Artist`,
		album_name: `${prefix} Album`,
		duration_seconds: 180
	}));
}

describe('GenreSongsBrowser', () => {
	it('aborts the superseded genre request and ignores out-of-order late responses', async () => {
		const signals: (AbortSignal | undefined)[] = [];
		const gates = new Map<string, ReturnType<typeof Promise.withResolvers<BrowseTrack[]>>>();
		const fetchSongs = vi.fn(
			(genres: string[], _limit: number, _offset: number, signal?: AbortSignal) => {
				signals.push(signal);
				const gate = Promise.withResolvers<BrowseTrack[]>();
				gates.set(genres.join(','), gate);
				return gate.promise;
			}
		);

		await renderWithQuery(GenreSongsBrowser, {
			genres: ['Rock', 'Jazz'],
			fetchSongs,
			buildQueue: () => []
		});

		await page.getByRole('button', { name: 'Rock', exact: true }).click();
		await vi.waitFor(() => expect(gates.has('Rock')).toBe(true));

		// Re-clicking the already-loading genre in single-select mode must be a no-op.
		await page.getByRole('button', { name: 'Rock', exact: true }).click();
		expect(fetchSongs).toHaveBeenCalledTimes(1);
		expect(signals[0]?.aborted).toBe(false);

		// Clicking Jazz while Rock is still loading must stay enabled and abort Rock immediately.
		await page.getByRole('button', { name: 'Jazz', exact: true }).click();
		await vi.waitFor(() => expect(gates.has('Jazz')).toBe(true));
		expect(signals[0]?.aborted).toBe(true);
		expect(signals[1]?.aborted).toBe(false);

		// Resolve Jazz first, then resolve stale Rock late (simulating a callback that ignores abort).
		gates.get('Jazz')!.resolve(makeTracks('Jazz', 2));
		await expect.element(page.getByText('Jazz Track 1')).toBeVisible();

		gates.get('Rock')!.resolve(makeTracks('Rock', 2));
		await Promise.resolve();
		await Promise.resolve();

		await expect.element(page.getByText('Jazz Track 1')).toBeVisible();
		await expect.element(page.getByText('Rock Track 1')).not.toBeInTheDocument();
	});

	it('prevents double-click pagination skips, keeps page 1 on page-2 error, and retries the same offset', async () => {
		const page2Gate = Promise.withResolvers<BrowseTrack[]>();
		let page2Attempt = 0;
		const calls: { genres: string[]; limit: number; offset: number }[] = [];
		const fetchSongs = vi.fn(
			async (genres: string[], limit: number, offset: number): Promise<BrowseTrack[]> => {
				calls.push({ genres, limit, offset });
				if (offset === 0) return makeTracks('Rock', 50, 1);
				page2Attempt += 1;
				if (page2Attempt === 1) return await page2Gate.promise;
				return makeTracks('Rock', 10, 51);
			}
		);

		await renderWithQuery(GenreSongsBrowser, {
			genres: ['Rock'],
			fetchSongs,
			buildQueue: () => []
		});

		await page.getByRole('button', { name: 'Rock', exact: true }).click();
		await expect.element(page.getByText('Rock Track 1', { exact: true })).toBeVisible();
		const showMore = page.getByRole('button', { name: 'Show more' });
		await expect.element(showMore).toBeVisible();

		// Fire two clicks synchronously before page 2 settles.
		const buttonEl = showMore.element() as HTMLButtonElement;
		buttonEl.click();
		buttonEl.click();

		await vi.waitFor(() => expect(calls).toHaveLength(2));
		expect(calls).toHaveLength(2);
		expect(calls[1]).toEqual({ genres: ['Rock'], limit: 50, offset: 50 });

		// Fail page 2: page-1 rows stay visible, alert shows, and retry asks for offset 50 again.
		page2Gate.reject(new Error('Remote server timed out'));
		const alert = page.getByRole('alert');
		await expect.element(alert).toBeVisible();
		await expect.element(alert).toHaveTextContent('Remote server timed out');
		await expect.element(page.getByText('Rock Track 1', { exact: true })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Show more' })).not.toBeInTheDocument();

		await alert.getByRole('button', { name: 'Try again' }).click();
		await expect.element(page.getByText('Rock Track 51', { exact: true })).toBeVisible();
		expect(calls[2]).toEqual({ genres: ['Rock'], limit: 50, offset: 50 });
		await expect.element(page.getByRole('alert')).not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Show more' })).not.toBeInTheDocument();
	});

	it('shows an error alert instead of the empty message on page-1 failure and aborts on unmount', async () => {
		let capturedSignal: AbortSignal | undefined;
		let attempt = 0;
		const fetchSongs = vi.fn(
			async (
				_genres: string[],
				_limit: number,
				_offset: number,
				signal?: AbortSignal
			): Promise<BrowseTrack[]> => {
				attempt += 1;
				capturedSignal = signal;
				if (attempt === 1) throw new Error('Plex unavailable');
				return await new Promise<BrowseTrack[]>(() => undefined);
			}
		);

		const view = await renderWithQuery(GenreSongsBrowser, {
			genres: ['Rock'],
			fetchSongs,
			buildQueue: () => []
		});

		await page.getByRole('button', { name: 'Rock', exact: true }).click();
		const alert = page.getByRole('alert');
		await expect.element(alert).toBeVisible();
		await expect.element(alert).toHaveTextContent('Plex unavailable');
		await expect.element(page.getByText(/No songs found/)).not.toBeInTheDocument();

		await alert.getByRole('button', { name: 'Try again' }).click();
		await vi.waitFor(() => expect(attempt).toBe(2));
		expect(capturedSignal?.aborted).toBe(false);

		view.unmount();
		expect(capturedSignal?.aborted).toBe(true);
	});
});

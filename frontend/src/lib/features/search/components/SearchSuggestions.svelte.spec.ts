import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { render } from 'vitest-browser-svelte';
import SearchSuggestionsTestHarness from './SearchSuggestionsTestHarness.svelte';
import type { SuggestResultV3 } from '$lib/features/search/queries/SearchV3Adapters';
import { authStore } from '$lib/stores/authStore.svelte';
import { clearPersistedQueryCache } from '$lib/queries/IndexedDbPersister.svelte';
import { queryClient } from '$lib/queries/QueryClient';

const mockRows: SuggestResultV3[] = [
	{
		kind: 'artist',
		id: 'artist-1',
		title: 'Muse',
		musicbrainz_id: 'mbid-artist-1',
		in_library: true,
		place: 'yours',
		requested: false,
		score: 95
	},
	{
		kind: 'album',
		id: 'album-1',
		title: 'Origin of Symmetry',
		artist: 'Muse',
		musicbrainz_id: 'mbid-album-1',
		in_library: true,
		place: 'yours',
		requested: false,
		score: 90
	}
];

function makeResponse(body: unknown, status = 200): Response {
	const json = JSON.stringify(body);
	return new Response(json, {
		status,
		headers: { 'Content-Type': 'application/json' }
	});
}

// The typeahead reads one endpoint now: any other request (the old v1
// suggest, the old local fan-out) fails the test outright.
function mockFetchSuccess(results: SuggestResultV3[] = mockRows) {
	return vi.fn().mockImplementation((input: RequestInfo | URL) => {
		const url = String(input);
		if (url.startsWith('/api/v3/search/suggest?')) {
			return Promise.resolve(makeResponse({ results, status: 'ok' }));
		}
		throw new Error(`Unexpected request: ${url}`);
	});
}

async function renderComponent(props: Record<string, unknown> = {}) {
	const options = {
		props: { query: '', onSearch: vi.fn(), onSelect: vi.fn(), ...props }
	};
	return await render(
		SearchSuggestionsTestHarness,
		options as unknown as Parameters<typeof render<typeof SearchSuggestionsTestHarness>>[1]
	);
}

describe('SearchSuggestions.svelte', () => {
	let originalFetch: typeof globalThis.fetch;

	beforeEach(async () => {
		originalFetch = globalThis.fetch;
		queryClient.clear();
		await clearPersistedQueryCache();
		authStore.setUser({
			id: 'suggest-user',
			display_name: 'Suggest User',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'suggest-user',
			username_display: 'Suggest User',
			providers: ['local']
		});
		vi.useFakeTimers({ shouldAdvanceTime: true });
	});

	afterEach(async () => {
		globalThis.fetch = originalFetch;
		queryClient.clear();
		await clearPersistedQueryCache();
		authStore.clear();
		vi.useRealTimers();
	});

	it('should debounce and only fire one fetch for rapid input', async () => {
		const fetchSpy = mockFetchSuccess();
		globalThis.fetch = fetchSpy;

		await renderComponent();
		// Only the test moves the clock while it types: on a busy machine
		// real time between two keystrokes can outlast the debounce.
		vi.useFakeTimers({ shouldAdvanceTime: false });

		const input = page.getByRole('combobox');
		await input.fill('m');
		await vi.advanceTimersByTimeAsync(100);
		await input.fill('mu');
		await vi.advanceTimersByTimeAsync(100);
		await input.fill('mus');
		await vi.advanceTimersByTimeAsync(400);

		await vi.waitFor(() => {
			const suggestionCalls = fetchSpy.mock.calls.filter(([input]) =>
				String(input).startsWith('/api/v3/search/suggest?')
			);
			expect(suggestionCalls).toHaveLength(1);
		});
	});

	it('should ignore stale responses when a newer request is pending', async () => {
		let callCount = 0;
		globalThis.fetch = vi.fn().mockImplementation((input: RequestInfo | URL) => {
			const url = String(input);
			if (!url.startsWith('/api/v3/search/suggest?')) {
				throw new Error(`Unexpected request: ${url}`);
			}
			callCount++;
			const currentCall = callCount;
			if (currentCall === 1) {
				return new Promise((resolve) =>
					setTimeout(
						() =>
							resolve(
								makeResponse({
									results: [
										{
											kind: 'artist' as const,
											id: 'stale-1',
											title: 'StaleResult',
											score: 50
										}
									],
									status: 'ok'
								})
							),
						300
					)
				);
			}
			return Promise.resolve(
				makeResponse({
					results: [
						{
							kind: 'artist' as const,
							id: 'fresh-1',
							title: 'FreshResult',
							score: 80
						}
					],
					status: 'ok'
				})
			);
		});

		await renderComponent();

		const input = page.getByRole('combobox');

		await input.fill('ab');
		await vi.advanceTimersByTimeAsync(310);

		await input.fill('abc');
		await vi.advanceTimersByTimeAsync(310);

		await vi.advanceTimersByTimeAsync(400);

		const stale = page.getByText('StaleResult');
		await expect.element(stale).not.toBeInTheDocument();

		const fresh = page.getByText('FreshResult');
		await expect.element(fresh).toBeInTheDocument();
	});

	it('pastes a link from the clipboard and searches it', async () => {
		globalThis.fetch = mockFetchSuccess();
		const link = 'https://music.apple.com/us/song/smells-like-teen-spirit/1440783625';
		vi.spyOn(navigator.clipboard, 'readText').mockResolvedValue(`  ${link}\n`);
		const onSearch = vi.fn();
		await renderComponent({ onSearch });

		await page.getByRole('button', { name: 'Paste a song link and search' }).click();

		await vi.waitFor(() => expect(onSearch).toHaveBeenCalledTimes(1));
		await expect.element(page.getByRole('combobox')).toHaveValue(link);
		await expect
			.element(page.getByRole('button', { name: 'Paste a song link and search' }))
			.not.toBeInTheDocument();
	});

	it('puts combobox ARIA attributes on the input and keeps View all results outside the listbox', async () => {
		globalThis.fetch = mockFetchSuccess();
		await renderComponent();

		const input = page.getByRole('combobox', { name: 'Search' });
		await expect.element(input).toHaveAttribute('role', 'combobox');
		await expect.element(input).toHaveAttribute('aria-haspopup', 'listbox');
		await expect.element(input).toHaveAttribute('aria-expanded', 'false');
		await expect.element(input).not.toHaveAttribute('aria-controls');

		await input.fill('mus');
		await vi.advanceTimersByTimeAsync(450);

		const listbox = page.getByRole('listbox');
		await expect.element(listbox).toBeVisible();
		await expect.element(listbox).toHaveAttribute('id', 'suggest-listbox');
		await expect.element(input).toHaveAttribute('aria-expanded', 'true');
		await expect.element(input).toHaveAttribute('aria-controls', 'suggest-listbox');
		await expect.element(listbox.getByRole('option', { name: /Origin of Symmetry/ })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'View all results' })).toBeVisible();
		await expect
			.element(listbox.getByRole('button', { name: 'View all results' }))
			.not.toBeInTheDocument();

		await userEvent.keyboard('{ArrowDown}');
		await expect.element(input).toHaveAttribute('aria-activedescendant', 'suggest-option-0');
	});

	it('clears aria-expanded and aria-controls when a search settles with zero results', async () => {
		globalThis.fetch = mockFetchSuccess([]);
		await renderComponent();

		const input = page.getByRole('combobox', { name: 'Search' });
		await input.fill('zz');
		await vi.advanceTimersByTimeAsync(250);

		await expect.element(input).toHaveAttribute('aria-expanded', 'false');
		await expect.element(input).not.toHaveAttribute('aria-controls');
		await expect.element(page.getByRole('listbox')).not.toBeInTheDocument();
	});
});

import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import LibraryAlbumCard from './LibraryAlbumCard.svelte';
import type { AlbumView } from '$lib/features/library/queries/types';

// Keep the image on its first source: the test has no server to answer it.
vi.mock('$lib/media/lazyImage', async (importOriginal) => ({
	...(await importOriginal<typeof import('$lib/media/lazyImage')>()),
	lazyImage: () => ({ destroy() {} }),
	resetLazyImage: () => {},
	swapEagerImage: () => {}
}));

// Local ids are UUID-shaped, so nothing may mistake one for a MusicBrainz id.
const LOCAL_ALBUM_ID = '2abe7c2d-339c-5b5c-8071-7e07a93a6ba6';

const album: AlbumView = {
	id: LOCAL_ALBUM_ID,
	title: 'OK Computer',
	artist_name: 'Radiohead',
	artist_id: 'artist-1',
	release_group_mbid: null,
	release_mbid: null,
	artist_mbid: null,
	identity_state: 'local_only',
	guess_contradicted: false,
	track_count: 12,
	total_duration_seconds: 3200,
	total_size_bytes: 1048576,
	format: 'flac',
	year: 1997,
	is_compilation: false,
	cover_available: true,
	art_missing: false,
	favorite: false,
	place: 'yours',
	date_added: 1,
	contribution_id: null,
	contribution_state: null
};

describe('LibraryAlbumCard.svelte', () => {
	it('asks for the preferred cover of linked and unlinked albums with art', async () => {
		const releaseGroup = 'b1392450-e666-3926-a536-22c65f834433';
		const linked = {
			...album,
			cover_available: false,
			release_group_mbid: releaseGroup,
			identity_state: 'linked'
		} as const;
		const cases: [AlbumView, string | null][] = [
			[album, `/api/v3/covers/album/${LOCAL_ALBUM_ID}?size=250`],
			[linked, `/api/v3/covers/album/${LOCAL_ALBUM_ID}?size=250`],
			[{ ...linked, art_missing: true }, null]
		];
		for (const [shown, source] of cases) {
			const view = await render(LibraryAlbumCard, { props: { album: shown } });
			const image = page.getByRole('img', { name: 'OK Computer' });
			if (source) {
				await expect.element(image).toHaveAttribute('data-src', source);
			} else {
				await expect.element(page.getByTestId('cover-placeholder')).toBeInTheDocument();
				await expect.element(image).not.toBeInTheDocument();
			}
			view.unmount();
		}
	});

	it('counts the songs they have of an album they have a part of', async () => {
		await render(LibraryAlbumCard, { props: { album: { ...album, mine_track_count: 9 } } });
		await expect.element(page.getByText('9 of 12 tracks')).toBeVisible();
	});

	it('says how many tracks a copy is missing and then opens that copy, not its release group', async () => {
		const releaseGroup = 'b1392450-e666-3926-a536-22c65f834433';
		const linked: AlbumView = {
			...album,
			release_group_mbid: releaseGroup,
			identity_state: 'linked'
		};
		const cases: [AlbumView, string, boolean][] = [
			[linked, `/album/${releaseGroup}`, false],
			[{ ...linked, unowned_count: 2 }, `/album/${LOCAL_ALBUM_ID}`, true]
		];
		for (const [shown, href, missing] of cases) {
			const view = await render(LibraryAlbumCard, { props: { album: shown } });
			await expect
				.element(page.getByRole('link', { name: 'Open OK Computer' }))
				.toHaveAttribute('href', href);
			const line = page.getByText('2 missing', { exact: true });
			if (missing) await expect.element(line).toBeVisible();
			else await expect.element(line).not.toBeInTheDocument();
			view.unmount();
		}
	});

	it('shows lossy bitrate on the format badge without overlapping Local-only on narrow cards', async () => {
		const lossyLocal: AlbumView = {
			...album,
			format: 'mp3',
			bit_rate: 320,
			identity_state: 'local_only'
		};
		const wrapper = document.createElement('div');
		wrapper.style.width = '128px';
		document.body.appendChild(wrapper);
		const view = await render(LibraryAlbumCard, {
			target: wrapper,
			props: { album: lossyLocal }
		});
		try {
			const formatBadge = page.getByText('MP3 320', { exact: true });
			const localBadge = page.getByText('Local-only', { exact: true });
			await expect.element(formatBadge).toBeVisible();
			await expect.element(localBadge).toBeVisible();

			const formatRect = formatBadge.element().getBoundingClientRect();
			const localRect = localBadge.element().getBoundingClientRect();
			const overlaps =
				formatRect.left < localRect.right &&
				formatRect.right > localRect.left &&
				formatRect.top < localRect.bottom &&
				formatRect.bottom > localRect.top;
			expect(overlaps).toBe(false);
		} finally {
			view.unmount();
			wrapper.remove();
		}
	});
});

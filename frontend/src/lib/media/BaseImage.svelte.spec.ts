import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import {
	bumpCoverPreferenceEpoch,
	bumpCoverRefresh,
	clearCoverRefresh
} from '$lib/media/coverRefresh.svelte';
import { COVER_VISUAL_SETTLE_MS } from '$lib/media/coverWarmCoordinator';
import { binaryReply, fakeApi, textReply } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import BaseImage from './BaseImage.svelte';

// Keep lazy images on their data-src attributes without firing network
// requests; an eager image loads through the real action.
vi.mock('$lib/media/lazyImage', async (importOriginal) => {
	const actual = await importOriginal<typeof import('$lib/media/lazyImage')>();
	return {
		...actual,
		lazyImage: (img: HTMLImageElement, options?: { eager?: boolean }) =>
			options?.eager ? actual.lazyImage(img, options) : { destroy() {} }
	};
});

// The site lets images load straight from their outside host.
vi.mock('$lib/features/profile/state/appearance.svelte', () => ({
	directRemoteImages: { current: true }
}));

const REMOTE_ALBUM_ID = 'al-4f8b92c7e1a03d651209ab';
const REMOTE_COVER_PATH = '/covers/remote/navidrome/al-4f8b92c7e1a03d651209ab';
const RELEASE_GROUP = 'b1392450-e666-3926-a536-22c65f834433';

describe('BaseImage', () => {
	beforeEach(() => {
		clearCoverRefresh();
	});

	it('renders a placeholder instead of a cover request when a non-UUID album or artist has no customUrl', async () => {
		fakeApi({});

		await renderWithQuery(BaseImage, {
			mbid: REMOTE_ALBUM_ID,
			alt: 'Remote Album',
			imageType: 'album'
		});
		await expect.element(page.getByRole('img', { name: 'Remote Album' })).not.toBeInTheDocument();

		await renderWithQuery(BaseImage, {
			mbid: REMOTE_ALBUM_ID,
			alt: 'Empty Custom',
			imageType: 'album',
			customUrl: ''
		});
		await expect.element(page.getByRole('img', { name: 'Empty Custom' })).not.toBeInTheDocument();

		await renderWithQuery(BaseImage, {
			mbid: REMOTE_ALBUM_ID,
			alt: 'Remote Artist',
			imageType: 'artist'
		});
		await expect.element(page.getByRole('img', { name: 'Remote Artist' })).not.toBeInTheDocument();
	});

	it('lets a 176 px box asked at 500 pick from candidates up to 500, sized to the box', async () => {
		fakeApi({});
		document.body.style.width = '176px';
		onTestFinished(() => {
			document.body.style.removeProperty('width');
		});
		// The cover has no server here, so its image may fail and leave the
		// page: note the srcset and sizes the image is given as they are set.
		const given: { srcset: string; sizes: string | null }[] = [];
		const watch = new MutationObserver((records) => {
			for (const { target } of records) {
				if (target instanceof HTMLImageElement && target.getAttribute('srcset')) {
					given.push({
						srcset: target.getAttribute('srcset') ?? '',
						sizes: target.getAttribute('sizes')
					});
				}
			}
		});
		watch.observe(document.body, { attributes: true, attributeFilter: ['srcset'], subtree: true });
		onTestFinished(() => watch.disconnect());

		await renderWithQuery(BaseImage, {
			mbid: RELEASE_GROUP,
			alt: 'Home Shelf Cover',
			imageType: 'album',
			size: 'full',
			requestSize: 500,
			lazy: false
		});

		const cover = (size: number) => `/api/v3/covers/release-group/${RELEASE_GROUP}?size=${size}`;
		await expect
			.poll(() => given)
			.toEqual([
				{ srcset: `${cover(250)} 250w, ${cover(375)} 375w, ${cover(500)} 500w`, sizes: '176px' }
			]);
	});

	it('uses customUrl without emitting a release-group srcset for a non-UUID mbid', async () => {
		fakeApi({});

		await renderWithQuery(BaseImage, {
			mbid: REMOTE_ALBUM_ID,
			alt: 'Navidrome Cover',
			imageType: 'album',
			customUrl: REMOTE_COVER_PATH,
			requestSize: 250,
			responsiveSizes: '250px'
		});

		const img = page.getByRole('img', { name: 'Navidrome Cover' });
		await expect
			.element(img)
			.toHaveAttribute('data-src', expect.stringContaining(REMOTE_COVER_PATH));
		await expect.element(img).not.toHaveAttribute('data-srcset');
	});

	it('falls back to the placeholder when a remoteUrl fails on a non-UUID mbid with no customUrl', async () => {
		fakeApi({});

		await renderWithQuery(BaseImage, {
			mbid: REMOTE_ALBUM_ID,
			alt: 'Broken Remote Cover',
			imageType: 'album',
			remoteUrl: 'https://example.invalid/cover.jpg'
		});

		const img = page.getByRole('img', { name: 'Broken Remote Cover' });
		await expect
			.element(img)
			.toHaveAttribute('data-src', expect.stringContaining('https://example.invalid/cover.jpg'));
		img.element().dispatchEvent(new Event('error'));

		await expect.element(img).not.toBeInTheDocument();
	});

	it('swaps a loaded priority cover to &_r=<token> in place without blanking via BLANK_GIF or opacity-0', async () => {
		fakeApi({});
		document.body.style.width = '300px';
		onTestFinished(() => {
			document.body.style.removeProperty('width');
		});

		const { container } = await renderWithQuery(BaseImage, {
			mbid: RELEASE_GROUP,
			alt: 'Priority Album Cover',
			imageType: 'album',
			size: 'full',
			requestSize: 500,
			priority: true
		});

		await vi.waitFor(() => {
			const el = container.querySelector('img');
			expect(el).not.toBeNull();
			expect(el?.getAttribute('src')).toContain(
				`/api/v3/covers/release-group/${RELEASE_GROUP}?size=500`
			);
		});

		const imgEl = container.querySelector('img') as HTMLImageElement;
		imgEl.dispatchEvent(new Event('load'));
		await vi.waitFor(() => expect(imgEl.classList.contains('opacity-0')).toBe(false));

		const observedSrcs: string[] = [];
		const observedOpacityZero: boolean[] = [];
		const observer = new MutationObserver(() => {
			observedSrcs.push(imgEl.getAttribute('src') ?? '');
			observedOpacityZero.push(imgEl.classList.contains('opacity-0'));
		});
		observer.observe(imgEl, { attributes: true, attributeFilter: ['src', 'srcset', 'class'] });
		onTestFinished(() => observer.disconnect());

		bumpCoverRefresh([RELEASE_GROUP], 'deadbeef1234');

		await vi.waitFor(() => {
			expect(imgEl.getAttribute('src')).toContain(
				`/api/v3/covers/release-group/${RELEASE_GROUP}?size=500&_r=deadbeef1234`
			);
		});
		const srcset = imgEl.getAttribute('srcset') ?? '';
		expect(srcset).toContain(`size=250&_r=deadbeef1234 250w`);
		expect(srcset).toContain(`size=375&_r=deadbeef1234 375w`);
		expect(srcset).toContain(`size=500&_r=deadbeef1234 500w`);
		expect(observedSrcs.every((src) => !src.startsWith('data:image/gif'))).toBe(true);
		expect(observedOpacityZero.every((hidden) => !hidden)).toBe(true);
		expect(imgEl.classList.contains('opacity-0')).toBe(false);
	});

	it('bypasses direct remoteUrl and uses the covers route with &_r=<token> after refresh', async () => {
		fakeApi({});

		await renderWithQuery(BaseImage, {
			mbid: RELEASE_GROUP,
			alt: 'Remote Override Cover',
			imageType: 'album',
			requestSize: 500,
			remoteUrl: 'https://cdn.example.invalid/old-cover.jpg'
		});

		const img = page.getByRole('img', { name: 'Remote Override Cover' });
		await expect
			.element(img)
			.toHaveAttribute(
				'data-src',
				expect.stringContaining('https://cdn.example.invalid/old-cover.jpg')
			);

		bumpCoverRefresh([RELEASE_GROUP], 'fresh99');

		await expect
			.element(page.getByRole('img', { name: 'Remote Override Cover' }))
			.toHaveAttribute(
				'data-src',
				expect.stringContaining(`/api/v3/covers/release-group/${RELEASE_GROUP}?size=500&_r=fresh99`)
			);
	});

	it('resets imgLoaded when navigating to a different mbid or across artMissing while keeping same-mbid refresh flash-free', async () => {
		const RELEASE_GROUP_B = 'c2492450-e666-3926-a536-22c65f834444';
		const RELEASE_GROUP_C = 'd3592450-e666-3926-a536-22c65f834455';
		fakeApi({});
		document.body.style.width = '300px';
		onTestFinished(() => {
			document.body.style.removeProperty('width');
		});

		const view = await renderWithQuery(BaseImage, {
			mbid: RELEASE_GROUP,
			alt: 'Album A',
			imageType: 'album',
			size: 'full',
			requestSize: 500,
			priority: true,
			available: true
		});

		await vi.waitFor(() => {
			const img = view.container.querySelector('img');
			expect(img?.getAttribute('src')).toContain(
				`/api/v3/covers/release-group/${RELEASE_GROUP}?size=500`
			);
		});
		const imgA = view.container.querySelector('img') as HTMLImageElement;
		imgA.dispatchEvent(new Event('load'));
		await vi.waitFor(() => expect(imgA.classList.contains('opacity-0')).toBe(false));

		// 1. Same-mbid refresh and preference-epoch bump both keep imgLoaded = true without blanking.
		bumpCoverRefresh([RELEASE_GROUP], 'same01');
		await vi.waitFor(() => {
			expect(imgA.getAttribute('src')).toContain(
				`/api/v3/covers/release-group/${RELEASE_GROUP}?size=500&_r=same01`
			);
		});
		expect(imgA.classList.contains('opacity-0')).toBe(false);

		bumpCoverPreferenceEpoch();
		await vi.waitFor(() => {
			expect(imgA.getAttribute('src')).toContain(
				`/api/v3/covers/release-group/${RELEASE_GROUP}?size=500&_r=same01&_p=1`
			);
		});
		expect(imgA.classList.contains('opacity-0')).toBe(false);

		// A server-built preferred album cover customUrl takes precedence over mbid's release-group
		// cover while keeping its ?size=&v= and honoring both _r= and _p=.
		await view.rerender({
			mbid: RELEASE_GROUP,
			customUrl: '/api/v3/covers/album/al1?size=500&v=3',
			alt: 'Album A Local',
			imageType: 'album',
			size: 'full',
			requestSize: 500,
			priority: true,
			available: true
		});
		await vi.waitFor(() => {
			const img = view.container.querySelector('img') as HTMLImageElement;
			expect(img.getAttribute('src')).toContain(
				'/api/v3/covers/album/al1?size=500&v=3&_r=same01&_p=1'
			);
		});

		clearCoverRefresh();

		// 2. Navigating Album A -> Album B resets imgLoaded so Album A does not stay painted.
		await view.rerender({
			mbid: RELEASE_GROUP_B,
			customUrl: null,
			alt: 'Album B',
			imageType: 'album',
			size: 'full',
			requestSize: 500,
			priority: true,
			available: true
		});
		await vi.waitFor(() => {
			const img = view.container.querySelector('img') as HTMLImageElement;
			expect(img.getAttribute('src')).toContain(
				`/api/v3/covers/release-group/${RELEASE_GROUP_B}?size=500`
			);
			expect(img.classList.contains('opacity-0')).toBe(true);
		});

		// Load Album B, then navigate Album B -> artMissing (available=false) -> Album C.
		const imgB = view.container.querySelector('img') as HTMLImageElement;
		imgB.dispatchEvent(new Event('load'));
		await vi.waitFor(() => expect(imgB.classList.contains('opacity-0')).toBe(false));

		await view.rerender({
			mbid: RELEASE_GROUP_B,
			alt: 'Missing Album',
			imageType: 'album',
			size: 'full',
			requestSize: 500,
			priority: true,
			available: false
		});
		await vi.waitFor(() => expect(view.container.querySelector('img')).toBeNull());

		await view.rerender({
			mbid: RELEASE_GROUP_C,
			alt: 'Album C',
			imageType: 'album',
			size: 'full',
			requestSize: 500,
			priority: true,
			available: true
		});
		await vi.waitFor(() => {
			const imgC = view.container.querySelector('img') as HTMLImageElement;
			expect(imgC).not.toBeNull();
			expect(imgC.getAttribute('src')).toContain(
				`/api/v3/covers/release-group/${RELEASE_GROUP_C}?size=500`
			);
			expect(imgC.classList.contains('opacity-0')).toBe(true);
		});
	});

	it('does not start the settle timer on mount for an off-screen lazy remote image', async () => {
		vi.useFakeTimers();
		onTestFinished(() => {
			vi.useRealTimers();
		});
		fakeApi({});

		await renderWithQuery(BaseImage, {
			mbid: RELEASE_GROUP,
			alt: 'Offscreen Remote Cover',
			imageType: 'album',
			requestSize: 500,
			remoteUrl: 'https://cdn.example.invalid/offscreen.jpg'
		});

		const img = page.getByRole('img', { name: 'Offscreen Remote Cover' });
		await expect
			.element(img)
			.toHaveAttribute(
				'data-src',
				expect.stringContaining('https://cdn.example.invalid/offscreen.jpg')
			);

		vi.advanceTimersByTime(COVER_VISUAL_SETTLE_MS * 2);
		// Still waiting on remoteUrl rather than prematurely timing out to the proxy route.
		await expect
			.element(page.getByRole('img', { name: 'Offscreen Remote Cover' }))
			.toHaveAttribute(
				'data-src',
				expect.stringContaining('https://cdn.example.invalid/offscreen.jpg')
			);
	});

	// Safari does not say how an <img> was answered, so the page asks once itself.
	it.each([
		{ then: 'there is no art', found: false, asks: 1 },
		{ then: 'the cover arrives', found: true, asks: 2 }
	])('asks again at the same address until $then', async ({ found, asks }) => {
		const gif = Uint8Array.from(
			atob('R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7'),
			(char) => char.charCodeAt(0)
		);
		const COVER = 'GET /api/v3/covers/release-group/{release_group_id}';
		const server = fakeApi({
			[COVER]: () => {
				if (!found) return undefined;
				return server.calls(COVER).length < asks
					? textReply(202, '')
					: binaryReply(new Blob([gif], { type: 'image/gif' }));
			}
		});
		await renderWithQuery(BaseImage, {
			mbid: RELEASE_GROUP,
			alt: 'Asked Cover',
			imageType: 'album',
			lazy: false
		});
		const img = page.getByRole('img', { name: 'Asked Cover' });
		await vi.waitFor(() =>
			expect((img.element() as HTMLImageElement).currentSrc).toContain('/api/v3/covers/')
		);
		const address = new URL((img.element() as HTMLImageElement).currentSrc);

		vi.useFakeTimers();
		onTestFinished(() => void vi.useRealTimers());
		img.element().dispatchEvent(new Event('error'));
		await vi.advanceTimersByTimeAsync(60_000);

		expect(server.calls(COVER).map(({ url }) => url.href)).toEqual(
			Array.from({ length: asks }, () => address.href)
		);
		if (found) {
			await expect.element(img).toHaveAttribute('data-src', expect.stringMatching(/^blob:/));
		} else {
			await expect.element(img).not.toBeInTheDocument();
		}
	});
});

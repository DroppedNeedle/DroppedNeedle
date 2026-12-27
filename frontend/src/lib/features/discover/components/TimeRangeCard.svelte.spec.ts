import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { AlbumRef, ArtistRef } from '../queries/types';
import TimeRangeCard from './TimeRangeCard.svelte';

const OWNED_ALBUM: AlbumRef = {
	title: 'Juturna',
	artist_name: 'Circa Survive',
	musicbrainz_id: 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1',
	listen_count: 142,
	in_library: true,
	requested: false
};

const UNLINKED_ALBUM: AlbumRef = {
	title: 'Demo Tape',
	artist_name: 'Unknown Band',
	musicbrainz_id: null,
	listen_count: 19,
	in_library: false,
	requested: false
};

const ARTIST_ITEM: ArtistRef = {
	name: 'La Dispute',
	musicbrainz_id: 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb1',
	listen_count: 320,
	in_library: true
};

const UNLINKED_ARTIST: ArtistRef = {
	name: 'Local Act',
	musicbrainz_id: null,
	listen_count: 14,
	in_library: false
};

const FORBIDDEN_CLASSES =
	/backdrop-blur|badge-success|badge-primary|badge-neutral|badge-ghost|focus-visible:ring-|focus-visible:outline-primary|hover:-translate-y-0\.5|bg-gradient-to-t/;

function collectClassTokens(root: Element): string {
	const out: string[] = [];
	const visit = (el: Element) => {
		const cls = el.getAttribute('class');
		if (cls) out.push(cls);
		for (const child of el.children) visit(child);
	};
	visit(root);
	return out.join(' ');
}

function hasNestedInteractive(root: Element): boolean {
	const isInteractive = (el: Element) =>
		el.tagName === 'A' || el.tagName === 'BUTTON' || el.getAttribute('role') === 'button';

	const walk = (el: Element, insideInteractive: boolean): boolean => {
		const selfInteractive = isInteractive(el);
		if (insideInteractive && selfInteractive) return true;
		for (const child of el.children) {
			if (walk(child, insideInteractive || selfInteractive)) return true;
		}
		return false;
	};
	return walk(root, false);
}

describe('TimeRangeCard.svelte', () => {
	it('renders featured album in a two-zone layout with zero cover tint overlay, kit chips, and no nested interactive controls', async () => {
		fakeApi({});
		await renderWithQuery(TimeRangeCard, {
			item: OWNED_ALBUM,
			itemType: 'album',
			href: `/album/${OWNED_ALBUM.musicbrainz_id}`,
			rank: 1,
			variant: 'featured',
			className: '',
			onFallbackClick: vi.fn()
		});

		const link = page.getByRole('link', { name: 'Juturna' });
		await expect.element(link).toBeVisible();
		await expect.element(link).toHaveAttribute('href', `/album/${OWNED_ALBUM.musicbrainz_id}`);
		await expect.element(page.getByText('#01')).toBeVisible();
		await expect.element(page.getByText('Most popular')).toBeVisible();
		await expect.element(page.getByText('In library')).toBeVisible();
		await expect.element(page.getByText('Circa Survive')).toBeVisible();
		await expect.element(page.getByText('142 plays')).toBeVisible();

		const card = link.element().closest('.dn-tr-card');
		expect(card).not.toBeNull();
		expect(card!.tagName).toBe('DIV');
		expect(card!.getAttribute('role')).toBeNull();
		expect(hasNestedInteractive(card!)).toBe(false);

		const classes = collectClassTokens(card!);
		expect(classes).not.toMatch(FORBIDDEN_CLASSES);
		expect(classes).toContain('bg-action');
		expect(classes).toContain('dn-tr-card');
	});

	it.each(['featured', 'overview', 'expanded'] as const)(
		'renders round ArtistImage in %s variant without legacy badges, tint overlays, or nested interactive controls',
		async (variant) => {
			fakeApi({});
			await renderWithQuery(TimeRangeCard, {
				item: ARTIST_ITEM,
				itemType: 'artist',
				href: `/artist/${ARTIST_ITEM.musicbrainz_id}`,
				rank: variant === 'featured' ? 1 : 2,
				variant,
				className: '',
				onFallbackClick: vi.fn()
			});

			const link = page.getByRole('link', { name: 'La Dispute' });
			await expect.element(link).toBeVisible();
			await expect.element(page.getByText(variant === 'featured' ? '#01' : '#02')).toBeVisible();

			const card = link.element().closest('.dn-tr-card');
			expect(card).not.toBeNull();
			expect(hasNestedInteractive(card!)).toBe(false);

			const classes = collectClassTokens(card!);
			expect(classes).toContain('rounded-full');
			expect(classes).not.toMatch(FORBIDDEN_CLASSES);
		}
	);

	it('keeps Search button outside primary button and fires onFallbackClick once on click and keyboard activation', async () => {
		fakeApi({});
		const onFallbackClick = vi.fn();
		await renderWithQuery(TimeRangeCard, {
			item: UNLINKED_ALBUM,
			itemType: 'album',
			href: null,
			rank: 4,
			variant: 'overview',
			className: '',
			onFallbackClick
		});

		const primaryBtn = page.getByRole('button', { name: 'Demo Tape', exact: true });
		const searchBtn = page.getByRole('button', { name: 'Search album', exact: true });
		await expect.element(primaryBtn).toBeVisible();
		await expect.element(searchBtn).toBeVisible();
		await expect.element(page.getByText('#04')).toBeVisible();
		await expect.element(page.getByText('In library')).not.toBeInTheDocument();

		const card = primaryBtn.element().closest('.dn-tr-card');
		expect(card).not.toBeNull();
		expect(card!.getAttribute('role')).toBeNull();
		expect(hasNestedInteractive(card!)).toBe(false);

		await searchBtn.click();
		expect(onFallbackClick).toHaveBeenCalledTimes(1);
		expect(onFallbackClick).toHaveBeenLastCalledWith(UNLINKED_ALBUM);

		// Keyboard activation on Search button fires once (no bubbling to card).
		(searchBtn.element() as HTMLElement).focus();
		await userEvent.keyboard('{Enter}');
		expect(onFallbackClick).toHaveBeenCalledTimes(2);

		// Keyboard activation on primary title button fires once.
		(primaryBtn.element() as HTMLElement).focus();
		await userEvent.keyboard('{Space}');
		expect(onFallbackClick).toHaveBeenCalledTimes(3);

		// Clicking stretched title surface fires once.
		await primaryBtn.click();
		expect(onFallbackClick).toHaveBeenCalledTimes(4);
	});

	it('renders size="sm" Search button on featured unlinked card and triggers onFallbackClick for expanded unlinked artist', async () => {
		fakeApi({});
		const featuredClick = vi.fn();
		await renderWithQuery(TimeRangeCard, {
			item: UNLINKED_ALBUM,
			itemType: 'album',
			href: null,
			rank: 1,
			variant: 'featured',
			className: '',
			onFallbackClick: featuredClick
		});

		const featuredSearch = page.getByRole('button', { name: 'Search album', exact: true });
		await expect.element(featuredSearch).toBeVisible();
		expect(featuredSearch.element().getAttribute('class') ?? '').toContain('btn-sm');
		await featuredSearch.click();
		expect(featuredClick).toHaveBeenCalledTimes(1);

		const expandedClick = vi.fn();
		await renderWithQuery(TimeRangeCard, {
			item: UNLINKED_ARTIST,
			itemType: 'artist',
			href: null,
			rank: 7,
			variant: 'expanded',
			className: '',
			onFallbackClick: expandedClick
		});

		const searchBtn = page.getByRole('button', { name: 'Search artist', exact: true });
		await expect.element(searchBtn).toBeVisible();
		await searchBtn.click();
		expect(expandedClick).toHaveBeenCalledTimes(1);
		expect(expandedClick).toHaveBeenCalledWith(UNLINKED_ARTIST);
	});
});

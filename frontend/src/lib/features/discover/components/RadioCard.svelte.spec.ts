import { page } from 'vitest/browser';
import { afterEach, describe, expect, it } from 'vitest';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type { ChartSection, SectionItem } from '../queries/types';
import RadioCard from './RadioCard.svelte';

function albumItem(id: string, title: string, artist: string): SectionItem {
	return {
		kind: 'album',
		title,
		artist_name: artist,
		musicbrainz_id: id,
		in_library: false,
		requested: false
	};
}

function radioSection(
	title: string,
	items: SectionItem[],
	seedType: ChartSection['radio_seed_type'] = 'artist',
	seedId = '11111111-1111-4111-8111-111111111111'
): ChartSection {
	return {
		title,
		type: 'albums',
		items,
		radio_seed_type: seedType,
		radio_seed_id: seedId
	};
}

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

function findDataArt(root: Element): string | null {
	const own = root.getAttribute('data-art');
	if (own) return own;
	for (const child of root.children) {
		const found = findDataArt(child);
		if (found) return found;
	}
	return null;
}

describe('RadioCard.svelte', () => {
	afterEach(() => {
		authStore.clear();
	});

	it('renders a 3-sleeve stack, expands/collapses with aria-expanded, and refreshes via API', async () => {
		const seedId = '11111111-1111-4111-8111-111111111111';
		const initial = radioSection('Radio: La Dispute', [
			albumItem('aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1', 'Wildlife', 'La Dispute'),
			albumItem('aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2', 'Rooms of the House', 'La Dispute'),
			albumItem('aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3', 'Panorama', 'La Dispute'),
			albumItem('aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa4', 'Somewhere at the Bottom', 'La Dispute')
		]);
		const api = fakeApi({
			'POST /api/v3/discover/radio': initial
		});
		signInAs('user');

		await renderWithQuery(
			RadioCard,
			{
				seedType: 'artist',
				seedId,
				initialSection: initial
			},
			{ client: queryClient }
		);

		const trigger = page.getByRole('button', { name: /Radio: La Dispute radio/ });
		await expect.element(trigger).toBeVisible();
		await expect.element(trigger).toHaveAttribute('aria-expanded', 'false');
		await expect.element(page.getByText('4 albums')).toBeVisible();
		await expect.element(page.getByText('Found by sound')).not.toBeInTheDocument();

		const rootEl = trigger.element();
		expect(findDataArt(rootEl)).toBe('stack');
		expect(collectClassTokens(rootEl)).not.toMatch(
			/backdrop-blur|badge-success|focus-visible:ring-|radio-waves|bg-gradient-to-t|border-secondary/
		);

		await trigger.click();
		await expect.element(trigger).toHaveAttribute('aria-expanded', 'true');
		await expect.poll(() => api.calls('POST /api/v3/discover/radio').length).toBe(1);

		const refreshBtn = page.getByRole('button', { name: 'Refresh' });
		await expect.element(refreshBtn).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Play all' })).toBeVisible();

		await refreshBtn.click();
		await expect.poll(() => api.calls('POST /api/v3/discover/radio').length).toBe(2);

		await trigger.click();
		await expect.element(trigger).toHaveAttribute('aria-expanded', 'false');
	});

	it('renders a single uncropped album cover for 1-2 album stations', async () => {
		fakeApi({});
		await renderWithQuery(RadioCard, {
			seedType: 'album',
			seedId: '22222222-2222-4222-8222-222222222222',
			initialSection: radioSection(
				'Radio: Juturna',
				[albumItem('bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbb1', 'Juturna', 'Circa Survive')],
				'album',
				'22222222-2222-4222-8222-222222222222'
			)
		});

		const trigger = page.getByRole('button', { name: /Radio: Juturna radio/ });
		await expect.element(trigger).toBeVisible();
		await expect.element(page.getByText('1 album')).toBeVisible();
		expect(findDataArt(trigger.element())).toBe('album');
	});

	it('renders a round ArtistImage for artist-seeded stations with no albums', async () => {
		fakeApi({});
		const seedId = '33333333-3333-4333-8333-333333333333';
		await renderWithQuery(RadioCard, {
			seedType: 'artist',
			seedId,
			initialSection: radioSection('Radio: Touché Amoré', [], 'artist', seedId)
		});

		const trigger = page.getByRole('button', { name: /Radio: Touché Amoré radio/ });
		await expect.element(trigger).toBeVisible();
		await expect.element(page.getByText('Ready to play')).toBeVisible();
		const el = trigger.element();
		expect(findDataArt(el)).toBe('artist');
		expect(collectClassTokens(el)).toContain('rounded-full');
	});

	it('deduplicates empty-string MBIDs by title so 3 distinct local albums still render a 3-sleeve stack', async () => {
		fakeApi({});
		await renderWithQuery(RadioCard, {
			seedType: 'artist',
			seedId: '44444444-4444-4444-8444-444444444444',
			initialSection: radioSection('Radio: Local Tape', [
				albumItem('', 'Tape One', 'Local Band'),
				albumItem('', 'Tape Two', 'Local Band'),
				albumItem('', 'Tape Three', 'Local Band')
			])
		});

		const trigger = page.getByRole('button', { name: /Radio: Local Tape radio/ });
		await expect.element(trigger).toBeVisible();
		expect(findDataArt(trigger.element())).toBe('stack');
	});

	it('renders a seeded CoverPlaceholder for genre stations without albums and sound tape only when soundSeeded', async () => {
		fakeApi({});
		await renderWithQuery(RadioCard, {
			seedType: 'genre',
			seedId: 'post-hardcore',
			soundSeeded: true,
			initialSection: radioSection('Radio: Post-Hardcore', [], 'genre', 'post-hardcore')
		});

		const trigger = page.getByRole('button', { name: /Radio: Post-Hardcore radio/ });
		await expect.element(trigger).toBeVisible();
		await expect.element(page.getByText('Found by sound')).toBeVisible();
		await expect.element(page.getByTestId('cover-placeholder')).toBeVisible();
		expect(findDataArt(trigger.element())).toBe('placeholder');
	});
});

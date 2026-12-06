import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import ShelfBlock from './blocks/ShelfBlock.svelte';
import { templateById } from '../studio/templates';
import VisualCardWidget from './VisualCardWidget.svelte';
import type { VisualBlock, VisualCardDefinition } from './document';
import { dayKey, fnv1a32 } from './seed';
import { toAnswer } from './sources';

type Detail = RouteData<'GET /api/v3/custom-cards/{card_id}'>;
type Albums = RouteData<'GET /api/v3/library/albums'>;

const kindOfBlue: Albums['items'][number] = {
	id: 'alb-7',
	title: 'Kind of Blue',
	artist_id: 'art-1',
	artist_name: 'Miles Davis',
	year: 1959,
	format: 'flac',
	track_count: 5,
	art_missing: true,
	cover_available: false,
	favorite: false,
	guess_contradicted: false,
	identity_state: 'linked',
	is_compilation: false,
	total_duration_seconds: 2760,
	total_size_bytes: 1
};

let person = 0;
beforeEach(async () => {
	person += 1;
	authStore.setUser(
		toAuthUser({
			id: `visual-${person}`,
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'ada'
		})
	);
	await page.viewport(1280, 900);
});

function detail(definition: VisualCardDefinition, extra: Partial<Detail> = {}): Detail {
	return {
		id: `vc_${person}`,
		scope: 'personal',
		kind: 'visual',
		title: 'Pick of the day',
		description: '',
		stock: 'plain',
		default_width: 'half',
		default_rows: 1,
		revision: 1,
		schema_version: 1,
		content_hash: 'b'.repeat(64),
		source_kind: 'authored',
		capabilities: { reads: ['library.albums'], sizes: ['half'], rows: [1] },
		created_at: 1,
		updated_at: 1,
		definition: { kind: 'visual', ...definition },
		...extra
	};
}

async function show(
	definition: VisualCardDefinition,
	albums: Albums,
	size: { width: 'quarter' | 'half' | 'full'; look: 'narrow' | 'medium' | 'full' } = {
		width: 'half',
		look: 'medium'
	}
) {
	const card = detail(definition);
	const api = fakeApi({
		'GET /api/v3/custom-cards/{card_id}': card,
		'GET /api/v3/library/albums': albums
	});
	await renderWithQuery(VisualCardWidget, {
		cardId: card.id,
		contentHash: card.content_hash,
		title: card.title,
		stock: 'plain',
		width: size.width,
		rows: 1,
		look: size.look
	});
	return api;
}

const oneColumn = (
	blocks: VisualBlock[],
	sources = templateById('pick').build({ artist: null }).definition.sources
): VisualCardDefinition => ({
	version: 1,
	sources,
	bands: [{ id: 'band1', ratio: '1', columns: [{ blocks }] }]
});

describe('a Studio card on Home', () => {
	it("draws today's pick from the library, read with the day's shuffle", async () => {
		const api = await show(templateById('pick').build({ artist: null }).definition, {
			items: [kindOfBlue],
			total: 1
		});

		await expect.element(page.getByRole('heading', { name: 'Kind of Blue' })).toBeVisible();
		await expect.element(page.getByText('Miles Davis')).toBeVisible();
		await expect.element(page.getByText('FLAC', { exact: true })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Play' })).toBeVisible();
		const query = api.calls('GET /api/v3/library/albums')[0]?.query;
		expect(query?.get('sort')).toBe('random');
		expect(query?.get('seed')).toBe(String(fnv1a32(dayKey(new Date()))));
		expect(query?.has('changes')).toBe(false);
	});

	it('gives the card one acid button, the first Play', async () => {
		const buttons = (id: string): VisualBlock => ({
			id,
			kind: 'buttons',
			source: 'a',
			options: { first: 'play', second: 'shuffle' }
		});
		await show(oneColumn([buttons('k1'), buttons('k2')]), { items: [kindOfBlue], total: 1 });

		await expect.element(page.getByRole('button', { name: 'Play' }).first()).toBeVisible();
		const acid = document.querySelectorAll('.dn-vc .dn-btn-action');
		expect(acid).toHaveLength(1);
		expect(acid[0]?.textContent?.trim()).toBe('Play');
		expect(page.getByRole('button', { name: 'Shuffle' }).elements()).toHaveLength(2);
	});

	it('says what it is waiting for when its source answers nothing', async () => {
		const jazz = oneColumn(
			[{ id: 'k1', kind: 'headline', source: 'a', field: 'title' }],
			[{ id: 'a', read: 'library.albums', params: { limit: 1, genre: 'Jazz', rating: 5 } }]
		);
		await show(jazz, { items: [], total: 0 });

		await expect.element(page.getByText('No 5-star jazz yet')).toBeVisible();
		await expect
			.element(page.getByText('Shows 1 album from my library · Jazz · 5 stars · A to Z.'))
			.toBeVisible();
	});

	it('hides whole blocks from the end of a column that runs past the plate', async () => {
		const notes = Array.from({ length: 10 }, (_, i) => ({
			id: `n${i}`,
			kind: 'note' as const,
			text: `Line ${i + 1} of the liner notes, long enough to wrap in a narrow card.`
		}));
		await show(
			oneColumn([{ id: 'k0', kind: 'kicker', text: 'Liner notes' }, ...notes]),
			{
				items: [kindOfBlue],
				total: 1
			},
			{ width: 'quarter', look: 'narrow' }
		);

		await expect.element(page.getByText('Liner notes', { exact: true })).toBeVisible();
		await expect.element(page.getByText(/^Line 1 of/)).toBeVisible();
		await expect.element(page.getByText(/^Line 10 of/)).not.toBeVisible();
	});

	it('leaves out a block whose Show at skips this size', async () => {
		await show(
			oneColumn([
				{ id: 'k1', kind: 'kicker', text: 'Every size' },
				{ id: 'k2', kind: 'note', text: 'Only at full width', show_at: ['full'] }
			]),
			{ items: [kindOfBlue], total: 1 }
		);

		await expect.element(page.getByText('Every size')).toBeVisible();
		expect(page.getByText('Only at full width').elements()).toHaveLength(0);
	});

	it("draws a shelf's covers at the address the server chose, with no size added", async () => {
		const covers = [
			'/api/v3/library/albums/a1/artwork?size=500&v=1',
			'/api/v3/covers/release-group/0b8e1e0e-1a3c-4d6e-9f1a-1c2d3e4f5a6b?size=250'
		];
		const answer = toAnswer('top_albums', {
			items: covers.map((cover_url, i) => ({
				kind: 'album',
				title: `Album ${i + 1}`,
				in_library: true,
				requested: false,
				local_id: `a${i + 1}`,
				cover_url
			}))
		});
		await renderWithQuery(ShelfBlock, {
			block: { id: 'k1', kind: 'shelf', source: 'a', options: { show: 'covers' } },
			data: {
				status: 'ready',
				source: { id: 'a', read: 'listening.top_albums', params: {} },
				answer,
				item: answer.items[0] ?? null,
				meter: null,
				primary: false,
				barcode: false,
				live: true,
				editing: false,
				look: 'medium'
			}
		});

		await expect.element(page.getByText('Album 2')).toBeInTheDocument();
		await expect
			.poll(() => [...document.querySelectorAll('img')].map((img) => img.getAttribute('src') ?? ''))
			.toEqual(covers.map((cover) => expect.stringContaining(cover)));
		for (const img of document.querySelectorAll('img')) {
			expect(img.getAttribute('src')).not.toMatch(/\/(small|medium)$/);
		}
	});
});

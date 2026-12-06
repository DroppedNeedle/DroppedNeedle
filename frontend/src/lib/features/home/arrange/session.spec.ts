import { describe, expect, it } from 'vitest';

import { insertRow } from '$lib/ui/board/boardEngine';
import type { ResolvedBoardItem } from '../queries/layouts.svelte';
import { ruleOf } from '../state/widgets';
import { HomeArrangeSession, type ArrangeStart } from './session.svelte';

const builtin = (
	widget: 'your_music_card' | 'popular_albums',
	width: ResolvedBoardItem['width'],
	col: number,
	row: number
): ResolvedBoardItem => ({
	kind: 'builtin',
	id: `bi_${widget}`,
	widget,
	width,
	rows: null,
	col,
	row,
	available: true,
	unavailable_reason: null
});

const stats = (col: number, row: number): ResolvedBoardItem => ({
	kind: 'custom',
	id: 'c_stats',
	width: 'half',
	rows: null,
	col,
	row,
	config: { widget: 'stat_ticket', metrics: ['albums'], title: null },
	available: true,
	unavailable_reason: null
});

// the download queue, which a plain user's board never shows
const queue = (col: number, row: number): ResolvedBoardItem => ({
	kind: 'custom',
	id: 'c_queue',
	width: 'half',
	rows: null,
	col,
	row,
	config: { widget: 'admin_downloads', title: null },
	available: false,
	unavailable_reason: 'role'
});

const CAPS = {
	reads: [],
	does: [],
	storage: false,
	plugins: [],
	feeds: [],
	sizes: ['half' as const, 'full' as const],
	rows: [1, 2],
	settings: [{ id: 'artist', type: 'artist' as const, label: 'Artist', options: [] }]
};

const codeSpot = (id: string, cardId: string, col: number, row: number): ResolvedBoardItem => ({
	kind: 'card',
	id,
	card_id: cardId,
	card_title: `Card ${cardId}`,
	card_stock: 'plain',
	card_kind: 'code',
	card_scope: 'personal',
	card_hash: '0'.repeat(64),
	card_capabilities: CAPS,
	settings: {},
	width: 'half',
	rows: null,
	col,
	row,
	available: true,
	unavailable_reason: null
});

function session(items: ResolvedBoardItem[], revision = 1): HomeArrangeSession {
	const document = { version: 1, show_year_in_review: true, hidden: [], items };
	const start: ArrangeStart = {
		target: 'own',
		document,
		revision,
		hasOwn: true,
		houseCustomized: false,
		inherited: document,
		builtins: [],
		viewer: { isAdmin: false, isCurator: false }
	};
	return new HomeArrangeSession(start);
}

const saved = (draft: HomeArrangeSession) =>
	draft.document.items.map((item) => [item.id, item.col, item.row]);

describe('arranging Home', () => {
	it('keeps an edited custom widget in its place, stepping it left and moving what it covers down when it widens', () => {
		const draft = session([
			builtin('your_music_card', 'quarter', 1, 0),
			stats(2, 0),
			builtin('popular_albums', 'full', 0, 1)
		]);
		const config = { widget: 'stat_ticket' as const, metrics: ['tracks' as const], title: null };

		draft.editCustom('c_stats', config, 'half', 1);
		expect(saved(draft)).toEqual([
			['bi_your_music_card', 1, 0],
			['c_stats', 2, 0],
			['bi_popular_albums', 0, 1]
		]);

		draft.editCustom('c_stats', config, 'three_quarter', 1);
		expect(saved(draft)).toEqual([
			['c_stats', 1, 0],
			['bi_your_music_card', 1, 1],
			['bi_popular_albums', 0, 2]
		]);
	});

	it('puts a widget the viewer cannot see back beside its row-mate, below where its tracks were taken', () => {
		const draft = session([
			builtin('your_music_card', 'half', 0, 0),
			queue(2, 0),
			builtin('popular_albums', 'full', 0, 1)
		]);
		expect(draft.items.map((item) => item.id)).toEqual(['bi_your_music_card', 'bi_popular_albums']);

		draft.arranged(
			draft.items.map((item) => (item.id === 'bi_your_music_card' ? { ...item, col: 2 } : item))
		);
		expect(saved(draft)).toEqual([
			['bi_your_music_card', 2, 0],
			['bi_popular_albums', 0, 1],
			['c_queue', 2, 2]
		]);
	});

	it('keeps a widget the viewer cannot see, alone on its row, just before the widget that followed it', () => {
		const draft = session([
			builtin('your_music_card', 'full', 0, 0),
			queue(0, 1),
			builtin('popular_albums', 'full', 0, 2)
		]);
		draft.arranged(insertRow(draft.items, 'bi_your_music_card', 3, 0));
		expect(saved(draft)).toEqual([
			['c_queue', 0, 0],
			['bi_popular_albums', 0, 1],
			['bi_your_music_card', 0, 2]
		]);
	});

	it('keeps an already-placed card spot width in allowedWidths when stock narrows to paper', () => {
		const narrowedCard: ResolvedBoardItem = {
			kind: 'card',
			id: 'cc_wide',
			card_id: 'cc_1',
			card_title: 'Wide Banner',
			card_stock: 'paper',
			card_kind: 'visual',
			card_scope: 'house',
			card_hash: '0'.repeat(64),
			card_capabilities: {
				reads: [],
				does: [],
				storage: false,
				plugins: [],
				feeds: [],
				sizes: ['quarter', 'half', 'three_quarter'],
				rows: [1],
				uses_personal_sources: false
			},
			width: 'full',
			rows: 2,
			col: 0,
			row: 0,
			available: true,
			unavailable_reason: null
		};
		const rule = ruleOf(narrowedCard);
		expect(rule.allowedWidths).toEqual(['quarter', 'half', 'three_quarter', 'full']);
		expect(rule.maxRows).toBe(2);
	});

	it('takes every spot of a deleted card off the draft and follows the saved board to its new revision', () => {
		const draft = session(
			[
				codeSpot('cs_a', 'cc_1', 0, 0),
				codeSpot('cs_b', 'cc_2', 2, 0),
				codeSpot('cs_c', 'cc_1', 0, 1)
			],
			3
		);
		expect(draft.codeCardSpotCount).toBe(3);
		expect(draft.cardSpots('cc_1')).toBe(2);

		expect(draft.removeCardById('cc_1')).toBe(2);
		expect(draft.items.map((item) => item.id)).toEqual(['cs_b']);
		expect(draft.codeCardSpotCount).toBe(1);
		// the server stripped the saved board in the same write: Done saves against its revision
		expect(draft.revision).toBe(4);
		expect(draft.dirty).toBe(false);
	});

	it('leaves the revision alone when the deleted card was only placed in this draft', () => {
		const draft = session([builtin('your_music_card', 'full', 0, 0)], 2);
		draft.addCard(
			{
				id: 'cc_9',
				kind: 'code',
				scope: 'personal',
				title: 'Gap Hunter',
				stock: 'plain',
				content_hash: '1'.repeat(64),
				capabilities: CAPS
			},
			'half',
			1,
			0
		);
		expect(draft.codeCardSpotCount).toBe(1);
		draft.removeCardById('cc_9');
		expect(draft.revision).toBe(2);
		expect(draft.dirty).toBe(false);
	});

	it('gives each spot of one card its own settings, saved with the spot', () => {
		const draft = session([codeSpot('cs_a', 'cc_1', 0, 0), codeSpot('cs_b', 'cc_1', 2, 0)]);
		draft.updateCardSettings('cs_b', { artist: 'ar_steely' });
		const spots = draft.document.items.filter((item) => item.kind === 'card');
		expect(spots.map((item) => [item.id, item.kind === 'card' ? item.settings : null])).toEqual([
			['cs_a', {}],
			['cs_b', { artist: 'ar_steely' }]
		]);
		expect(draft.chrome(draft.items[1]!)).toMatchObject({
			tapeTag: 'Code card',
			editableCustom: true
		});
	});

	it('counts Studio cards with custom code blocks toward codeCardSpotCount and enforces code policy', () => {
		const studioWithCode: ResolvedBoardItem = {
			kind: 'card',
			id: 'cs_studio_code',
			card_id: 'vc_code',
			card_title: 'Hybrid card',
			card_stock: 'bordered',
			card_kind: 'visual',
			card_scope: 'personal',
			card_hash: '2'.repeat(64),
			card_capabilities: {
				reads: ['library.stats'],
				does: [],
				storage: false,
				plugins: [],
				feeds: [],
				sizes: ['half'],
				rows: [1],
				has_custom_code: true
			},
			settings: {},
			width: 'half',
			rows: 1,
			col: 0,
			row: 0,
			available: true,
			unavailable_reason: null
		};
		const plainStudio: ResolvedBoardItem = {
			...studioWithCode,
			id: 'cs_studio_plain',
			card_id: 'vc_plain',
			col: 2,
			card_capabilities: { ...studioWithCode.card_capabilities, has_custom_code: false }
		};
		const draft = new HomeArrangeSession({
			target: 'own',
			document: {
				version: 1,
				show_year_in_review: true,
				hidden: [],
				items: [studioWithCode, plainStudio]
			},
			revision: 1,
			hasOwn: true,
			houseCustomized: false,
			inherited: { version: 1, show_year_in_review: true, hidden: [], items: [] },
			builtins: [],
			viewer: { isAdmin: false, isCurator: false },
			codeCards: { policy: 'admins_only', canAuthor: false, cspEnforced: true }
		});

		expect(draft.codeCardSpotCount).toBe(1);
		expect(draft.canEditCard(studioWithCode)).toBe(false);
		expect(draft.canEditCard(plainStudio)).toBe(true);
		expect(draft.chrome(draft.items[0]!).tapeTag).toBe('Studio card');
	});
});

import { describe, expect, it } from 'vitest';
import {
	blankDefinition,
	definitionProblem,
	hasCustomCode,
	needsBinding,
	parsePortableCard,
	removeSource,
	usesPersonalSources,
	visualCapabilities,
	type VisualCardDefinition
} from './document';
import { dayKey, fnv1a32, readParams, weekKey } from './seed';

const card = (): VisualCardDefinition => ({
	version: 1,
	sources: [
		{ id: 'b', read: 'smart_playlists.tracks', params: { playlist_id: 's1' } },
		{ id: 'a', read: 'library.albums', params: { limit: 1 } }
	],
	bands: [
		{
			id: 'band1',
			ratio: '1:1',
			columns: [
				{ blocks: [{ id: 'k1', kind: 'cover', source: 'a' }] },
				{ blocks: [{ id: 'k2', kind: 'shelf', source: 'b' }] }
			]
		}
	]
});

describe('what the server works out for a Studio card', () => {
	it('reads each source once, sorted, and offers full width only off paper', () => {
		const caps = visualCapabilities(card(), 'plain');
		expect(caps.reads).toEqual(['library.albums', 'smart_playlists.tracks']);
		expect(caps.sizes).toEqual(['quarter', 'half', 'three_quarter', 'full']);
		expect(caps.rows).toEqual([1, 2, 3]);
		expect(caps.uses_personal_sources).toBe(true);
		expect(visualCapabilities(card(), 'torn').sizes).not.toContain('full');
		expect(visualCapabilities(blankDefinition(), 'paper').uses_personal_sources).toBe(false);
	});

	it('refuses what the server refuses', () => {
		expect(definitionProblem(card())).toBeNull();
		const mismatched = card();
		mismatched.bands[0]!.ratio = '1:1:1';
		expect(definitionProblem(mismatched)).toMatch(/expects 3 column/);
		const unknown = card();
		unknown.bands[0]!.columns[0]!.blocks[0]!.source = 'c';
		expect(definitionProblem(unknown)).toMatch(/unknown source 'c'/);
		const crowded = blankDefinition();
		crowded.bands = Array.from({ length: 3 }, (_, b) => ({
			id: `b${b}`,
			ratio: '1' as const,
			columns: [
				{
					blocks: Array.from({ length: 9 }, (_, i) => ({ id: `k${b}-${i}`, kind: 'rule' as const }))
				}
			]
		}));
		expect(definitionProblem(crowded)).toMatch(/at most 24 blocks/);
	});
});

describe('a portable Studio card', () => {
	it('reads an export, and names the sources that need an artist or list again', () => {
		const file = JSON.stringify({
			format: 'droppedneedle.card',
			version: 1,
			title: 'Gap hunter',
			description: '',
			stock: 'plain',
			default_width: 'half',
			default_rows: 2,
			definition: {
				version: 1,
				sources: [
					{ id: 'a', read: 'library.artist_gap', params: { limit: 3 }, label: 'Radiohead' }
				],
				bands: [{ id: 'band1', columns: [{ blocks: [{ id: 'k1', kind: 'shelf', source: 'a' }] }] }]
			}
		});
		const parsed = parsePortableCard(`\uFEFF${file}`);
		expect(parsed.ok).toBe(true);
		if (!parsed.ok) return;
		expect(parsed.card.definition.bands[0]?.ratio).toBe('1');
		expect(needsBinding(parsed.card.definition.sources[0]!)).toBe('artist');
		expect(parsePortableCard('{"format":"other"}').ok).toBe(false);
	});

	it('says what is wrong with a malformed file, never throwing', () => {
		const file = (definition: unknown, extra: Record<string, unknown> = {}) =>
			JSON.stringify({
				format: 'droppedneedle.card',
				version: 1,
				title: 'x',
				definition,
				...extra
			});
		const band = (blocks: unknown) => ({ version: 1, bands: [{ id: 'b', columns: [{ blocks }] }] });
		const cases = [
			file({ version: 1, sources: [null], bands: [] }),
			file({ version: 1, sources: 'a', bands: [] }),
			file({ version: 1, bands: [null] }),
			file({ version: 1, bands: [{ id: 'b', columns: [null] }] }),
			file({ version: 1, bands: [{ id: 'b', columns: [{ blocks: 'x' }] }] }),
			file(band([null])),
			file(band([{ id: 'k', kind: 'marquee' }])),
			file(band([{ id: 'k', kind: 'rule', show_at: ['sideways'] }])),
			file(band([{ id: 'k', kind: 'rule', options: { look: {} } }])),
			file(band([]), { stock: 'velvet' }),
			file(band([]), { default_width: 'huge' }),
			file(band([]), { default_rows: 9 }),
			file(band([]), { stock: 'torn', default_width: 'full' })
		];
		for (const text of cases) {
			const parsed = parsePortableCard(text);
			expect(parsed.ok, text).toBe(false);
			expect(parsed.ok ? '' : parsed.message).not.toBe('');
		}
		expect(parsePortableCard(file(band([{ id: 'k', kind: 'rule' }]))).ok).toBe(true);
	});
});

describe('a shuffle that changes each day or week', () => {
	it('hashes with FNV-1a and keys the day and the ISO week by the local date', () => {
		expect(fnv1a32('')).toBe(0x811c9dc5);
		expect(fnv1a32('a')).toBe(0xe40c292c);
		expect(dayKey(new Date(2026, 11, 6))).toBe('2026-12-06');
		expect(weekKey(new Date(2026, 11, 6))).toBe('2026-W49');
		expect(weekKey(new Date(2027, 0, 1))).toBe('2026-W53');
	});

	it('reads the same seed all day, and leaves the setting itself out of the read', () => {
		const source = { params: { sort: 'random', changes: 'day', limit: 1 } };
		const morning = readParams(source, new Date(2026, 11, 6, 8));
		expect(morning).toEqual(readParams(source, new Date(2026, 11, 6, 23)));
		expect(morning.changes).toBeUndefined();
		expect(morning.seed).toBe(fnv1a32('2026-12-06'));
		expect(readParams(source, new Date(2026, 11, 7)).seed).not.toBe(morning.seed);
		expect(readParams({ params: { sort: 'name', changes: 'day' } }).seed).toBeUndefined();
	});
});

describe('custom code blocks inside a Studio card', () => {
	const withCustom = (
		overrides: Partial<
			NonNullable<VisualCardDefinition['bands'][0]['columns'][0]['blocks'][0]['code']>
		> = {}
	): VisualCardDefinition => ({
		version: 1,
		sources: [{ id: 'a', read: 'library.albums', params: { limit: 1 } }],
		bands: [
			{
				id: 'band1',
				ratio: '1',
				columns: [
					{
						blocks: [
							{
								id: 'c1',
								kind: 'custom',
								text: 'Live ticker',
								code: {
									html: '<div>Hello</div>',
									height: 112,
									reads: ['player.now'],
									does: ['play', 'open'],
									storage: true,
									plugins: [{ plugin: 'demo', method: 'GET', path: 'status' }],
									feeds: ['radio-news'],
									...overrides
								}
							}
						]
					}
				]
			}
		]
	});

	it('rolls up reads, actions, storage, plugins, feeds, has_custom_code and personal sources', () => {
		const def = withCustom({ reads: ['player.now', 'smart_playlists.list'] });
		expect(definitionProblem(def)).toBeNull();
		expect(hasCustomCode(def)).toBe(true);
		expect(usesPersonalSources(def)).toBe(true);
		const caps = visualCapabilities(def, 'plain');
		expect(caps.has_custom_code).toBe(true);
		expect(caps.uses_personal_sources).toBe(true);
		expect(caps.reads).toEqual(['library.albums', 'player.now', 'smart_playlists.list']);
		expect(caps.does).toEqual(['play', 'open']);
		expect(caps.storage).toBe(true);
		expect(caps.plugins).toEqual([{ plugin: 'demo', method: 'GET', path: 'status' }]);
		expect(caps.feeds).toEqual(['radio-news']);
		expect(visualCapabilities(blankDefinition(), 'plain').has_custom_code).toBe(false);
	});

	it('enforces 3-block cap, 16 KB cap, height bounds, and rejects code on non-custom blocks', () => {
		const four = blankDefinition();
		four.bands[0]!.columns[0]!.blocks = Array.from({ length: 4 }, (_, i) => ({
			id: `c${i + 1}`,
			kind: 'custom' as const,
			code: { html: '<p>ok</p>', height: 112 }
		}));
		expect(definitionProblem(four)).toMatch(/at most 3 custom code blocks/);

		expect(definitionProblem(withCustom({ html: '   ' }))).toMatch(/cannot be empty/);
		expect(definitionProblem(withCustom({ html: 'x'.repeat(16_385) }))).toMatch(/16384-byte limit/);
		expect(definitionProblem(withCustom({ html: 'ok\x00bad' }))).toMatch(/control characters/);
		expect(definitionProblem(withCustom({ height: 39 }))).toMatch(/between 40 and 480/);
		expect(definitionProblem(withCustom({ height: 481 }))).toMatch(/between 40 and 480/);
		expect(definitionProblem(withCustom({ reads: ['bad.read'] }))).toMatch(/Unknown read feed/);
		expect(definitionProblem(withCustom({ feeds: ['Bad Slug!'] }))).toMatch(/Invalid feed slug/);

		const strayCode = blankDefinition();
		strayCode.bands[0]!.columns[0]!.blocks = [
			{ id: 'k1', kind: 'note', text: 'hi', code: { html: '<p>no</p>' } }
		];
		expect(definitionProblem(strayCode)).toMatch(/Only custom blocks may carry a code payload/);
	});

	it('parses and validates custom blocks inside portable .dncard.json files', () => {
		const validFile = JSON.stringify({
			format: 'droppedneedle.card',
			version: 1,
			title: 'With block',
			description: '',
			stock: 'plain',
			default_width: 'half',
			default_rows: 1,
			definition: withCustom()
		});
		const parsed = parsePortableCard(validFile);
		expect(parsed.ok, parsed.ok ? '' : parsed.message).toBe(true);
		if (parsed.ok) {
			expect(parsed.card.definition.bands[0]?.columns[0]?.blocks[0]?.code?.height).toBe(112);
		}

		const badCode = JSON.stringify({
			format: 'droppedneedle.card',
			version: 1,
			title: 'Bad',
			definition: {
				version: 1,
				bands: [
					{ id: 'b', columns: [{ blocks: [{ id: 'c1', kind: 'custom', code: { html: 123 } }] }] }
				]
			}
		});
		expect(parsePortableCard(badCode).ok).toBe(false);
	});

	it('clears hide_when_empty on non-data blocks when removeSource unbinds them', () => {
		const def: VisualCardDefinition = {
			version: 1,
			sources: [{ id: 'a', read: 'library.albums', params: { limit: 1 } }],
			bands: [
				{
					id: 'band1',
					ratio: '1',
					columns: [
						{
							blocks: [
								{
									id: 'k1',
									kind: 'kicker',
									source: 'a',
									field: 'artist',
									options: { hide_when_empty: true }
								},
								{
									id: 's1',
									kind: 'shelf',
									source: 'a',
									options: { hide_when_empty: true }
								}
							]
						}
					]
				}
			]
		};
		removeSource(def, 'a');
		const [kicker, shelf] = def.bands[0]!.columns[0]!.blocks;
		expect(kicker?.source).toBeUndefined();
		expect(kicker?.options).toBeUndefined();
		expect(shelf?.source).toBeUndefined();
		expect(shelf?.options).toEqual({ hide_when_empty: true });
	});
});

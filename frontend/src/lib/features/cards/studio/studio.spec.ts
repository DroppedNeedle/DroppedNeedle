import { describe, expect, it } from 'vitest';
import { clampPatchToCardCaps, parseBlockPaste } from './blockPaste';
import { DEFAULT_CUSTOM_BLOCK_HTML, StudioDraft } from './studio.svelte';

function threeBlockDraft(): StudioDraft {
	const draft = new StudioDraft();
	draft.open(
		{
			title: 'Test',
			stock: 'plain',
			definition: {
				version: 1,
				sources: [],
				bands: [
					{
						id: 'band1',
						ratio: '1',
						columns: [
							{
								blocks: [
									{ id: 'k1', kind: 'kicker', text: 'One' },
									{ id: 'k2', kind: 'headline', text: 'Two' },
									{ id: 'k3', kind: 'note', text: 'Three' }
								]
							}
						]
					}
				]
			}
		},
		false
	);
	return draft;
}

describe('StudioDraft drag-and-drop moves', () => {
	it('reorders within a column, adjusting for downward shifts and ignoring no-ops', () => {
		const draft = threeBlockDraft();
		const ids = () => draft.definition.bands[0]!.columns[0]!.blocks.map((b) => b.id);

		// Dropping right before or right after itself is a no-op.
		expect(draft.dropMove('k1', { band: 0, column: 0, index: 0 })).toBe(false);
		expect(draft.dropMove('k1', { band: 0, column: 0, index: 1 })).toBe(false);
		expect(ids()).toEqual(['k1', 'k2', 'k3']);

		// Dragging k1 to the end (visual index 3) places it after k3.
		expect(draft.dropMove('k1', { band: 0, column: 0, index: 3 })).toBe(true);
		expect(ids()).toEqual(['k2', 'k3', 'k1']);

		// Dragging k1 back before k2 (index 0) puts it first again.
		expect(draft.dropMove('k1', { band: 0, column: 0, index: 0 })).toBe(true);
		expect(ids()).toEqual(['k1', 'k2', 'k3']);
	});

	it('splits a band side by side on left/right edge drops up to three columns', () => {
		const draft = threeBlockDraft();

		// Drag k3 onto right edge of 1-column band -> 1:1 with [k1, k2] | [k3].
		expect(draft.splitDrop('k3', 0, 'right')).toBe(true);
		expect(draft.definition.bands[0]!.ratio).toBe('1:1');
		expect(draft.definition.bands[0]!.columns.map((c) => c.blocks.map((b) => b.id))).toEqual([
			['k1', 'k2'],
			['k3']
		]);

		// Splitting the sole block in column 1 is refused so no phantom empty column is created.
		expect(draft.splitDrop('k3', 0, 'left')).toBe(false);

		// Drag k2 onto left edge -> 1:1:1 with [k2] | [k1] | [k3].
		expect(draft.splitDrop('k2', 0, 'left')).toBe(true);
		expect(draft.definition.bands[0]!.ratio).toBe('1:1:1');
		expect(draft.definition.bands[0]!.columns.map((c) => c.blocks.map((b) => b.id))).toEqual([
			['k2'],
			['k1'],
			['k3']
		]);

		// Already 3 columns -> refuses further splitting.
		expect(draft.splitDrop('k2', 0, 'right')).toBe(false);
	});

	it('drops a block into a new band below up to the 4-band limit', () => {
		const draft = threeBlockDraft();
		expect(draft.dropInNewBand('k3')).toBe(true);
		expect(draft.definition.bands).toHaveLength(2);
		expect(draft.definition.bands[1]!.columns[0]!.blocks.map((b) => b.id)).toEqual(['k3']);

		draft.addBand('1');
		draft.addBand('1');
		expect(draft.definition.bands).toHaveLength(4);
		expect(draft.dropInNewBand('k2')).toBe(false);
	});
});

describe('StudioDraft new Shelf source default', () => {
	it('starts a brand-new albums source with limit 4 for Shelf while keeping Cover at 1', () => {
		const shelfDraft = new StudioDraft();
		const shelf = shelfDraft.add('shelf');
		expect(shelf?.source).toBe('a');
		expect(shelfDraft.definition.sources[0]?.read).toBe('library.albums');
		expect(shelfDraft.definition.sources[0]?.params?.limit).toBe(4);

		const coverDraft = new StudioDraft();
		const cover = coverDraft.add('cover');
		expect(cover?.source).toBe('a');
		expect(coverDraft.definition.sources[0]?.read).toBe('library.albums');
		expect(coverDraft.definition.sources[0]?.params?.limit).toBe(1);
	});
});

describe('StudioDraft custom code blocks', () => {
	it('adds and duplicates custom blocks up to the 3-block cap and updates code reactively', () => {
		const draft = new StudioDraft();
		const b1 = draft.add('custom');
		expect(b1?.kind).toBe('custom');
		expect(b1?.text).toBe('Custom block');
		expect(b1?.code?.html).toBe(DEFAULT_CUSTOM_BLOCK_HTML);
		expect(b1?.code?.height).toBe(112);

		draft.updateCustomCode(b1!.id, {
			height: 168,
			reads: ['library.stats'],
			does: ['play'],
			storage: true
		});
		expect(draft.block?.code?.height).toBe(168);
		expect(draft.block?.code?.reads).toEqual(['library.stats']);
		expect(draft.block?.code?.does).toEqual(['play']);
		expect(draft.block?.code?.storage).toBe(true);

		expect(draft.add('custom')).not.toBeNull();
		draft.duplicate(b1!.id);
		expect(draft.definition.bands[0]!.columns[0]!.blocks).toHaveLength(3);

		// Fourth add or duplicate is refused with the clear cap message.
		expect(draft.add('custom')).toBeNull();
		expect(draft.status).toBe('A Studio card holds 3 custom blocks at most.');
		draft.duplicate(b1!.id);
		expect(draft.definition.bands[0]!.columns[0]!.blocks).toHaveLength(3);
		expect(draft.status).toBe('A Studio card holds 3 custom blocks at most.');
	});

	it('imports capabilities from a pasted dn-block manifest and strips the script tag', () => {
		const pasted = `Here is your block:
\`\`\`html
<script type="application/json" id="dn-block">
{
  "height": 168,
  "reads": ["library.stats", "smart_playlists.list", "admin.health"],
  "does": ["play"],
  "storage": true,
  "feeds": ["news"]
}
</script>
<div id="out">Hi</div>
\`\`\``;

		const res = parseBlockPaste(pasted, { house: true, isAdmin: false });
		expect(res.ok).toBe(true);
		if (!res.ok) return;
		expect(res.importedManifest).toBe(true);
		expect(res.html).toBe('<div id="out">Hi</div>');
		expect(res.patch.height).toBe(168);
		// House + non-admin strips smart_playlists.* and admin.* automatically.
		expect(res.patch.reads).toEqual(['library.stats']);
		expect(res.patch.does).toEqual(['play']);
		expect(res.patch.storage).toBe(true);
		expect(res.patch.feeds).toEqual(['news']);
	});

	it('clamps pasted reads, plugins, and feeds to card-wide caps without over-counting duplicate sources', () => {
		const clamped = clampPatchToCardCaps(
			{
				reads: [
					'library.stats',
					'library.artists',
					'library.tracks',
					'library.genres',
					'library.decades',
					'library.formats',
					'player.now',
					'discover.pick'
				],
				plugins: Array.from({ length: 4 }, (_, i) => ({
					plugin: 'demo',
					method: 'GET' as const,
					path: `p${i}`
				})),
				feeds: ['f1', 'f2', 'f3', 'f4']
			},
			{
				version: 1,
				// Two sources both read `library.albums`; deduplicated they take 1 of 8 read slots.
				sources: [
					{ id: 'a', read: 'library.albums', params: {} },
					{ id: 'b', read: 'library.albums', params: {} }
				],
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
										code: {
											html: '<div>other</div>',
											height: 112,
											reads: [],
											does: [],
											storage: false,
											plugins: Array.from({ length: 6 }, (_, i) => ({
												plugin: 'other',
												method: 'GET' as const,
												path: `o${i}`
											})),
											feeds: ['existing-a', 'existing-b']
										}
									},
									{ id: 'c2', kind: 'custom', code: { html: '<div>target</div>', height: 112 } }
								]
							}
						]
					}
				]
			},
			'c2'
		);

		// 1 unique read from sources -> 7 new reads fit (out of 8 pasted).
		expect(clamped.reads).toHaveLength(7);
		// 6 plugins on c1 -> 2 new plugins fit (cap 8).
		expect(clamped.plugins).toHaveLength(2);
		// 2 feeds on c1 -> 2 new feeds fit (cap 4).
		expect(clamped.feeds).toEqual(['f1', 'f2']);
	});
});

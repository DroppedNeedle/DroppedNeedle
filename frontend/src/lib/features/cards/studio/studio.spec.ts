import { describe, expect, it } from 'vitest';
import { StudioDraft } from './studio.svelte';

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

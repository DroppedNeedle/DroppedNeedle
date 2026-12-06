<!--
	A Studio-only placeholder for a block that would otherwise render empty DOM
	(unbound source, empty source, failed read, or blank text). Keeps every
	block visible, selectable, and draggable inside the editor without changing
	live Home rendering.
-->
<script lang="ts">
	import type { BlockData } from '../blockData';
	import { BLOCK_LABELS, DATA_BLOCKS, needsBinding, type VisualBlock } from '../document';
	import { emptyLine } from '../sources';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const reason = $derived.by(() => {
		if (data.status === 'unbound' && data.source) {
			return needsBinding(data.source) === 'artist' ? 'Pick an artist' : 'Pick a list';
		}
		if (data.status === 'failed') return 'Could not load source';
		if (data.status === 'unavailable') return 'Unavailable';
		if (!data.source) {
			if (DATA_BLOCKS.has(block.kind)) return 'Add a source to fill';
			if (block.kind === 'note') return 'Empty note';
			if (block.kind === 'headline') return 'Empty headline';
			if (block.kind === 'kicker') return 'Empty kicker';
			return 'Empty block';
		}
		if (data.status === 'ready') {
			const count = data.answer?.items.length ?? 0;
			if (count === 0) {
				if (block.kind === 'meter') return 'No meter on this source';
				if (block.kind === 'figure') return 'No figure on this source';
				return emptyLine(data.source);
			}
			if (block.kind === 'tags') return 'No tags on this item';
			if (block.kind === 'buttons') return 'No actions for this item';
			if (block.kind === 'cover') return 'No cover on this item';
			if (block.kind === 'meter') return 'No meter on this source';
			if (block.kind === 'figure') return 'No figure on this source';
			if (block.kind === 'headline' || block.kind === 'kicker') return 'No text for this field';
			return emptyLine(data.source);
		}
		return DATA_BLOCKS.has(block.kind) ? 'Add a source to fill' : 'Empty block';
	});
</script>

<div class="dn-vc-stub" data-kind={block.kind}>
	<span class="dn-vc-stub__label">{BLOCK_LABELS[block.kind]}</span>
	<span class="dn-vc-stub__why">{reason}</span>
</div>

<!--
	Empty-state and Studio placeholder for a block with nothing to draw.
	On live Home (and in Studio when `hide_when_empty` is off and a source is
	bound), renders a quiet solid frame with plain empty copy. In Studio when
	a block has no source or opts into `hide_when_empty`, renders a dashed
	stub so it stays selectable, draggable, and visually distinct.
-->
<script lang="ts">
	import { hidesWhenEmpty, type BlockData } from '../blockData';
	import { BLOCK_LABELS, DATA_BLOCKS, needsBinding, type VisualBlock } from '../document';
	import { emptyLine, kindOf } from '../sources';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const hideOnHome = $derived(hidesWhenEmpty(block));
	const liveLook = $derived(Boolean(data.source) && !hideOnHome);

	const reason = $derived.by(() => {
		if (data.status === 'unbound' && data.source) {
			const pick = needsBinding(data.source) === 'artist' ? 'Pick an artist' : 'Pick a list';
			return data.editing && hideOnHome ? `${pick} · Hidden when empty` : pick;
		}
		if (data.status === 'failed') {
			return data.editing && hideOnHome
				? 'Could not load source · Hidden when empty'
				: 'Could not load source';
		}
		if (data.status === 'unavailable') {
			return data.editing && hideOnHome ? 'Unavailable · Hidden when empty' : 'Unavailable';
		}
		if (!data.source) {
			if (DATA_BLOCKS.has(block.kind)) {
				return data.editing && hideOnHome
					? 'Add a source to fill · Hidden when empty'
					: 'Add a source to fill';
			}
			if (block.kind === 'note') return 'Empty note';
			if (block.kind === 'headline') return 'Empty headline';
			if (block.kind === 'kicker') return 'Empty kicker';
			return 'Empty block';
		}
		if (data.editing && hideOnHome) return 'Hidden when empty';
		if (data.status === 'ready') {
			const count = data.answer?.items.length ?? 0;
			if (count === 0) {
				if (block.kind === 'meter') {
					return kindOf(data.source.read) === 'artist_albums'
						? emptyLine(data.source)
						: 'No meter available';
				}
				if (block.kind === 'figure') return 'No figure available';
				return emptyLine(data.source);
			}
			if (block.kind === 'tags') return 'No tags';
			if (block.kind === 'buttons') return 'No actions';
			if (block.kind === 'cover') return 'No cover';
			if (block.kind === 'meter') return 'No meter';
			if (block.kind === 'figure') return 'No figure';
			if (block.kind === 'headline' || block.kind === 'kicker') return 'No text';
			return emptyLine(data.source);
		}
		return emptyLine(data.source);
	});
</script>

<div class="dn-vc-stub" class:dn-vc-stub--live={liveLook} data-kind={block.kind}>
	<span class="dn-vc-stub__label">{BLOCK_LABELS[block.kind]}</span>
	<span class="dn-vc-stub__why">{reason}</span>
</div>

<!-- A kicker: a short mono caps label, its own words or a field of its source. -->
<script lang="ts">
	import { hidesWhenEmpty, kickerText, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const hiddenEmpty = $derived(
		hidesWhenEmpty(block) && Boolean(data.source) && !block.text?.trim() && !data.item
	);
	const text = $derived(hiddenEmpty ? '' : kickerText(block, data));
</script>

{#if text}
	<p class="dn-vc-kicker">{text}</p>
{:else if data.editing || (data.source && !hidesWhenEmpty(block))}
	<BlockStub {block} {data} />
{/if}

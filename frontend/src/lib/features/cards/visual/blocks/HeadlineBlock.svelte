<!--
	A headline: Anton capitals that wrap and never cut a word off, a step
	smaller in a narrow card. Its own words, or the field it shows.
-->
<script lang="ts">
	import { headlineText, hidesWhenEmpty, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const text = $derived(headlineText(block, data.item));
	const href = $derived(data.live && !block.text?.trim() ? data.item?.href : null);
</script>

{#if text}
	<h3 class="dn-vc-headline" data-look={data.look}>
		{#if href}<a {href}>{text}</a>{:else}{text}{/if}
	</h3>
{:else if data.editing || (data.source && !hidesWhenEmpty(block))}
	<BlockStub {block} {data} />
{/if}

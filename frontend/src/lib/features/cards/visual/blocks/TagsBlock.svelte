<!--
	Tags: the item's format (acid when lossless), genre, year and whether
	the library holds it. A narrow card keeps the first two.
-->
<script lang="ts">
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { hidesWhenEmpty, tagsOf, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const tags = $derived(tagsOf(data.item, data.look));
</script>

{#if tags.length}
	<div class="dn-vc-tags">
		{#each tags as tag (tag.text)}
			<StatusChip size="xs" tone={tag.lossless ? 'action' : 'neutral'}>{tag.text}</StatusChip>
		{/each}
	</div>
{:else if data.editing || (data.source && !hidesWhenEmpty(block))}
	<BlockStub {block} {data} />
{/if}

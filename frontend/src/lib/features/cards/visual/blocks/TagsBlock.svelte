<!--
	Tags: the item's format (acid when lossless), genre, year and whether
	the library holds it. A narrow card keeps the first two.
-->
<script lang="ts">
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import type { BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const tags = $derived.by(() => {
		const item = data.item;
		if (!item) return [];
		const list: { text: string; lossless: boolean }[] = [];
		if (item.format) list.push({ text: item.format.toUpperCase(), lossless: item.lossless });
		if (item.genre) list.push({ text: item.genre, lossless: false });
		if (item.year) list.push({ text: String(item.year), lossless: false });
		if (item.inLibrary && item.kind !== 'album' && item.kind !== 'track') {
			list.push({ text: 'In library', lossless: false });
		}
		// a genre tagged the same as the format or year shows once
		const unique = list.filter(
			(tag, index) => list.findIndex((other) => other.text === tag.text) === index
		);
		return data.look === 'narrow' ? unique.slice(0, 2) : unique;
	});
</script>

{#if tags.length}
	<div class="dn-vc-tags">
		{#each tags as tag (tag.text)}
			<StatusChip size="xs" tone={tag.lossless ? 'action' : 'neutral'}>{tag.text}</StatusChip>
		{/each}
	</div>
{:else if data.editing}
	<BlockStub {block} {data} />
{/if}

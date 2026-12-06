<!--
	A meter: a real share as a bar (the lossless share), or an artist's
	albums on a rule with a slot where the missing one goes. A narrow card
	says it in words only.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import GapShelf from '$lib/ui/GapShelf.svelte';
	import { hidesWhenEmpty, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import type { VisualItem } from '../sources';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const meter = $derived(data.meter);
</script>

{#snippet cover(entry: { item: VisualItem })}
	{#if entry.item.art?.kind === 'album'}
		<AlbumImage
			albumId={entry.item.art.albumId}
			mbid={entry.item.art.mbid ?? ''}
			available={entry.item.art.available}
			artMissing={entry.item.art.artMissing}
			alt=""
			size="xs"
			className="h-full w-full"
		/>
	{/if}
{/snippet}

{#if meter}
	<div class="dn-vc-meter">
		{#if data.look !== 'narrow'}
			{#if meter.kind === 'bar'}
				<div class="dn-vc-meter__bar" role="img" aria-label={meter.sentence}>
					<i style:width="{Math.round(meter.share * 100)}%"></i>
				</div>
			{:else if meter.held.length}
				<GapShelf items={meter.held} year={meter.year} label={meter.sentence} {cover} most={6} />
			{/if}
		{/if}
		<p class="dn-vc-meter__line">{meter.sentence}</p>
	</div>
{:else if data.editing || (data.source && !hidesWhenEmpty(block))}
	<BlockStub {block} {data} />
{/if}

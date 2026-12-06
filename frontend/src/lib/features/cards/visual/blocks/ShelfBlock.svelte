<!--
	A shelf: the source's items as a numbered list, or as a strip of covers
	from the medium look up when asked.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import ShelfRow from '$lib/ui/ShelfRow.svelte';
	import { hidesWhenEmpty, textOption, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import type { VisualItem } from '../sources';
	import BlockStub from './BlockStub.svelte';

	let { block, data, maxItems }: { block: VisualBlock; data: BlockData; maxItems?: number } =
		$props();

	const allItems = $derived(data.answer?.items ?? []);
	const items = $derived(
		maxItems !== undefined && maxItems >= 0 ? allItems.slice(0, maxItems) : allItems
	);
	const covers = $derived(textOption(block, 'show', 'list') === 'covers' && data.look !== 'narrow');
</script>

{#snippet picture(item: VisualItem, size: 'xs' | 'sm')}
	{#if item.art?.kind === 'artist'}
		<ArtistImage
			mbid={item.art.mbid ?? ''}
			localId={item.art.localId ?? null}
			artMissing={item.art.artMissing}
			alt=""
			{size}
			rounded="full"
			className="h-full w-full"
		/>
	{:else if item.art}
		<AlbumImage
			albumId={item.art.albumId}
			mbid={item.art.mbid ?? ''}
			available={item.art.available}
			customUrl={item.art.customUrl ?? null}
			artMissing={item.art.artMissing}
			alt=""
			{size}
			className="h-full w-full"
		/>
	{/if}
{/snippet}

{#if items.length}
	{#if covers}
		<ul class="dn-vc-covers">
			{#each items as item (item.key)}
				<li>
					<svelte:element
						this={data.live && item.href ? 'a' : 'div'}
						href={data.live ? item.href : undefined}
						class="dn-vc-covers__art"
						title={item.title}
					>
						{@render picture(item, 'sm')}
						<span class="sr-only">{item.title}</span>
					</svelte:element>
				</li>
			{/each}
		</ul>
	{:else}
		<ol class="dn-vc-shelf">
			{#each items as item, i (item.key)}
				<ShelfRow
					number={i + 1}
					title={item.title}
					href={data.live ? item.href : null}
					byline={item.kind === 'artist' ? item.fields.albums : item.fields.artist}
					round={item.art?.kind === 'artist'}
				>
					{#snippet art()}{@render picture(item, 'xs')}{/snippet}
				</ShelfRow>
			{/each}
		</ol>
	{/if}
{:else if data.editing || (data.source && !hidesWhenEmpty(block))}
	<BlockStub {block} {data} />
{/if}

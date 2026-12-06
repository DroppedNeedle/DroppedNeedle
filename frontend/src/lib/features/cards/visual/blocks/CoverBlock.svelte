<!--
	A cover: the item's album cover, square and whole, in a sleeve with its
	record from the medium look up when asked; an artist's picture round.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import VinylSleeve from '$lib/ui/VinylSleeve.svelte';
	import { hidesWhenEmpty, option, textOption, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const art = $derived(data.item?.art ?? null);
	const size = $derived(textOption(block, 'size', 'md'));
	const sleeve = $derived(option(block, 'sleeve') === true && data.look !== 'narrow');
	const href = $derived(data.live ? data.item?.href : null);
	const alt = $derived(data.item?.title ?? '');
</script>

{#snippet image()}
	{#if art?.kind === 'artist'}
		<ArtistImage
			mbid={art.mbid ?? ''}
			localId={art.localId ?? null}
			artMissing={art.artMissing}
			{alt}
			size="full"
			rounded="full"
			className="h-full w-full"
		/>
	{:else if art}
		<AlbumImage
			albumId={art.albumId}
			mbid={art.mbid ?? ''}
			available={art.available}
			customUrl={art.customUrl ?? null}
			artMissing={art.artMissing}
			{alt}
			size="full"
			className="h-full w-full"
		/>
	{/if}
{/snippet}

{#if art}
	<svelte:element
		this={href ? 'a' : 'div'}
		{href}
		class="dn-vc-cover"
		class:dn-vc-cover--sleeve={sleeve}
		data-size={size}
	>
		{#if sleeve}
			<VinylSleeve class="dn-vc-cover__sleeve">{@render image()}</VinylSleeve>
		{:else}
			{@render image()}
		{/if}
	</svelte:element>
{:else if data.editing || (data.source && !hidesWhenEmpty(block))}
	<BlockStub {block} {data} />
{/if}

<!--
	Now playing: the cover, the song and where it sits in the queue ("TRACK
	3 OF 9"). Nothing at all while nothing plays.
-->
<script lang="ts">
	import { Disc3 } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import type { BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const item = $derived(data.item);
	const player = $derived(data.answer?.player ?? null);
</script>

{#if item}
	<div class="dn-vc-now">
		{#if item.art?.kind === 'album'}
			<span class="dn-vc-now__art">
				<AlbumImage
					albumId={item.art.albumId}
					artMissing={item.art.artMissing}
					alt=""
					size="sm"
					className="h-full w-full"
				/>
			</span>
		{/if}
		<span class="min-w-0">
			<span class="dn-vc-now__title">{item.title}</span>
			{#if item.fields.artist && data.look !== 'narrow'}
				<span class="dn-vc-now__by">{item.fields.artist}</span>
			{/if}
			{#if player && player.length > 0}
				<span class="dn-vc-kicker">Track {player.index} of {player.length}</span>
			{/if}
		</span>
	</div>
{:else if data.editing}
	{#if !data.source || data.status === 'failed' || data.status === 'unavailable'}
		<BlockStub {block} {data} />
	{:else}
		<div class="dn-vc-now dn-vc-now--stub">
			<span class="dn-vc-now__art dn-vc-now__art--stub" aria-hidden="true">
				<Disc3 class="size-5" />
			</span>
			<span class="min-w-0">
				<span class="dn-vc-now__title">Nothing playing</span>
				<span class="dn-vc-now__by">Updates live while music plays</span>
			</span>
		</div>
	{/if}
{/if}

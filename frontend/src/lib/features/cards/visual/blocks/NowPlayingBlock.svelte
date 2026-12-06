<!--
	Now playing: the cover, the song and where it sits in the queue ("TRACK
	3 OF 9"). Nothing at all while nothing plays.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import type { BlockData } from '../blockData';

	let { data }: { data: BlockData } = $props();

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
{/if}

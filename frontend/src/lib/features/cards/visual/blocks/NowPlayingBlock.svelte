<!--
	Now playing: the cover, the song and where it sits in the queue ("TRACK
	3 OF 9"), or a quiet empty frame while nothing plays unless hidden.
-->
<script lang="ts">
	import { Disc3 } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { hidesWhenEmpty, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const item = $derived(data.item);
	const player = $derived(data.answer?.player ?? null);
	const hideOnHome = $derived(hidesWhenEmpty(block));
	const hiddenCue = $derived(data.editing && hideOnHome);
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
		<span class="dn-vc-now__what">
			<span class="dn-vc-now__title">{item.title}</span>
			{#if item.fields.artist && data.look !== 'narrow'}
				<span class="dn-vc-now__by">{item.fields.artist}</span>
			{/if}
			{#if player && player.length > 0}
				<span class="dn-vc-kicker">Track {player.index} of {player.length}</span>
			{/if}
		</span>
	</div>
{:else if !data.source || data.status === 'failed' || data.status === 'unavailable'}
	{#if data.editing || (data.source && !hideOnHome)}
		<BlockStub {block} {data} />
	{/if}
{:else if data.editing || !hideOnHome}
	<div class="dn-vc-now" class:dn-vc-now--stub={hiddenCue} class:dn-vc-now--empty={!hiddenCue}>
		<span
			class="dn-vc-now__art"
			class:dn-vc-now__art--stub={hiddenCue}
			class:dn-vc-now__art--empty={!hiddenCue}
			aria-hidden="true"
		>
			<Disc3 class="size-5" />
		</span>
		<span class="dn-vc-now__what">
			<span class="dn-vc-now__title">Nothing playing</span>
			<span class="dn-vc-now__by">
				{hiddenCue ? 'Hidden when empty' : 'Updates live while music plays'}
			</span>
		</span>
	</div>
{/if}

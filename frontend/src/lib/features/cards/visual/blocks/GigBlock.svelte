<!--
	A gig: the next show from an artist the person follows, as a ticket with
	the date in Anton beside the artist, venue and city. A narrow card keeps
	the date and the city.
-->
<script lang="ts">
	import type { BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const item = $derived(data.item);
	const gig = $derived(item?.gig ?? null);
	const narrow = $derived(data.look === 'narrow');
</script>

{#if item && gig}
	<svelte:element
		this={data.live && item.href ? 'a' : 'div'}
		href={data.live ? item.href : undefined}
		class="dn-vc-gig"
	>
		<span class="dn-vc-gig__date">
			<span class="dn-vc-gig__wd">{gig.weekday}</span>
			<b>{gig.day}</b>
			<span class="dn-vc-gig__mo">{gig.month}</span>
		</span>
		<span class="dn-vc-gig__what">
			{#if !narrow}
				<span class="dn-vc-gig__artist">{item.title}</span>
				{#if item.fields.venue}<span class="dn-vc-gig__venue">{item.fields.venue}</span>{/if}
			{/if}
			<span class="dn-vc-kicker">{gig.place}</span>
		</span>
	</svelte:element>
{:else if data.editing}
	{#if !data.source || data.status === 'failed' || data.status === 'unavailable'}
		<BlockStub {block} {data} />
	{:else}
		<div class="dn-vc-gig dn-vc-gig--stub">
			<span class="dn-vc-gig__date">
				<b>--</b>
				<span class="dn-vc-gig__mo">GIG</span>
			</span>
			<span class="dn-vc-gig__what">
				<span class="dn-vc-gig__artist">No upcoming gigs</span>
				<span class="dn-vc-gig__venue">Next show from artists you follow</span>
			</span>
		</div>
	{/if}
{/if}

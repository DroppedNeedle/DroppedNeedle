<!--
	A gig: the next show from an artist the person follows, as a ticket with
	the date in Anton beside the artist, venue and city. A narrow card keeps
	the date and the city.
-->
<script lang="ts">
	import type { BlockData } from '../blockData';

	let { data }: { data: BlockData } = $props();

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
{/if}

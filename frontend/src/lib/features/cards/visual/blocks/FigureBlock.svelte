<!--
	A figure: one count from its source on a barcode ticket, its word beside
	it. A narrow card prints the figure alone.
-->
<script lang="ts">
	import BarcodeTicket from '$lib/ui/BarcodeTicket.svelte';
	import { sourceName, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const figure = $derived.by(() => {
		const figures = data.answer?.figures ?? {};
		return figures[block.field ?? ''] ?? Object.values(figures)[0] ?? null;
	});
	const unit = $derived(block.text?.trim() || figure?.unit || '');
	const line = $derived(data.source ? sourceName(data.source) : '');
</script>

{#if figure}
	{#if data.look === 'narrow'}
		<p class="dn-vc-figure">
			<b>{figure.value}</b>
			<span>{unit}</span>
		</p>
	{:else}
		<BarcodeTicket
			figure={figure.value}
			lines={[unit, line]}
			spoken="{figure.value} {unit}"
			class="dn-vc-ticket"
		/>
	{/if}
{:else if data.editing}
	<BlockStub {block} {data} />
{/if}

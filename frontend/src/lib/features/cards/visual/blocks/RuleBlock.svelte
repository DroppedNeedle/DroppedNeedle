<!--
	A rule: a hairline, a dotted line, or the card's one barcode. A second
	barcode in a card draws as a hairline.
-->
<script lang="ts">
	import BarcodeOrnament from '$lib/ui/BarcodeOrnament.svelte';
	import { textOption, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const look = $derived(textOption(block, 'look', 'hairline'));
</script>

{#if data.barcode}
	<BarcodeOrnament keepOnPhone class="dn-vc-barcode" />
{:else}
	<hr class="dn-vc-rule" class:dn-vc-rule--dotted={look === 'dotted'} />
{/if}

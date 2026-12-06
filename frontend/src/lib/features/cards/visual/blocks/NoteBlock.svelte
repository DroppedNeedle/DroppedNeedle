<!--
	A note: a short line of plain text, on a tape or as a callout. Static
	words only.
-->
<script lang="ts">
	import Card from '$lib/ui/Card.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import { textOption, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const text = $derived(block.text?.trim() ?? '');
	const look = $derived(textOption(block, 'look', 'plain'));
</script>

{#if text}
	{#if look === 'tape'}
		<Tape look="ink" size="sm" class="dn-vc-note-tape">{text}</Tape>
	{:else if look === 'acid'}
		<Tape look="acid" size="sm" class="dn-vc-note-tape">{text}</Tape>
	{:else if look === 'callout'}
		<Card variant="note" padding="sm"><p class="dn-vc-note">{text}</p></Card>
	{:else}
		<p class="dn-vc-note">{text}</p>
	{/if}
{:else if data.editing}
	<BlockStub {block} {data} />
{/if}

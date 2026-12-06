<!--
	One block of a Studio card, drawn by its kind. A block whose source is
	still reading holds a quiet shape of its size; one whose source failed
	or answered nothing draws nothing.
-->
<script lang="ts">
	import type { BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import ButtonsBlock from './ButtonsBlock.svelte';
	import CoverBlock from './CoverBlock.svelte';
	import CustomBlock, { type CustomBlockHost } from './CustomBlock.svelte';
	import FigureBlock from './FigureBlock.svelte';
	import GigBlock from './GigBlock.svelte';
	import HeadlineBlock from './HeadlineBlock.svelte';
	import KickerBlock from './KickerBlock.svelte';
	import MeterBlock from './MeterBlock.svelte';
	import NoteBlock from './NoteBlock.svelte';
	import NowPlayingBlock from './NowPlayingBlock.svelte';
	import RuleBlock from './RuleBlock.svelte';
	import ShelfBlock from './ShelfBlock.svelte';
	import TagsBlock from './TagsBlock.svelte';

	let {
		block,
		data,
		maxItems,
		customHost
	}: {
		block: VisualBlock;
		data: BlockData;
		maxItems?: number;
		customHost?: CustomBlockHost;
	} = $props();

	const hasStaticText = $derived(
		(block.kind === 'headline' || block.kind === 'kicker') && Boolean(block.text?.trim())
	);
	const waiting = $derived(block.kind !== 'custom' && data.status === 'loading' && !hasStaticText);
</script>

{#if waiting}
	<div class="dn-vc-wait" data-kind={block.kind} aria-hidden="true"></div>
{:else if block.kind === 'kicker'}
	<KickerBlock {block} {data} />
{:else if block.kind === 'headline'}
	<HeadlineBlock {block} {data} />
{:else if block.kind === 'note'}
	<NoteBlock {block} {data} />
{:else if block.kind === 'figure'}
	<FigureBlock {block} {data} />
{:else if block.kind === 'meter'}
	<MeterBlock {block} {data} />
{:else if block.kind === 'tags'}
	<TagsBlock {block} {data} />
{:else if block.kind === 'cover'}
	<CoverBlock {block} {data} />
{:else if block.kind === 'shelf'}
	<ShelfBlock {block} {data} {maxItems} />
{:else if block.kind === 'now_playing'}
	<NowPlayingBlock {block} {data} />
{:else if block.kind === 'gig'}
	<GigBlock {block} {data} />
{:else if block.kind === 'buttons'}
	<ButtonsBlock {block} {data} />
{:else if block.kind === 'custom' && customHost}
	<CustomBlock {block} look={data.look} host={customHost} />
{:else}
	<RuleBlock {block} {data} />
{/if}

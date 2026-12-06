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

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const waiting = $derived(data.status === 'loading' && !block.text?.trim());
</script>

{#if waiting}
	<div class="dn-vc-wait" data-kind={block.kind} aria-hidden="true"></div>
{:else if block.kind === 'kicker'}
	<KickerBlock {block} {data} />
{:else if block.kind === 'headline'}
	<HeadlineBlock {block} {data} />
{:else if block.kind === 'note'}
	<NoteBlock {block} />
{:else if block.kind === 'figure'}
	<FigureBlock {block} {data} />
{:else if block.kind === 'meter'}
	<MeterBlock {data} />
{:else if block.kind === 'tags'}
	<TagsBlock {data} />
{:else if block.kind === 'cover'}
	<CoverBlock {block} {data} />
{:else if block.kind === 'shelf'}
	<ShelfBlock {block} {data} />
{:else if block.kind === 'now_playing'}
	<NowPlayingBlock {data} />
{:else if block.kind === 'gig'}
	<GigBlock {data} />
{:else if block.kind === 'buttons'}
	<ButtonsBlock {block} {data} />
{:else}
	<RuleBlock {block} {data} />
{/if}

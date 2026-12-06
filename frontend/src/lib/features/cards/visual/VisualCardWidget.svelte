<!--
	One Studio card spot on Home: the card's saved document, fetched by its
	content hash, drawn natively at the spot's width and rows. Pure Studio
	blocks run no code; any embedded Custom code block runs inside a sealed
	frame gated by the page's content-security policy and safe start.
-->
<script lang="ts">
	import { MediaQuery } from 'svelte/reactivity';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import type { BoardLook, BoardWidth } from '$lib/ui/board/layout';
	import { getCardQuery, type CardStock } from '../queries/cards.svelte';
	import { clampPlateRows, plateHeightCss } from '../runtime/plate';
	import VisualCard from './VisualCard.svelte';
	import { createVisualData } from './data.svelte';
	import { fromWire, type VisualCardDefinition } from './document';

	interface Props {
		cardId: string;
		spotId?: string;
		contentHash: string | null;
		title: string;
		stock: CardStock;
		width: BoardWidth;
		rows: number;
		look: BoardLook;
		cspEnforced?: boolean;
		arranging?: boolean;
	}

	let {
		cardId,
		spotId,
		contentHash,
		title,
		stock,
		width,
		rows,
		look,
		cspEnforced = false,
		arranging = false
	}: Props = $props();

	const phone = new MediaQuery('max-width: 767px');
	const height = $derived(plateHeightCss(clampPlateRows(rows)));
	const detail = getCardQuery(
		() => cardId,
		() => contentHash
	);
	const definition = $derived.by((): VisualCardDefinition | null => {
		const saved = detail.data?.definition;
		if (!saved || saved.kind !== 'visual') return null;
		return fromWire(saved);
	});
	const data = createVisualData(() => definition?.sources ?? []);
</script>

<QueryBoundary query={detail} what={title}>
	{#snippet loading()}
		<div class="dn-vcw-wait" style:height aria-busy="true" aria-label={title}></div>
	{/snippet}
	{#snippet failed(_error, retry)}
		<div class="dn-vcw-note" style:height role="alert">
			<p class="dn-vcw-title">{title}</p>
			<p class="dn-vcw-copy">Could not load this item.</p>
			<Button variant="caps-link" size="xs" onclick={retry}>Retry</Button>
		</div>
	{/snippet}
	{#snippet children(card)}
		{#if definition}
			<VisualCard
				{definition}
				title={card.title}
				stock={card.stock ?? stock}
				{width}
				rows={clampPlateRows(rows)}
				{look}
				phone={phone.current}
				{height}
				fitContent
				{data}
				{cardId}
				{spotId}
				{cspEnforced}
				{arranging}
			/>
		{:else}
			<div class="dn-vcw-note" style:height role="status">
				<p class="dn-vcw-title">{title}</p>
				<p class="dn-vcw-copy">Could not display this item.</p>
			</div>
		{/if}
	{/snippet}
</QueryBoundary>

<style>
	.dn-vcw-wait {
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
	}
	.dn-vcw-note {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		gap: 0.5rem;
		padding: 1rem 1.25rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
	}
	.dn-vcw-title {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-vcw-copy {
		margin: 0;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
</style>

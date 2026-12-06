<!--
	Tiny Home board wrapper for custom card spots. Keeps Home's initial bundle
	clean by importing `CodeCardWidget` or `VisualCardWidget` only when a
	spot of that kind is on the board.
-->
<script lang="ts">
	import type { Component } from 'svelte';
	import Button from '$lib/ui/Button.svelte';
	import type { BoardLook } from '$lib/ui/board/layout';
	import { clampPlateRows, plateHeightCss } from '$lib/features/cards/runtime/plate';
	import type { CardSpotEntry } from '../state/widgets';

	interface CodeWidgetProps {
		cardId: string;
		spotId: string;
		contentHash: string | null;
		title: string;
		stock: NonNullable<CardSpotEntry['card_stock']>;
		width: CardSpotEntry['width'];
		rows: number;
		look: BoardLook;
		capabilities: NonNullable<CardSpotEntry['card_capabilities']> | null;
		settings: CardSpotEntry['settings'] | null;
		cspEnforced: boolean;
		arranging?: boolean;
	}

	interface VisualWidgetProps {
		cardId: string;
		spotId?: string;
		contentHash: string | null;
		title: string;
		stock: NonNullable<CardSpotEntry['card_stock']>;
		width: CardSpotEntry['width'];
		rows: number;
		look: BoardLook;
		cspEnforced?: boolean;
		arranging?: boolean;
	}

	interface Props {
		entry: CardSpotEntry;
		look: BoardLook;
		rows: number;
		arranging?: boolean;
		cspEnforced?: boolean;
	}

	let { entry, look, rows, arranging = false, cspEnforced = false }: Props = $props();

	let CodeWidget = $state<Component<CodeWidgetProps> | null>(null);
	let VisualWidget = $state<Component<VisualWidgetProps> | null>(null);
	let loadFailed = $state(false);
	let attempt = $state(0);

	const isCode = $derived(entry.card_kind === 'code');
	const isVisual = $derived(entry.card_kind === 'visual');
	const title = $derived(entry.card_title ?? 'Custom item');
	const clampedRows = $derived(clampPlateRows(rows));
	const slotHeight = $derived(plateHeightCss(clampedRows));

	$effect(() => {
		void attempt;
		if (!isCode || CodeWidget) return;
		let gone = false;
		loadFailed = false;
		import('$lib/features/cards/runtime/CodeCardWidget.svelte')
			.then((mod) => {
				if (!gone) CodeWidget = mod.default as unknown as Component<CodeWidgetProps>;
			})
			.catch(() => {
				if (!gone) loadFailed = true;
			});
		return () => {
			gone = true;
		};
	});

	$effect(() => {
		void attempt;
		if (!isVisual || VisualWidget) return;
		let gone = false;
		loadFailed = false;
		import('$lib/features/cards/visual/VisualCardWidget.svelte')
			.then((mod) => {
				if (!gone) VisualWidget = mod.default as unknown as Component<VisualWidgetProps>;
			})
			.catch(() => {
				if (!gone) loadFailed = true;
			});
		return () => {
			gone = true;
		};
	});
</script>

{#if isCode}
	{#if CodeWidget}
		<CodeWidget
			cardId={entry.card_id}
			spotId={entry.id}
			contentHash={entry.card_hash ?? null}
			{title}
			stock={entry.card_stock ?? 'plain'}
			width={entry.width}
			rows={clampedRows}
			{look}
			capabilities={entry.card_capabilities ?? null}
			settings={entry.settings ?? null}
			{cspEnforced}
			{arranging}
		/>
	{:else if loadFailed}
		<div class="dn-slot-fallback" style:height={slotHeight} role="alert">
			<p class="dn-slot-title">{title}</p>
			<Button variant="caps-link" size="xs" onclick={() => (attempt += 1)}>Retry</Button>
		</div>
	{:else}
		<div
			class="dn-slot-fallback"
			style:height={slotHeight}
			aria-busy="true"
			aria-label={title}
		></div>
	{/if}
{:else if isVisual}
	{#if VisualWidget}
		<VisualWidget
			cardId={entry.card_id}
			spotId={entry.id}
			contentHash={entry.card_hash ?? null}
			{title}
			stock={entry.card_stock ?? 'plain'}
			width={entry.width}
			rows={clampedRows}
			{look}
			{cspEnforced}
			{arranging}
		/>
	{:else if loadFailed}
		<div class="dn-slot-fallback" style:height={slotHeight} role="alert">
			<p class="dn-slot-title">{title}</p>
			<Button variant="caps-link" size="xs" onclick={() => (attempt += 1)}>Retry</Button>
		</div>
	{:else}
		<div
			class="dn-slot-fallback"
			style:height={slotHeight}
			aria-busy="true"
			aria-label={title}
		></div>
	{/if}
{:else}
	<div class="dn-slot-fallback" style:height={slotHeight}>
		<p class="dn-slot-title">{title}</p>
	</div>
{/if}

<style>
	.dn-slot-fallback {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		gap: 0.5rem;
		width: 100%;
		padding: 1rem 1.25rem;
		border-radius: var(--radius-box, 0.75rem);
		border: 1px solid var(--dn-line);
	}

	.dn-slot-title {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>

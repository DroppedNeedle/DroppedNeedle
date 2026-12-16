<!--
	Home board renderer for one Code Card spot. Guards against global CSP off,
	handles `?nocustomcards=1` safe start, fetches the card definition keyed by
	immutable `content_hash` through `QueryBoundary`, applies the stock plate
	frame (`plain`, `bordered`, or `paper`), and mounts `CodeCardFrame`.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import type { BoardLook, BoardWidth } from '$lib/ui/board/layout';
	import { authStore } from '$lib/stores/authStore.svelte';
	import {
		getCardQuery,
		type CardCapabilities,
		type CardSettingValue,
		type CardStock
	} from '../queries/cards.svelte';
	import CodeCardFrame from './CodeCardFrame.svelte';
	import { resolveCardSettings } from './manifest';
	import { clampPlateRows, plateHeightCss } from './plate';
	import type { CodeCardSurface } from './protocol';
	import { cardSafeStart } from './safeStart.svelte';
	import { FRAME_CSP_OFF, FRAME_PAUSED_ALL } from './theme';

	interface Props {
		cardId: string;
		spotId: string;
		contentHash: string | null;
		title: string;
		stock: CardStock;
		width: BoardWidth;
		rows: number;
		look: BoardLook;
		capabilities: CardCapabilities | null;
		settings: Record<string, CardSettingValue> | null;
		cspEnforced: boolean;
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
		capabilities,
		settings,
		cspEnforced,
		arranging = false
	}: Props = $props();

	const safeRows = $derived(clampPlateRows(rows));
	const plateHeight = $derived(plateHeightCss(safeRows));
	const surface = $derived<CodeCardSurface>(
		stock === 'bordered' || stock === 'paper' ? stock : 'plain'
	);

	const blockedByCsp = $derived(!cspEnforced);
	const pausedAll = $derived(cardSafeStart.allPaused);
	const shouldFetch = $derived(!blockedByCsp && !pausedAll && Boolean(cardId && contentHash));

	const detailQuery = getCardQuery(
		() => (shouldFetch ? cardId : null),
		() => (shouldFetch ? contentHash : null)
	);
</script>

<div
	class="dn-code-plate"
	class:dn-code-plate--bordered={surface === 'bordered'}
	class:dn-code-plate--paper={surface === 'paper'}
	class:dn-card-paper={surface === 'paper'}
	style:height={plateHeight}
>
	{#if blockedByCsp}
		<div class="dn-code-widget-notice" role="status">
			<p class="dn-code-widget-title">{title}</p>
			<p class="dn-code-widget-copy">{FRAME_CSP_OFF}</p>
			{#if authStore.isAdmin}
				<Button variant="caps-link" size="xs" href={settingsHref('content-policy')}>
					Security settings
				</Button>
			{/if}
		</div>
	{:else if pausedAll}
		<div class="dn-code-widget-notice" role="status">
			<p class="dn-code-widget-title">{title}</p>
			<p class="dn-code-widget-copy">{FRAME_PAUSED_ALL}</p>
			<Button variant="caps-link" size="xs" onclick={() => cardSafeStart.resumeAll()}>
				Start them
			</Button>
		</div>
	{:else}
		<QueryBoundary query={detailQuery} what={title}>
			{#snippet loading()}
				<div class="dn-code-widget-skeleton" aria-busy="true" aria-label={title}>
					<div class="dn-code-widget-bar dn-code-widget-bar--short"></div>
					<div class="dn-code-widget-bar dn-code-widget-bar--wide"></div>
					<div class="dn-code-widget-bar dn-code-widget-bar--mid"></div>
				</div>
			{/snippet}

			{#snippet failed(_error, retry)}
				<div class="dn-code-widget-notice" role="alert">
					<p class="dn-code-widget-title">{title}</p>
					<p class="dn-code-widget-copy">Could not load this item.</p>
					<Button variant="caps-link" size="xs" onclick={retry}>Retry</Button>
				</div>
			{/snippet}

			{#snippet children(detail)}
				{@const effectiveCaps = detail.capabilities ?? capabilities}
				{#if detail.definition.kind === 'code' && effectiveCaps}
					<CodeCardFrame
						{cardId}
						{spotId}
						{title}
						html={detail.definition.html}
						stock={surface}
						{width}
						rows={safeRows}
						{look}
						capabilities={effectiveCaps}
						settings={resolveCardSettings(effectiveCaps.settings, settings)}
						{arranging}
					/>
				{:else}
					<div class="dn-code-widget-notice" role="status">
						<p class="dn-code-widget-title">{title}</p>
						<p class="dn-code-widget-copy">Could not display this item.</p>
					</div>
				{/if}
			{/snippet}
		</QueryBoundary>
	{/if}
</div>

<style>
	.dn-code-plate {
		position: relative;
		width: 100%;
		overflow: hidden;
		border-radius: var(--radius-box, 0.75rem);
	}

	.dn-code-plate--bordered {
		background: var(--color-base-100);
		border: 1px solid var(--dn-edge);
	}

	.dn-code-plate--paper {
		background: var(--dn-paper);
		color: var(--dn-paper-content);
		border: 1px solid var(--dn-paper-border);
	}

	.dn-code-widget-notice {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		gap: 0.5rem;
		height: 100%;
		padding: 1rem 1.25rem;
	}

	.dn-code-widget-title {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-title, var(--color-base-content));
	}

	.dn-code-widget-copy {
		margin: 0;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}

	.dn-code-widget-skeleton {
		display: flex;
		flex-direction: column;
		justify-content: center;
		gap: 0.75rem;
		height: 100%;
		padding: 1.25rem;
	}

	.dn-code-widget-bar {
		height: 0.875rem;
		border-radius: var(--radius-selector, 0.25rem);
		background: color-mix(in oklab, var(--color-base-content) 10%, transparent);
	}

	.dn-code-widget-bar--short {
		width: 32%;
	}

	.dn-code-widget-bar--wide {
		width: 78%;
		height: 1.5rem;
	}

	.dn-code-widget-bar--mid {
		width: 54%;
	}
</style>

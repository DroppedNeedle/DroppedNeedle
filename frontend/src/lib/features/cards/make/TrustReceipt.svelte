<!--
	A Code card's trust receipt: what it reads, does and keeps, the plugin
	routes and feeds it calls, and what it can never do, on a compact till
	slip. A row this viewer or server cannot give it is marked on the slip;
	the card still runs, and its calls to that source answer nothing. A
	route an admin has not allowed links an admin to where it is allowed.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import Button from '$lib/ui/Button.svelte';
	import Receipt from '$lib/ui/Receipt.svelte';
	import type { CardCapabilities } from '../queries/cards.svelte';
	import { CODE_CARD_KIND_LABEL } from './copy';
	import {
		receiptHasGaps,
		receiptNeedsAllow,
		receiptSections,
		type ReceiptContext
	} from './receipt';

	interface Props {
		title: string;
		/** "14.2 KB". */
		size: string;
		/** Subtitle kind label ("Code card" by default; "Studio card" for Studio cards with code). */
		kindLabel?: string;
		capabilities: CardCapabilities;
		context: ReceiptContext;
		/** Layout only. */
		class?: string;
	}

	let {
		title,
		size,
		kindLabel = CODE_CARD_KIND_LABEL,
		capabilities,
		context,
		class: className = ''
	}: Props = $props();

	const sections = $derived(receiptSections(capabilities, context));
	const gaps = $derived(receiptHasGaps(sections));
	const needsAllow = $derived(receiptNeedsAllow(sections));
</script>

<div class="dn-trust {className}">
	<Receipt compact {title} subtitle="{size} · {kindLabel}" {sections} />
	<p class="dn-trust__foot">Actions run only when you click in the card.</p>
	{#if gaps}
		<p class="dn-trust__foot">Marked rows answer nothing here. The rest of the card still works.</p>
	{/if}
	{#if needsAllow}
		{#if context.isAdmin}
			<p class="dn-trust__foot">
				<Button variant="caps-link" size="xs" href={settingsHref('code-cards')}>
					Allow it in Settings
				</Button>
			</p>
		{:else}
			<p class="dn-trust__foot">An admin can allow it in Settings.</p>
		{/if}
	{/if}
</div>

<style>
	.dn-trust {
		display: grid;
		gap: 0.375rem;
		min-width: 0;
	}
	.dn-trust__foot {
		margin: 0;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
</style>

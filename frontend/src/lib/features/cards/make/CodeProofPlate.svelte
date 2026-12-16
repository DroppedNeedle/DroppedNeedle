<!--
	A Code card running in the proof: the real sealed frame and bridge, with
	real library data, inside the plate's stock as Home draws it. A card not
	saved yet has no store: its dn.storage calls answer that it waits for
	the save. `reload()` boots it again, for Run. While the page's
	content-security policy is off no card runs here, as on Home: the frame
	is never mounted and the plate says why.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import CodeCardFrame from '../runtime/CodeCardFrame.svelte';
	import { FRAME_CSP_OFF } from '../runtime/theme';
	import { CardBridgeError } from '../bridge/errors';
	import type { CardCapabilities, CardStock } from '../queries/cards.svelte';
	import type { CardSettingPrimitive } from '../runtime/protocol';
	import { DRAFT_STORAGE_LINE } from './copy';
	import type { ProofBox, ProofView } from './proof';

	interface Props {
		/** The saved card's id, or a draft's, which keys its Console. */
		cardId: string;
		/** True until the card is saved. */
		draft: boolean;
		title: string;
		html: string;
		stock: CardStock;
		capabilities: CardCapabilities;
		settings?: Record<string, CardSettingPrimitive>;
		/** The page's content-security policy is on; off (or unknown), the card never runs. */
		cspEnforced: boolean;
		box: ProofBox;
		view: ProofView;
	}

	let {
		cardId,
		draft,
		title,
		html,
		stock,
		capabilities,
		settings = {},
		cspEnforced,
		box,
		view
	}: Props = $props();

	let frame = $state<CodeCardFrame | null>(null);
	const surface = $derived(stock === 'bordered' || stock === 'paper' ? stock : 'plain');
	const draftDeps = {
		storage: async () => {
			throw new CardBridgeError('unavailable', DRAFT_STORAGE_LINE);
		}
	};

	export function reload(): void {
		frame?.reload();
	}
</script>

<div
	class="dn-proof-plate"
	class:dn-proof-plate--bordered={surface === 'bordered'}
	class:dn-proof-plate--paper={surface === 'paper'}
>
	{#if !cspEnforced}
		<div class="dn-proof-plate__notice" role="status">
			<p class="dn-proof-plate__title">{title}</p>
			<p class="dn-proof-plate__note">{FRAME_CSP_OFF}</p>
			{#if authStore.isAdmin}
				<Button variant="caps-link" size="xs" href={settingsHref('content-policy')}>
					Security settings
				</Button>
			{/if}
		</div>
	{:else}
		<CodeCardFrame
			bind:this={frame}
			{cardId}
			spotId="proof-{cardId}"
			{title}
			{html}
			stock={surface}
			width={view.width}
			rows={view.rows}
			look={box.look}
			{capabilities}
			{settings}
			eager
			phone={view.phone}
			themeKey={view.theme}
			bridgeDeps={draft ? draftDeps : undefined}
		/>
	{/if}
</div>

<style>
	.dn-proof-plate__notice {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		gap: 0.5rem;
		height: 100%;
		padding: 1rem 1.25rem;
	}
	.dn-proof-plate__title {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-title, var(--color-base-content));
	}
	.dn-proof-plate__note {
		margin: 0;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
	.dn-proof-plate {
		width: 100%;
		height: 100%;
		overflow: hidden;
		border-radius: inherit;
	}
	.dn-proof-plate--bordered {
		border: 1px solid var(--dn-edge);
	}
	.dn-proof-plate--paper {
		background: var(--dn-paper);
		color: var(--dn-paper-content);
		border: 1px solid var(--dn-paper-border);
	}
</style>

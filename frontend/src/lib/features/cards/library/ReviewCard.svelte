<!--
	Review this card: an imported Code card running sandboxed in the proof,
	with its trust receipt beside it, before it joins the library. Nothing
	is written yet; running it in its sealed frame is the review.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import Card from '$lib/ui/Card.svelte';
	import CodeProofPlate from '../make/CodeProofPlate.svelte';
	import Proof from '../make/Proof.svelte';
	import TrustReceipt from '../make/TrustReceipt.svelte';
	import { cardBytes } from '../make/paste';
	import { themeOfPage, type ProofView } from '../make/proof';
	import type { SkillNamedFeed } from '../make/agentSkill';
	import type { CardRouteState } from '../state/sources';
	import type { ManifestParseResult } from '../runtime/manifest';

	interface Props {
		html: string;
		filename: string;
		parsed: ManifestParseResult;
		isAdmin: boolean;
		/** The Console key for this review. */
		reviewId: string;
		/** The page's content-security policy is on; without it the card does not run. */
		cspEnforced: boolean;
		pluginRoutes: readonly CardRouteState[];
		namedFeeds: readonly SkillNamedFeed[];
	}

	let { html, filename, parsed, isAdmin, reviewId, cspEnforced, pluginRoutes, namedFeeds }: Props =
		$props();

	const kb = $derived((cardBytes(html) / 1024).toFixed(1));
	// one review per file: it opens at the card's own size
	let view = $state<ProofView>(
		untrack(() => ({
			width: parsed.ok ? parsed.manifest.default_width : 'half',
			rows: parsed.ok ? parsed.manifest.default_rows : 1,
			phone: typeof window !== 'undefined' && window.innerWidth < 768,
			theme: themeOfPage()
		}))
	);
</script>

<div class="dn-review">
	<div class="dn-review__head">
		<h3 class="dn-review__title">Review this card</h3>
		<p class="dn-review__file">{filename} · {kb} KB</p>
	</div>
	{#if parsed.ok}
		<div class="dn-review__body">
			<Proof
				bind:view
				sizes={parsed.manifest.capabilities.sizes}
				rows={parsed.manifest.capabilities.rows}
			>
				{#snippet plate(box, shown)}
					<CodeProofPlate
						cardId={reviewId}
						draft
						title={parsed.ok ? parsed.manifest.name : filename}
						{html}
						stock={parsed.ok ? parsed.manifest.stock : 'plain'}
						capabilities={parsed.ok ? parsed.manifest.capabilities : {}}
						{cspEnforced}
						{box}
						view={shown}
					/>
				{/snippet}
			</Proof>
			<TrustReceipt
				title={parsed.manifest.name}
				size="{kb} KB"
				capabilities={parsed.manifest.capabilities}
				context={{ isAdmin, house: false, pluginRoutes, namedFeeds }}
			/>
		</div>
	{:else}
		<Card variant="bordered" padding="md">
			<p class="text-sm font-semibold">This file isn't a card this server can run</p>
			<p class="mt-1 text-sm text-muted">{parsed.message}</p>
		</Card>
	{/if}
</div>

<style>
	.dn-review {
		display: grid;
		gap: 1rem;
	}
	.dn-review__head {
		display: grid;
		gap: 0.25rem;
	}
	.dn-review__title {
		margin: 0;
		font-size: 1.5rem;
		line-height: 1;
	}
	.dn-review__file {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.06em;
		color: var(--dn-muted);
		overflow-wrap: anywhere;
	}
	.dn-review__body {
		display: grid;
		gap: 1.25rem;
		align-items: start;
	}
	@media (min-width: 1024px) {
		.dn-review__body {
			grid-template-columns: minmax(0, 1.3fr) minmax(0, 1fr);
		}
	}
</style>

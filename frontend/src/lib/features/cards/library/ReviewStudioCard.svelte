<!--
	Review a Studio card before it joins the library: drawn in the proof
	with this library's music, and under it each source that read one
	artist or list on the server it came from, with the name it had there
	("was: Radiohead"). One this library holds by that exact name is picked
	already; any other waits for a pick.
-->
<script lang="ts" module>
	/** A source to bind again, and what it is bound to now. */
	export interface Binding {
		sourceId: string;
		need: 'artist' | 'smart_playlist';
		/** Its name where the card was made. */
		was: string | null;
		id: string;
		name: string;
	}
</script>

<script lang="ts">
	import { untrack } from 'svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import type { SkillNamedFeed } from '../make/agentSkill';
	import { cardBytes } from '../make/paste';
	import Proof from '../make/Proof.svelte';
	import { themeOfPage, type ProofView } from '../make/proof';
	import SpotArtistField from '../make/SpotArtistField.svelte';
	import TrustReceipt from '../make/TrustReceipt.svelte';
	import type { CardRouteState } from '../state/sources';
	import VisualCard from '../visual/VisualCard.svelte';
	import type { VisualData } from '../visual/data.svelte';
	import {
		allowsFull,
		sourceLetter,
		visualCapabilities,
		type PortableVisualCard
	} from '../visual/document';
	import type { ChipOption } from '../visual/sources';

	interface Props {
		card: PortableVisualCard;
		filename: string;
		bindings: Binding[];
		data: VisualData;
		smartLists: readonly ChipOption[];
		consoleCardId?: string;
		cspEnforced?: boolean;
		isAdmin?: boolean;
		pluginRoutes?: readonly CardRouteState[];
		namedFeeds?: readonly SkillNamedFeed[];
		onbind: (sourceId: string, id: string, name: string) => void;
	}

	let {
		card,
		filename,
		bindings,
		data,
		smartLists,
		consoleCardId = 'review-studio',
		cspEnforced = false,
		isAdmin = false,
		pluginRoutes = [],
		namedFeeds = [],
		onbind
	}: Props = $props();

	const caps = $derived(visualCapabilities(card.definition, card.stock));
	const hasCode = $derived(Boolean(caps.has_custom_code));
	const sizeLabel = $derived(`${(cardBytes(JSON.stringify(card)) / 1024).toFixed(1)} KB`);
	let view = $state<ProofView>(
		untrack(() => ({
			width: card.default_width,
			rows: card.default_rows,
			phone: typeof window !== 'undefined' && window.innerWidth < 768,
			theme: themeOfPage()
		}))
	);
	const effectiveStock = $derived(
		!view.phone && view.width === 'full' && !allowsFull(card.stock) ? 'plain' : card.stock
	);
</script>

<div class="dn-review">
	<div class="dn-review__head">
		<h3 class="dn-review__title">Review this card</h3>
		<p class="dn-review__file">{filename} · Studio card</p>
	</div>
	<div class="dn-review__body">
		<Proof bind:view sizes={caps.sizes} rows={caps.rows} plain={effectiveStock === 'plain'}>
			{#snippet plate(box, shown)}
				<VisualCard
					definition={card.definition}
					title={card.title}
					stock={card.stock}
					width={shown.width}
					rows={shown.rows}
					look={box.look}
					phone={shown.phone}
					height="{box.h}px"
					{data}
					cardId={consoleCardId}
					{consoleCardId}
					{cspEnforced}
					themeKey={shown.theme}
					draft
				/>
			{/snippet}
		</Proof>
		<div class="dn-review__binds">
			{#if hasCode}
				<p class="dn-review__warn" role="status">This Studio card includes custom code blocks.</p>
				<TrustReceipt
					title={card.title}
					size={sizeLabel}
					kindLabel="Studio card"
					capabilities={caps}
					context={{ isAdmin, house: false, pluginRoutes, namedFeeds }}
				/>
			{:else}
				<p class="dn-review__note">It runs no code. It reads this library's music only.</p>
			{/if}
			{#each bindings as binding (binding.sourceId)}
				{@const letter = sourceLetter(binding.sourceId)}
				<div class="dn-review__bind">
					<p class="dn-review__was">
						Source {letter}{binding.was ? ` · was: ${binding.was}` : ''}
					</p>
					{#if binding.need === 'artist'}
						<SpotArtistField
							label="Artist for source {letter}"
							value={binding.id}
							onchange={(id, name) => onbind(binding.sourceId, id, name)}
						/>
					{:else}
						<SelectField
							label="List for source {letter}"
							size="sm"
							options={[{ value: '', label: 'Pick a list' }, ...smartLists]}
							bind:value={
								() => binding.id,
								(id: string) =>
									onbind(
										binding.sourceId,
										id,
										smartLists.find((list) => list.value === id)?.label ?? ''
									)
							}
						/>
					{/if}
				</div>
			{/each}
		</div>
	</div>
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
	.dn-review__file,
	.dn-review__was {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.06em;
		color: var(--dn-muted);
		overflow-wrap: anywhere;
	}
	.dn-review__was {
		text-transform: uppercase;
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
	.dn-review__binds {
		display: grid;
		gap: 1rem;
	}
	.dn-review__note {
		margin: 0;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
	.dn-review__warn {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-warning);
		border-radius: var(--radius-field, 0.5rem);
		font-size: 0.875rem;
		font-weight: 600;
	}
	.dn-review__bind {
		display: grid;
		gap: 0.375rem;
	}
</style>

<!--
	Placing a card from the library, pushed into the Add widgets sheet: its
	settings for this spot (each spot of one card has its own), the width
	and rows from the proof's strip, and the card running in the proof at
	that size. On the house layout a card of a person's own goes on as a
	house copy, which their later edits never reach. The sheet's bar holds
	Add to Home. With `spot`, the same view edits one spot's settings.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import Card from '$lib/ui/Card.svelte';
	import type { BoardWidth } from '$lib/ui/board/layout';
	import CodeProofPlate from '../make/CodeProofPlate.svelte';
	import Proof from '../make/Proof.svelte';
	import SpotSettings from '../make/SpotSettings.svelte';
	import { fitView, themeOfPage, type ProofView } from '../make/proof';
	import { cleanSpotSettings } from '../make/spotValues';
	import { membersMiss, type CardRouteState } from '../state/sources';
	import type { SheetBar } from '../state/sheetBar.svelte';
	import {
		getCardQuery,
		type CardSettingValue,
		type CustomCardSummary
	} from '../queries/cards.svelte';
	import { resolveCardSettings } from '../runtime/manifest';
	import { placeIntro } from './copy';

	interface Props {
		bar: SheetBar;
		card: Pick<
			CustomCardSummary,
			| 'id'
			| 'kind'
			| 'scope'
			| 'title'
			| 'stock'
			| 'content_hash'
			| 'capabilities'
			| 'default_width'
			| 'default_rows'
		>;
		/** Spots of this card on the board already. */
		spots: number;
		/** Arranging the house layout. */
		house: boolean;
		/** Code card spots on the board already. */
		codeSpots: number;
		/** The page's content-security policy is on; without it the preview does not run. */
		cspEnforced: boolean;
		/** A house copy is being made: the button waits for it. */
		busy?: boolean;
		/** Why the last place was refused, kept on the bar until the next try. */
		error?: string;
		/** Plugin routes offered to cards, for what members of a house card go without. */
		pluginRoutes?: readonly CardRouteState[];
		/** The admin's feeds, for which ones members may not read. */
		adminFeeds?: readonly { slug: string; allow_members: boolean }[];
		/** One spot to change: its settings, width and rows as they are. */
		spot?: { settings: Record<string, CardSettingValue>; width: BoardWidth; rows: number } | null;
		onplace: (choice: {
			settings: Record<string, CardSettingValue>;
			width: BoardWidth;
			rows: number;
		}) => void;
	}

	let {
		bar,
		card,
		spots,
		house,
		codeSpots,
		cspEnforced,
		busy = false,
		error = '',
		pluginRoutes = [],
		adminFeeds = [],
		spot = null,
		onplace
	}: Props = $props();

	const caps = $derived(card.capabilities);
	const specs = $derived(caps.settings ?? []);
	// a new spot starts at the card's own size; a spot being changed at its own
	let values = $state<Record<string, CardSettingValue>>(
		untrack(() => ({ ...(spot?.settings ?? {}) }))
	);
	let view = $state<ProofView>(
		untrack(() =>
			fitView(
				{
					width: spot?.width ?? card.default_width,
					rows: spot?.rows ?? card.default_rows,
					phone: false,
					theme: themeOfPage()
				},
				card.capabilities.sizes,
				card.capabilities.rows
			)
		)
	);
	const detail = getCardQuery(
		() => card.id,
		() => card.content_hash
	);
	const houseCopy = $derived(house && card.scope === 'personal');
	const settings = $derived(resolveCardSettings(specs, values));

	const runsCode = $derived(card.kind === 'code' || caps.has_custom_code === true);

	// a house card runs for each member as that member: what only admins get, members go without
	const missed = $derived(house && runsCode ? membersMiss(caps, pluginRoutes, adminFeeds) : []);
	const intro = $derived(
		spot ? 'These settings are for this spot only.' : placeIntro({ houseCopy, house, spots })
	);

	$effect(() => {
		bar.label = spot ? 'Save spot' : house ? 'Add to house layout' : 'Add to Home';
		bar.status = error
			? error
			: spot
				? ''
				: runsCode
					? `Spot ${spots + 1} of ${card.title} · ${codeSpots + 1} of 4 code cards on ${house ? 'the house layout' : 'this Home'}.`
					: `Spot ${spots + 1} of ${card.title}.`;
		bar.disabled = busy;
		bar.quiet = false;
		bar.busy = busy;
		bar.reload = null;
		bar.dirty = false;
		bar.run = () =>
			onplace({ settings: cleanSpotSettings(specs, values), width: view.width, rows: view.rows });
	});
</script>

<div class="dn-place">
	<div class="dn-place__form">
		<h3 class="text-base font-semibold">{spot ? card.title : `Place ${card.title}`}</h3>
		<p class="dn-place__intro">{intro}</p>
		{#if missed.length}
			<p class="dn-place__intro">Members see it without: {missed.join(', ')}.</p>
		{/if}
		{#if specs.length}
			<SpotSettings {specs} bind:values {house} />
		{/if}
	</div>
	<Proof bind:view sizes={caps.sizes} rows={caps.rows}>
		{#snippet plate(box, shown)}
			{#if detail.data?.definition.kind === 'code'}
				{#key JSON.stringify(settings)}
					<CodeProofPlate
						cardId={card.id}
						draft={false}
						title={card.title}
						html={detail.data.definition.html}
						stock={card.stock}
						capabilities={detail.data.capabilities}
						{settings}
						{cspEnforced}
						{box}
						view={shown}
					/>
				{/key}
			{:else if detail.isError}
				<Card variant="flat" padding="md">
					<p class="text-sm">Couldn't load this card's preview.</p>
				</Card>
			{/if}
		{/snippet}
	</Proof>
</div>

<style>
	.dn-place {
		display: grid;
		gap: 1.25rem;
		align-items: start;
	}
	@media (min-width: 1024px) {
		.dn-place {
			grid-template-columns: minmax(0, 0.8fr) minmax(0, 1.2fr);
		}
	}
	.dn-place__form {
		display: grid;
		gap: 0.75rem;
		min-width: 0;
	}
	.dn-place__intro {
		margin: 0;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
</style>

<!--
	Code cards, the Code cards row on Settings > Home and look: who may make
	them (off, admins only or everyone), how many are placed now and where,
	and, while a change is unsaved, how many cards it would stop. Its own
	form, so it never saves the Home layout's draft. While code cards are not
	off, the plugin routes cards may call sit under the choice and save with
	it; while off, one line says what is kept. The named feeds follow.
-->
<script lang="ts">
	import {
		createSaveCustomCardsSettingsMutation,
		getCustomCardUsageQuery,
		getCustomCardsSettingsQuery
	} from '$lib/features/cards/queries/cards.svelte';
	import NamedFeedsCard from './NamedFeedsCard.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { getAdminCardFeedsQuery } from '$lib/features/settings/queries/cardFeeds.svelte';
	import CardPluginRoutes from './CardPluginRoutes.svelte';
	import { CODE_CARD_POLICIES, keptLine, placedCounts, policyConsequence } from './customCards';

	const section = createSettingsSection(
		getCustomCardsSettingsQuery(() => true),
		createSaveCustomCardsSettingsMutation()
	);
	const usage = getCustomCardUsageQuery(() => true);
	const feeds = getAdminCardFeedsQuery(() => true);

	const counts = $derived(usage.data ? placedCounts(usage.data) : null);

	/** What saving the draft's choice would stop, while it is unsaved. */
	const consequence = $derived.by(() => {
		const saved = section.saved?.code_cards_policy ?? 'admins_only';
		const next = section.draft?.code_cards_policy ?? saved;
		if (!usage.data || !section.dirty) return null;
		return policyConsequence(saved, next, usage.data);
	});
</script>

<p class="text-sm text-muted">Code cards run their own HTML and JS, sealed off from the app.</p>
<QueryBoundary query={section} what="the custom card settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-2">
			<RadioCards
				label="Code cards"
				class="md:grid-cols-3"
				options={CODE_CARD_POLICIES}
				bind:value={
					() => draft.code_cards_policy ?? 'admins_only',
					(policy) => (draft.code_cards_policy = policy)
				}
			/>
			<p class="dn-cards-counts" class:is-counted={Boolean(counts?.length)} role="status">
				{#if usage.isError}
					Couldn't count the code cards placed.
				{:else if counts && counts.length}
					{counts.join(' · ')}
				{:else if counts}
					No code cards placed yet.
				{/if}
			</p>
			{#if consequence}
				<p class="text-sm text-warning" role="status">{consequence}</p>
			{/if}
		</div>
		{#if (draft.code_cards_policy ?? 'admins_only') !== 'off'}
			<CardPluginRoutes
				allowed={draft.allowed_plugin_card_routes ?? []}
				onchange={(allowed) => (draft.allowed_plugin_card_routes = allowed)}
			/>
		{:else}
			<p class="dn-cards-kept">
				{keptLine(
					feeds.data ? feeds.data.feeds.length : null,
					draft.allowed_plugin_card_routes?.length ?? 0
				)}
			</p>
		{/if}
		<SaveBar {...section.bar} />
	{/snippet}
</QueryBoundary>

<NamedFeedsCard />

<style>
	.dn-cards-kept {
		padding: 0.625rem 0.75rem;
		border: 1px dashed var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	.dn-cards-counts {
		min-height: 1.25rem;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	.dn-cards-counts.is-counted {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.1em;
		text-transform: uppercase;
	}
</style>

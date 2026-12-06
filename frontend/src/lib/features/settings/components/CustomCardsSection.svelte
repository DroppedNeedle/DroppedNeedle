<!--
	Custom cards, under Home layout in Personalization: who may make Code
	cards (off, admins only or everyone), how many are placed now and
	where, and, while a change is unsaved, how many cards it would stop.
	Its own section and SaveBar, so it never saves the Home layout's draft.
	`extras` sits under the choice while code cards are not off, for the
	settings that only mean something while they run.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import {
		createSaveCustomCardsSettingsMutation,
		getCustomCardUsageQuery,
		getCustomCardsSettingsQuery,
		type CustomCards
	} from '$lib/features/cards/queries/cards.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';
	import { CODE_CARD_POLICIES, placedCounts, policyConsequence } from './customCards';

	interface Props {
		extras?: Snippet<[CustomCards]>;
	}

	let { extras }: Props = $props();

	const section = createSettingsSection(
		getCustomCardsSettingsQuery(() => true),
		createSaveCustomCardsSettingsMutation()
	);
	const usage = getCustomCardUsageQuery(() => true);

	const counts = $derived(usage.data ? placedCounts(usage.data) : null);

	/** What saving the draft's choice would stop, while it is unsaved. */
	const consequence = $derived.by(() => {
		const saved = section.saved?.code_cards_policy ?? 'admins_only';
		const next = section.draft?.code_cards_policy ?? saved;
		if (!usage.data || !section.dirty) return null;
		return policyConsequence(saved, next, usage.data);
	});
</script>

<Card variant="bordered">
	<h2 class="dn-set-title">Custom cards</h2>
	<p class="text-sm text-muted">Code cards run their own HTML and JS, sealed off from the app.</p>
	<QueryBoundary query={section} what="the custom card settings">
		{#snippet children(draft)}
			<div class="mt-4 space-y-4">
				<div class="space-y-2">
					<p class="text-sm font-semibold" aria-hidden="true">Code cards</p>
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
				</div>
				{#if extras && (draft.code_cards_policy ?? 'admins_only') !== 'off'}
					{@render extras(draft)}
				{/if}
				<SaveBar
					{...section.bar}
					status={section.status ?? (consequence ? { tone: 'info', message: consequence } : null)}
				/>
			</div>
		{/snippet}
	</QueryBoundary>
</Card>

<style>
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

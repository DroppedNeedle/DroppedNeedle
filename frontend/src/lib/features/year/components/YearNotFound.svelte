<!-- A year the person has no review for, in the app's not-found words. -->
<script lang="ts">
	import { SearchX } from 'lucide-svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	interface Props {
		hasImportedListens?: boolean;
		listensEnabled?: boolean;
		showListensToggle?: boolean;
		togglingListens?: boolean;
		onToggleListens?: (enabled: boolean) => void;
	}

	let {
		hasImportedListens = false,
		listensEnabled = false,
		showListensToggle,
		togglingListens = false,
		onToggleListens
	}: Props = $props();
	const offerToggle = $derived(showListensToggle ?? (hasImportedListens && !listensEnabled));
</script>

<svelte:head>
	<title>Year not found - DroppedNeedle</title>
</svelte:head>

<div class="yr-missing">
	<EmptyState
		icon={SearchX}
		title="Off the record"
		description={offerToggle
			? 'That year has no plays made here. Turn on ListenBrainz listens if you listened elsewhere.'
			: "That year isn't in the crate."}
		ctaLabel="Your year"
		ctaHref="/your-year"
	/>
	{#if offerToggle && onToggleListens}
		<div class="yr-missing__toggle">
			<ToggleRow
				leading
				label="Include my ListenBrainz listens"
				disabled={togglingListens}
				bind:checked={() => listensEnabled, (on) => onToggleListens(on)}
			/>
		</div>
	{/if}
</div>

<style>
	.yr-missing {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 1.25rem;
	}
	.yr-missing__toggle {
		margin-top: -0.5rem;
	}
</style>

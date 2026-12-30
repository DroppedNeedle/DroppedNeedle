<script lang="ts">
	import { ArrowRight } from 'lucide-svelte';
	import DiscoverCounterSection from '$lib/features/discover/components/DiscoverCounterSection.svelte';
	import DiscoverShelvesSection from '$lib/features/discover/components/DiscoverShelvesSection.svelte';
	import DiscoverTabs from '$lib/features/discover/components/DiscoverTabs.svelte';
	import ListenBrainzHistoryPrompt from '$lib/features/discover/components/ListenBrainzHistoryPrompt.svelte';
	import PastWeeksRow from '$lib/features/discover/components/PastWeeksRow.svelte';
	import SoundAnalysisHint from '$lib/features/discover/components/SoundAnalysisHint.svelte';
	import WeekHeader from '$lib/features/discover/components/WeekHeader.svelte';
	import { useDiscoverActivity } from '$lib/features/discover/queries/DiscoverDemand.svelte';
	import { getDiscoverHomeV3Query } from '$lib/features/discover/queries/DiscoverV3Queries.svelte';
	import { createDiscoverCounter } from '$lib/features/discover/state/discoverCounter.svelte';
	import Button from '$lib/ui/Button.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	useDiscoverActivity(() => ({ feature: 'discover' }));

	const discoverQuery = getDiscoverHomeV3Query();
	const setEnabled = $derived(discoverQuery.data?.weekly_set_enabled ?? true);
	const counter = createDiscoverCounter(() => setEnabled);
</script>

<svelte:head>
	<title>Discover - DroppedNeedle</title>
</svelte:head>

<svelte:window onkeydown={counter.onkeydown} />

<div
	class="dn-discover"
	data-keyboard-keys={setEnabled && counter.current && !counter.done
		? 'ArrowLeft ArrowRight k l x s'
		: undefined}
>
	<div class="dn-discover-col">
		<WeekHeader
			week={setEnabled ? counter.week : null}
			position={counter.position}
			spines={setEnabled ? counter.spines : []}
			current={counter.current?.key ?? null}
			onjump={counter.jumpToBin}
			depth={setEnabled}
		/>
		<DiscoverTabs current="week" class="dn-discover__tabs" />
		<ListenBrainzHistoryPrompt class="dn-discover__history-prompt" />

		{#if setEnabled}
			<DiscoverCounterSection {counter} />
		{/if}
	</div>

	<DiscoverShelvesSection {discoverQuery} />

	{#if setEnabled}
		<div class="dn-discover-col dn-discover__past">
			<PastWeeksRow
				current={counter.set?.week_start_at ?? null}
				enabled={counter.weekQuery.isSuccess || counter.weekQuery.isError}
			/>
		</div>
	{/if}

	<footer class="dn-discover-col dn-discover__end">
		<p class="dn-discover__end-line">That is everything this week.</p>
		<SoundAnalysisHint look="footer" />
		<Button
			variant="caps-link"
			size="sm"
			icon={ArrowRight}
			iconPosition="end"
			href={withBasePath('/popular')}
		>
			What is popular on ListenBrainz
		</Button>
	</footer>
</div>

<style>
	.dn-discover {
		min-height: calc(100vh - 200px);
		padding-top: 0.75rem;
	}

	/* the page's column, with its side padding */
	.dn-discover-col {
		max-width: 85rem;
		margin-inline: auto;
		padding-inline: 1rem;
	}
	@media (min-width: 768px) {
		.dn-discover-col {
			padding-inline: 1.5rem;
		}
	}
	@media (min-width: 1024px) {
		.dn-discover-col {
			padding-inline: 2rem;
		}
	}

	.dn-discover-col :global(.dn-discover__tabs) {
		margin-bottom: 1.25rem;
	}
	.dn-discover-col :global(.dn-discover__history-prompt) {
		margin-bottom: 1.25rem;
	}
	@media (max-width: 639px) {
		.dn-discover-col :global(.dn-discover__tabs) {
			margin-bottom: 0.75rem;
		}
		.dn-discover-col :global(.dn-discover__history-prompt) {
			margin-bottom: 0.75rem;
		}
	}

	.dn-discover__past {
		margin-top: 3.5rem;
	}

	/* the page's last word, and its one way to the charts */
	.dn-discover__end {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 0.75rem;
		margin-top: 4rem;
		padding-bottom: 3rem;
		text-align: center;
	}
	.dn-discover__end-line {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 700;
		letter-spacing: 0.16em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>

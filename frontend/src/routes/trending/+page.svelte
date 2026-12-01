<script lang="ts">
	import TimeRangeView from '$lib/features/discover/components/TimeRangeView.svelte';
	import { Mic } from 'lucide-svelte';
</script>

<svelte:head>
	<title>Trending Artists - DroppedNeedle</title>
</svelte:head>

<div class="space-y-4 px-4 sm:px-6 lg:px-8">
	<TimeRangeView
		itemType="artist"
		chart="trending-artists"
		title="Trending Artists"
		subtitle="Most listened artists on ListenBrainz"
		source="listenbrainz"
		errorIcon={Mic}
	/>
</div>

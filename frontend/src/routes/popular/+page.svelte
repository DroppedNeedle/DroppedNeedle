<script lang="ts">
	import TimeRangeView from '$lib/features/discover/components/TimeRangeView.svelte';
	import { Disc3 } from 'lucide-svelte';
</script>

<svelte:head>
	<title>Popular Albums - DroppedNeedle</title>
</svelte:head>

<div class="space-y-4 px-4 sm:px-6 lg:px-8">
	<TimeRangeView
		itemType="album"
		chart="popular-albums"
		title="Popular Right Now"
		subtitle="Most listened albums on ListenBrainz"
		source="listenbrainz"
		errorIcon={Disc3}
	/>
</div>

<script lang="ts">
	import SearchLanding from '$lib/features/search/components/SearchLanding.svelte';
	import SearchHeader from '$lib/features/search/components/SearchHeader.svelte';
	import LabelSearchResults from '$lib/features/labels/components/LabelSearchResults.svelte';
	let { data }: { data: { query: string } } = $props();
</script>

<SearchHeader query={data.query} current="labels" />
<div class="px-4 pb-10 sm:px-6 lg:px-8">
	{#if data.query.trim().length >= 2}
		<LabelSearchResults query={data.query} />
	{:else}
		<SearchLanding bucket="labels" />
	{/if}
</div>

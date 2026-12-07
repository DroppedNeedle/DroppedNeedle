<script lang="ts">
	import SearchBucketResults from '$lib/features/search/components/SearchBucketResults.svelte';

	interface Props {
		data: { query: string };
	}

	let { data }: Props = $props();
</script>

<SearchBucketResults bucket="artists" query={data.query} />

<script lang="ts">
	import LabelPage from '$lib/features/labels/components/LabelPage.svelte';
	let { data }: { data: { id: string } } = $props();
</script>

<LabelPage id={data.id} />

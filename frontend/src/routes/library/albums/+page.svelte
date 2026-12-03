<script lang="ts">
	import LibraryAlbumsBrowser from '$lib/features/library/components/LibraryAlbumsBrowser.svelte';
	import type { Snapshot } from './$types';

	let top = 0;
	let restoreTop = $state<number | null>(null);

	export const snapshot: Snapshot<number> = {
		capture: () => top,
		restore: (saved) => (restoreTop = saved)
	};
</script>

<svelte:head><title>Albums - DroppedNeedle</title></svelte:head>

<LibraryAlbumsBrowser
	mode="all"
	{restoreTop}
	ontopchange={(next) => (top = next)}
	onrestorehandled={() => (restoreTop = null)}
/>

<script lang="ts">
	import LibraryArtistsBrowser from '$lib/features/library/components/LibraryArtistsBrowser.svelte';
	import type { Snapshot } from './$types';

	let top = 0;
	let restoreTop = $state<number | null>(null);

	export const snapshot: Snapshot<number> = {
		capture: () => top,
		restore: (saved) => (restoreTop = saved)
	};
</script>

<svelte:head><title>Artists - DroppedNeedle</title></svelte:head>

<LibraryArtistsBrowser
	mode="all"
	{restoreTop}
	ontopchange={(next) => (top = next)}
	onrestorehandled={() => (restoreTop = null)}
/>

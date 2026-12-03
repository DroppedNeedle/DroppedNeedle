<script lang="ts">
	import LibraryTracksBrowser from '$lib/features/library/components/LibraryTracksBrowser.svelte';
	import type { Snapshot } from './$types';

	let top = 0;
	let restoreTop = $state<number | null>(null);

	export const snapshot: Snapshot<number> = {
		capture: () => top,
		restore: (saved) => (restoreTop = saved)
	};
</script>

<svelte:head><title>Tracks - DroppedNeedle</title></svelte:head>

<LibraryTracksBrowser
	mode="all"
	{restoreTop}
	ontopchange={(next) => (top = next)}
	onrestorehandled={() => (restoreTop = null)}
/>

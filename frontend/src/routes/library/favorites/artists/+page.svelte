<script lang="ts">
	import LibraryArtistsBrowser from '$lib/features/library/components/LibraryArtistsBrowser.svelte';
	import LibraryFavouritesTabs from '$lib/features/library/components/LibraryFavouritesTabs.svelte';
	import type { Snapshot } from './$types';

	let top = 0;
	let restoreTop = $state<number | null>(null);

	export const snapshot: Snapshot<number> = {
		capture: () => top,
		restore: (saved) => (restoreTop = saved)
	};
</script>

<svelte:head><title>Favourite Artists - DroppedNeedle</title></svelte:head>

<LibraryArtistsBrowser
	mode="favorites"
	{restoreTop}
	ontopchange={(next) => (top = next)}
	onrestorehandled={() => (restoreTop = null)}
>
	{#snippet tabs()}
		<LibraryFavouritesTabs current="artists" />
	{/snippet}
</LibraryArtistsBrowser>

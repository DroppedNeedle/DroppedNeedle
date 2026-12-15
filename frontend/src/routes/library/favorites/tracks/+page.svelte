<script lang="ts">
	import { goto } from '$app/navigation';
	import LibraryTracksBrowser from '$lib/features/library/components/LibraryTracksBrowser.svelte';
	import LibraryFavouritesTabs from '$lib/features/library/components/LibraryFavouritesTabs.svelte';
	import type { SmartPlaylistSeed } from '$lib/features/library/state/rules/types';
	import SmartPlaylistEditor from '$lib/features/playlists/components/SmartPlaylistEditor.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { Snapshot } from './$types';

	let top = 0;
	let restoreTop = $state<number | null>(null);
	let savingSeed = $state<SmartPlaylistSeed | null>(null);

	export const snapshot: Snapshot<number> = {
		capture: () => top,
		restore: (saved) => (restoreTop = saved)
	};
</script>

<svelte:head><title>Favourite Tracks - DroppedNeedle</title></svelte:head>

<LibraryTracksBrowser
	mode="favorites"
	{restoreTop}
	ontopchange={(next) => (top = next)}
	onrestorehandled={() => (restoreTop = null)}
	onSaveSmartPlaylist={(seed) => (savingSeed = seed)}
>
	{#snippet tabs()}
		<LibraryFavouritesTabs current="tracks" />
	{/snippet}
</LibraryTracksBrowser>

{#if savingSeed}
	<SmartPlaylistEditor
		seed={savingSeed}
		onclose={() => (savingSeed = null)}
		oncreated={(saved) =>
			void goto(withBasePath('/playlists/smart/' + encodeURIComponent(saved.id)))}
	/>
{/if}

<!--
	The genre of the library track playing, a link to its genre page, beside
	the audio quality in the player bar and on the Listening Room's deck. A
	track with no library copy or no genre tag shows nothing.
-->
<script lang="ts">
	import {
		getLibraryTrackQuery,
		playingTrackId
	} from '$lib/features/player/queries/playingTrack.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	let { onnavigate }: { onnavigate?: () => void } = $props();

	const trackQuery = getLibraryTrackQuery(playingTrackId);
	const genre = $derived(trackQuery.data?.genre?.trim() || null);
</script>

{#if genre}
	<a
		href={withBasePath(`/genre?name=${encodeURIComponent(genre)}`)}
		class="group inline-flex min-w-0 max-w-40 items-center rounded-full focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus pointer-coarse:-my-2.5 pointer-coarse:min-h-11"
		title="Genre: {genre}"
		onclick={() => onnavigate?.()}
	>
		<StatusChip
			size="xs"
			class="min-w-0 max-w-full font-mono transition-colors group-hover:border-primary group-hover:text-primary"
		>
			<span class="min-w-0 truncate">{genre}</span>
		</StatusChip>
	</a>
{/if}

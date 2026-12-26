<!--
	The genre of the library track playing, a link to its genre page, beside
	the audio quality in the player bar and on the Listening Room's deck. A
	track with no library copy or no genre tag shows nothing.
-->
<script lang="ts">
	import { getLibraryTrackQuery } from '$lib/features/player/queries/playingTrack.svelte';
	import { playingTrackId } from '$lib/features/player/state/playingTrack';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	const trackQuery = getLibraryTrackQuery(playingTrackId);
	const genre = $derived(trackQuery.data?.genre);
</script>

{#if genre}
	<a
		href={withBasePath(`/genre?name=${encodeURIComponent(genre)}`)}
		class="inline-flex min-w-0 max-w-40"
		title="Genre: {genre}"
	>
		<StatusChip size="xs" class="max-w-full"><span class="truncate">{genre}</span></StatusChip>
	</a>
{/if}

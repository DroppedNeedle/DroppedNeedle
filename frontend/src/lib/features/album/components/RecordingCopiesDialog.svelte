<script lang="ts">
	import type { TrackView } from '$lib/features/library/queries/types';
	import { getRecordingCopiesQuery } from '../queries/recordingCopies.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { localAlbumHref } from '$lib/utils/entityRoutes';

	let { track, onclose }: { track: Pick<TrackView, 'id' | 'title'>; onclose: () => void } =
		$props();
	let open = $state(true);
	const copies = getRecordingCopiesQuery(() => track.id);
</script>

<Modal bind:open title="Other copies" description={track.title} {onclose} closeButton>
	<QueryBoundary
		query={copies}
		what="recording copies"
		isEmpty={(data) => !data.pages[0]?.items.length}
	>
		{#snippet empty()}
			<p class="text-sm text-muted">No other verified copies in your library.</p>
		{/snippet}
		<ul class="divide-y divide-line">
			{#each copies.data?.pages.flatMap((page) => page.items) ?? [] as copy (copy.id)}
				<li class="py-2">
					<a
						class="font-semibold hover:underline"
						href={localAlbumHref(copy.album_id)}
						onclick={onclose}
					>
						{copy.album_title}
					</a>
					<p class="text-sm text-muted">{copy.title} · {copy.format.toUpperCase()}</p>
				</li>
			{/each}
		</ul>
		{#if copies.hasNextPage}
			<Button
				disabled={copies.isFetchingNextPage}
				onclick={() =>
					copies.isFetchNextPageError ? void copies.refetch() : void copies.fetchNextPage()}
			>
				{copies.isFetchNextPageError ? 'Retry' : 'Show more'}
			</Button>
		{/if}
	</QueryBoundary>
</Modal>

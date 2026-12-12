<script lang="ts">
	import type { TrackView } from '$lib/features/library/queries/types';
	import { createSetRatingMutation } from '$lib/features/library/queries/ratings.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { getRecordingCopiesQuery } from '../queries/recordingCopies.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { localAlbumHref } from '$lib/utils/entityRoutes';

	let { track, onclose }: { track: Pick<TrackView, 'id' | 'title'>; onclose: () => void } =
		$props();
	let open = $state(true);
	let rating = $state('');
	const rate = createSetRatingMutation();
	const ratings = [
		{ value: '', label: 'Choose a rating' },
		...Array.from({ length: 5 }, (_, i) => ({
			value: String(i + 1),
			label: i === 0 ? '1 star' : `${i + 1} stars`
		})),
		{ value: '0', label: 'Clear rating' }
	];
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
		{#if copies.data?.pages[0]?.items.length && authStore.user}
			<form
				class="mt-4 flex flex-wrap items-end gap-2 border-t border-line pt-4"
				onsubmit={(event) => {
					event.preventDefault();
					const listener = authStore.user?.id;
					if (!listener || !rating || rate.isPending) return;
					rate.mutate(
						{ kind: 'track', itemId: track.id, rating: Number(rating), includeCopiesFor: listener },
						{ onSuccess: () => (rating = '') }
					);
				}}
			>
				<SelectField
					label="My rating for all verified copies"
					options={ratings}
					bind:value={rating}
				/>
				<Button type="submit" variant="primary" disabled={!rating} loading={rate.isPending}>
					Apply to all copies
				</Button>
			</form>
			{#if rate.isSuccess}
				<p role="status" class="mt-2 text-sm text-muted">Rating updated for this recording.</p>
			{/if}
		{/if}
	</QueryBoundary>
</Modal>

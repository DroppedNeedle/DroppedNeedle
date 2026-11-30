<script lang="ts">
	import { isStaleRevision } from '$lib/api/errors';
	import { createForgetLibraryAlbumMutation } from '$lib/features/library/queries/LibraryMutations.svelte';
	import { getLibraryAlbumDetailQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';

	interface Props {
		albumId: string;
		albumTitle: string;
		artistName: string;
		expectedRevision: number;
		expectedListingRevision: number;
		hasLiveCopy?: boolean;
		onforgotten: () => void | Promise<void>;
		onclose: () => void;
	}

	let {
		albumId,
		albumTitle,
		artistName,
		expectedRevision,
		expectedListingRevision,
		hasLiveCopy = false,
		onforgotten,
		onclose
	}: Props = $props();

	let open = $state(true);
	const forget = createForgetLibraryAlbumMutation();
	const detail = getLibraryAlbumDetailQuery(() => albumId);
	const shownTitle = $derived(detail.data?.title ?? albumTitle);
	const shownArtist = $derived(detail.data?.artist_name ?? artistName);

	async function handleForget() {
		try {
			await forget.mutateAsync({
				albumId,
				expectedRevision: detail.data?.row_revision ?? expectedRevision,
				expectedListingRevision: detail.data?.listing_revision ?? expectedListingRevision
			});
		} catch (e) {
			if (isStaleRevision(e)) {
				await detail.refetch();
				throw new Error(e.message, { cause: e });
			}
			throw new Error(e instanceof Error && e.message ? e.message : "Couldn't forget this album", {
				cause: e
			});
		}
		await onforgotten();
	}
</script>

<ConfirmDialog
	bind:open
	paper
	title="Forget album"
	confirmLabel="Forget album"
	tone="danger"
	pending={forget.isPending}
	onconfirm={handleForget}
	oncancel={onclose}
>
	<p class="text-muted">
		Forget <span class="font-semibold text-base-content">{shownTitle}</span> by
		<span class="font-semibold text-base-content">{shownArtist}</span>? This removes its empty
		catalog record from DroppedNeedle. Files on disk and play history are untouched.
	</p>
	{#if hasLiveCopy}
		<p class="mt-2 text-sm text-muted">
			Any hearts or ratings on this copy move to your live copy.
		</p>
	{/if}
</ConfirmDialog>

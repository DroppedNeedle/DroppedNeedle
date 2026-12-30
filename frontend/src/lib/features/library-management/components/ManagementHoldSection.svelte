<!--
	An album library management leaves alone: why, since when, and the one
	"Manage it again" button. A person's own choice lifts the exclusion; a
	hold the app set hands the album back. A hand-back that stopped because
	the files could not be read says so, from the album's history.
-->
<script lang="ts">
	import { CirclePause, TriangleAlert } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import type { AlbumDetailView } from '$lib/features/library/queries/types';
	import { createReenableAlbumManagementMutation } from '$lib/features/library/queries/LibraryCatalogMutations.svelte';
	import { getAlbumEditionsQuery } from '$lib/features/library/queries/EditionQueries.svelte';
	import { getAlbumHistoryQuery } from '$lib/features/library/queries/LibraryAlbumHistoryQueries.svelte';
	import {
		createHandBackLibraryAlbumMutation,
		handBackRefusalMessage
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';

	interface Props {
		album: AlbumDetailView;
	}

	let { album }: Props = $props();

	const reenableManagement = createReenableAlbumManagementMutation();
	const handBack = createHandBackLibraryAlbumMutation();
	const hold = $derived(album.management_hold ?? null);
	// A hold the app set by itself, as opposed to the person's own choice.
	const steppedBack = $derived(hold !== null && hold.kind !== 'your_choice');
	const editionsQuery = getAlbumEditionsQuery(
		() => authStore.user?.id,
		() => album.release_group_mbid ?? '',
		() => steppedBack && Boolean(album.release_group_mbid)
	);
	const historyQuery = getAlbumHistoryQuery(
		() => authStore.user?.id,
		() => (steppedBack ? album.id : undefined)
	);
	// The worker gave up handing the album back since it was last held.
	const handBackStopped = $derived(
		steppedBack &&
			hold !== null &&
			!hold.handing_back &&
			(historyQuery.data?.items ?? []).some(
				(entry) => entry.kind === 'hand_back_given_up' && entry.at >= hold.held_at
			)
	);
	const editionTitle = $derived(
		editionsQuery.data?.items.find((item) => item.release_mbid === album.release_mbid)?.title ??
			null
	);
	const holdCopy = $derived.by((): { heading: string; body: string } | null => {
		if (!hold) return null;
		const since = new Date(hold.held_at).toLocaleDateString(undefined, { dateStyle: 'medium' });
		switch (hold.kind) {
			case 'files_changed':
				return {
					heading: 'These files were changed outside DroppedNeedle',
					body: `DroppedNeedle noticed on ${since} and stopped retagging and renaming this album. Its edition, plays, favorites and playlist entries are as they were.`
				};
			case 'retag_followed':
				return {
					heading: 'This album was retagged outside DroppedNeedle',
					body: `Its plays, favorites and playlist entries are as they were. DroppedNeedle has left the files alone since ${since}.`
				};
			case 'run_undone':
				return {
					heading: "You undid DroppedNeedle's changes to this album",
					body: `It has left the files alone since ${since}.`
				};
			case 'replaced_hands_off':
				return {
					heading: 'These files may be your retag of another album',
					body: `They appeared on ${since} next to an album DroppedNeedle was not managing, in the same scan that saw that album's files go. DroppedNeedle has left them alone in case you retagged them by hand.`
				};
			case 'your_choice':
				return {
					heading: 'You chose to leave this album unmanaged',
					body: 'DroppedNeedle does not retag or rename its files.'
				};
			default:
				return { heading: 'This album is left unmanaged', body: '' };
		}
	});
	const handBackNote = $derived(
		album.release_mbid
			? `DroppedNeedle will retag and rename these files from ${editionTitle ?? 'its edition'}. Changes made outside DroppedNeedle are overwritten. The run can be undone from Activity.`
			: 'DroppedNeedle will manage this album again once it has an edition.'
	);
	// The files could not be read (a share that is not mounted): said here,
	// with the same button to try again.
	const handBackRefusal = $derived(handBackRefusalMessage(handBack.error));
	let confirmHandBackOpen = $state(false);

	async function handBackConfirmed(): Promise<void> {
		try {
			await handBack.mutateAsync({ albumId: album.id });
		} catch (error) {
			const refusal = handBackRefusalMessage(error);
			throw refusal ? new Error(refusal, { cause: error }) : error;
		}
	}
</script>

{#if hold && holdCopy}
	<Card as="section" variant="bordered" padding="md" aria-label="Left unmanaged">
		<div class="min-w-0">
			<p class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
				Left unmanaged
			</p>
			<div class="mt-0.5 flex items-center gap-2">
				<CirclePause class="size-4 shrink-0 text-warning" aria-hidden="true" />
				<h3 class="hero-title text-lg font-bold">{holdCopy.heading}</h3>
			</div>
			{#if holdCopy.body}<p class="text-xs text-muted">{holdCopy.body}</p>{/if}
			{#if handBackStopped}<p class="mt-1 text-xs text-warning" role="status">
					Handing it back stopped: the files couldn't be read.
				</p>{/if}
			<div class="mt-3 flex flex-wrap items-center gap-3">
				{#if hold.kind === 'your_choice'}
					<AsyncButton
						variant="outline"
						size="sm"
						disabled={hold.exclusion_revision == null}
						pending={reenableManagement.isPending}
						onclick={() =>
							hold.exclusion_revision != null &&
							reenableManagement
								.mutateAsync({ albumId: album.id, expectedRevision: hold.exclusion_revision })
								.catch(() => undefined)}
					>
						Manage it again
					</AsyncButton>
				{:else}
					<AsyncButton
						variant="outline"
						size="sm"
						disabled={hold.handing_back}
						pending={handBack.isPending}
						onclick={() => (confirmHandBackOpen = true)}
					>
						{hold.handing_back ? 'Being handed back' : 'Manage it again'}
					</AsyncButton>
					<p class="max-w-xl flex-1 text-xs text-muted">{handBackNote}</p>
				{/if}
			</div>
			{#if handBackRefusal}<div class="mt-2 text-sm text-warning" role="status">
					{handBackRefusal}
				</div>{/if}
		</div>
	</Card>

	<ConfirmDialog
		bind:open={confirmHandBackOpen}
		title="Manage this album again?"
		message="{album.title}{album.artist_name
			? ` by ${album.artist_name}`
			: ''} goes back to your rules. Edits made outside DroppedNeedle will be overwritten."
		confirmLabel="Manage again"
		cancelLabel="Keep as it is"
		tone="warning"
		paper
		focusTitle
		onconfirm={handBackConfirmed}
	>
		<p class="mt-2 flex items-center gap-1.5 text-sm font-semibold text-paper-warning">
			<TriangleAlert class="size-3.5 shrink-0" aria-hidden="true" />
			Files on disk will change.
		</p>
	</ConfirmDialog>
{/if}

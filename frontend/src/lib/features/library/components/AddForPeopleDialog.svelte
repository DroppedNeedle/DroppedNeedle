<!--
	The admin's "Add to someone's library": every account with where the album
	stands for them, ticked to add it at once (an admin's add never waits).
	People who have it already show ticked and locked. Given several picked
	albums or an all-matching filtered selection from "In nobody's library",
	it adds them all; their people are read from a sample album, which nobody
	has either.
-->
<script lang="ts" module>
	import type { AlbumSelectionFilter } from '$lib/features/library/queries/LibraryPlaces.svelte';
	import type { PickedAlbum } from '$lib/features/library/state/albumSelection.svelte';

	export type AdminAddSelection =
		| { kind: 'picked'; albums: PickedAlbum[] }
		| {
				kind: 'matching';
				total: number;
				sampleAlbumId: string;
				excludedCount: number;
				filter: AlbumSelectionFilter;
				excludeIds: string[];
		  };
</script>

<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import {
		createAdminLibraryAddFromViewMutation,
		createAdminLibraryAddMutation,
		getAlbumPeopleQuery,
		type AlbumPerson
	} from '$lib/features/library/queries/LibraryPlaces.svelte';

	interface Props {
		open: boolean;
		/** Single or picked albums (kept for AlbumPlaceActions). */
		albums?: PickedAlbum[];
		/** Picked or all-matching selection from Library > Albums. */
		selection?: AdminAddSelection;
		/** After the add went through. */
		onadded?: () => void;
	}

	let { open = $bindable(false), albums, selection, onadded }: Props = $props();

	const activeSelection = $derived<AdminAddSelection>(
		selection ?? { kind: 'picked', albums: albums ?? [] }
	);
	const sampleAlbumId = $derived(
		activeSelection.kind === 'matching'
			? activeSelection.sampleAlbumId
			: (activeSelection.albums[0]?.id ?? '')
	);
	const singleAlbum = $derived(
		activeSelection.kind === 'picked' && activeSelection.albums.length === 1
			? activeSelection.albums[0]
			: null
	);

	const people = getAlbumPeopleQuery(() => (open ? sampleAlbumId : ''));
	const add = createAdminLibraryAddMutation();
	const addFromView = createAdminLibraryAddFromViewMutation();
	let ticked = $state<string[]>([]);
	const saving = $derived(add.isPending || addFromView.isPending);

	function hasIt(person: AlbumPerson): boolean {
		return singleAlbum !== null && person.place === 'yours';
	}

	function where(person: AlbumPerson): string {
		if (hasIt(person)) return 'Has it';
		if (person.place === 'waiting') return 'Waiting for approval';
		return person.library_mode === 'whole' ? 'Removed it' : 'Own library';
	}

	function toggle(userId: string, on: boolean): void {
		ticked = on ? [...ticked, userId] : ticked.filter((id) => id !== userId);
	}

	async function save(): Promise<void> {
		if (activeSelection.kind === 'matching') {
			await addFromView.mutateAsync({
				userIds: ticked,
				filter: activeSelection.filter,
				excludeIds: activeSelection.excludeIds
			});
		} else {
			await add.mutateAsync({
				albumIds: activeSelection.albums.map((album) => album.id),
				userIds: ticked
			});
		}
		open = false;
		onadded?.();
	}
</script>

<Modal
	bind:open
	title="Add to someone's library"
	size="md"
	bottomSheet
	onclose={() => (ticked = [])}
>
	<div class="space-y-4">
		{#if singleAlbum}
			<div class="flex items-center gap-3">
				<AlbumImage
					albumId={singleAlbum.id}
					alt=""
					size="full"
					requestSize={250}
					className="size-12 shrink-0 rounded"
				/>
				<div class="min-w-0">
					<p class="truncate font-semibold">{singleAlbum.title}</p>
					<p class="truncate text-sm text-muted">{singleAlbum.artist}</p>
				</div>
			</div>
		{:else if activeSelection.kind === 'matching'}
			{@const selectedCount = Math.max(0, activeSelection.total - activeSelection.excludedCount)}
			<p class="font-mono text-xs uppercase tabular-nums text-muted">
				{#if activeSelection.excludedCount === 0}
					{selectedCount.toLocaleString()} matching {selectedCount === 1 ? 'album' : 'albums'}
				{:else}
					{selectedCount.toLocaleString()} of {activeSelection.total.toLocaleString()} matching albums
				{/if}
			</p>
		{:else}
			{@const pickedAlbums = activeSelection.albums}
			{@const shownTitles = pickedAlbums
				.slice(0, 3)
				.map((album) => album.title)
				.join(', ')}
			{@const rest = pickedAlbums.length - 3}
			{@const summary =
				rest > 0 ? `${shownTitles}, and ${rest.toLocaleString()} more` : shownTitles}
			<p class="font-mono text-xs uppercase tabular-nums text-muted">
				{pickedAlbums.length.toLocaleString()} albums<span aria-hidden="true">
					&nbsp;·&nbsp;
				</span>{summary}
			</p>
		{/if}
		<QueryBoundary query={people} what="the people" isEmpty={(data) => data.people.length === 0}>
			{#snippet children(data)}
				<ul class="divide-y divide-line overflow-hidden rounded-box border border-line">
					{#each data.people as person (person.user_id)}
						{@const locked = hasIt(person)}
						<li>
							<label
								class="flex min-h-12 items-center gap-3 px-3 py-2 {locked ? '' : 'cursor-pointer'}"
							>
								<input
									type="checkbox"
									class="checkbox checkbox-sm"
									checked={locked || ticked.includes(person.user_id)}
									disabled={locked}
									onchange={(event) => toggle(person.user_id, event.currentTarget.checked)}
								/>
								<span class="min-w-0">
									<span class="block truncate font-semibold">{person.display_name}</span>
									<span class="block text-sm text-muted">{where(person)}</span>
								</span>
							</label>
						</li>
					{/each}
				</ul>
			{/snippet}
		</QueryBoundary>
	</div>
	{#snippet actions()}
		<Button variant="ghost" onclick={() => (open = false)}>Cancel</Button>
		<Button
			variant="primary"
			disabled={ticked.length === 0}
			loading={saving}
			onclick={() => void save().catch(() => undefined)}
		>
			{ticked.length === 0
				? 'Add'
				: ticked.length === 1
					? 'Add for 1 person'
					: `Add for ${ticked.length} people`}
		</Button>
	{/snippet}
</Modal>

<!--
	The admin's "Add to someone's library": every account with where the album
	stands for them, ticked to add it at once (an admin's add never waits).
	People who have it already show ticked and locked. Given several albums
	(picked in the "In nobody's library" view) it adds them all; their people
	are read from the first, which nobody has either.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import {
		createAdminLibraryAddMutation,
		getAlbumPeopleQuery,
		type AlbumPerson
	} from '$lib/features/library/queries/LibraryPlaces.svelte';

	interface Props {
		open: boolean;
		albums: { id: string; title: string; artist: string }[];
		/** After the add went through. */
		onadded?: () => void;
	}

	let { open = $bindable(false), albums, onadded }: Props = $props();

	const people = getAlbumPeopleQuery(() => (open ? (albums[0]?.id ?? '') : ''));
	const add = createAdminLibraryAddMutation();
	let ticked = $state<string[]>([]);
	const single = $derived(albums.length === 1);

	function hasIt(person: AlbumPerson): boolean {
		return single && person.place === 'yours';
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
		await add.mutateAsync({ albumIds: albums.map((album) => album.id), userIds: ticked });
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
		{#if single}
			<div class="flex items-center gap-3">
				<AlbumImage
					albumId={albums[0].id}
					alt=""
					size="full"
					requestSize={250}
					className="size-12 shrink-0 rounded"
				/>
				<div class="min-w-0">
					<p class="truncate font-semibold">{albums[0].title}</p>
					<p class="truncate text-sm text-muted">{albums[0].artist}</p>
				</div>
			</div>
		{:else}
			<p class="font-mono text-xs uppercase text-muted">
				{albums.length} albums · {albums.map((album) => album.title).join(', ')}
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
			loading={add.isPending}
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

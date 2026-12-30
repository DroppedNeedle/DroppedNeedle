<!--
	An album page's place in the caller's library and what they can do about
	it, in the action row: On the server with Add (or Ask to add, when their
	adds wait), or Waiting for approval with Cancel ask. A copy short of its
	edition also offers only the songs that are here, as Add asks for the rest.
	In the library, the page shows its own mark. `items()` (read through
	`bind:this`) gives the page's menu Remove from my library, Add the whole
	album when they have a part, and for an admin "Add to someone's
	library...", whose dialog this holds. A restricted person confirms a
	Remove first, since adding it back waits for an admin.
-->
<script lang="ts">
	import { CircleMinus, Plus, SquarePlus, UserPlus, X } from 'lucide-svelte';
	import type { components } from '$lib/api/v3/openapi';
	import {
		createAddSongsToLibraryMutation,
		createAddToLibraryMutation,
		createRemoveFromLibraryMutation
	} from '$lib/features/library/queries/LibraryPlaces.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
	import PlaceMark from './PlaceMark.svelte';

	interface Props {
		/** The local album. */
		albumId: string;
		title: string;
		artist: string;
		place: components['schemas']['LibraryPlace'];
		/** They have only some of the songs of an album of theirs. */
		part?: boolean;
		/** The songs the server has, by local track id, when its copy is short of the edition. */
		songsHere?: string[];
	}

	let { albumId, title, artist, place, part = false, songsHere = [] }: Props = $props();

	const add = createAddToLibraryMutation();
	const addSongs = createAddSongsToLibraryMutation();
	const remove = createRemoveFromLibraryMutation();
	let pickerOpen = $state(false);
	let confirmRemove = $state(false);

	export function items(): MenuItem[] {
		const out: MenuItem[] = [];
		if (authStore.isAdmin) {
			out.push({
				label: "Add to someone's library...",
				icon: UserPlus,
				onclick: () => (pickerOpen = true)
			});
		}
		if (place === 'yours' && part) {
			out.push({
				label: authStore.restricted ? 'Ask for whole album' : 'Add whole album',
				icon: SquarePlus,
				disabled: add.isPending,
				onclick: () => add.mutate([albumId])
			});
		}
		if (place === 'yours') {
			out.push({
				label: 'Remove from my library',
				icon: CircleMinus,
				disabled: remove.isPending,
				onclick: () =>
					authStore.restricted ? (confirmRemove = true) : remove.mutate({ albumIds: [albumId] })
			});
		}
		return out;
	}
</script>

{#snippet onlyHere()}
	{#if songsHere.length > 0}
		<Button
			variant="outline"
			loading={addSongs.isPending}
			class="max-sm:flex-1"
			onclick={() => addSongs.mutate(songsHere)}
		>
			{#if authStore.restricted}
				{songsHere.length === 1 ? 'Ask for this track' : `Ask for these ${songsHere.length}`}
			{:else}
				{songsHere.length === 1 ? 'Add only this track' : `Add only these ${songsHere.length}`}
			{/if}
		</Button>
	{/if}
{/snippet}

{#if place === 'yours' && part}
	<Button
		variant="outline"
		icon={SquarePlus}
		loading={add.isPending}
		class="max-sm:flex-1"
		onclick={() => add.mutate([albumId])}
	>
		{authStore.restricted ? 'Ask for whole album' : 'Add whole album'}
	</Button>
{:else if place === 'on_server' && authStore.restricted}
	<Button
		variant="primary"
		icon={Plus}
		loading={add.isPending}
		class="max-sm:flex-1"
		onclick={() => add.mutate([albumId])}
	>
		{songsHere.length > 0 ? 'Ask for whole album' : 'Ask to add'}
	</Button>
	{@render onlyHere()}
	<PlaceMark {place} long size="md" />
{:else if place === 'on_server'}
	<PlaceMark {place} long size="md" />
	{@render onlyHere()}
	<Button
		variant={songsHere.length > 0 ? 'ghost' : 'outline'}
		icon={Plus}
		loading={add.isPending}
		class="max-sm:flex-1"
		onclick={() => add.mutate([albumId])}
	>
		{songsHere.length > 0 ? 'Add whole album' : 'Add to my library'}
	</Button>
{:else if place === 'waiting'}
	<!-- On a phone the mark takes its own row, as Cancel ask needs the width. -->
	<span class="contents max-sm:flex max-sm:basis-full max-sm:justify-center">
		<PlaceMark {place} long size="md" />
	</span>
	<Button
		variant="outline"
		icon={X}
		loading={remove.isPending}
		class="max-sm:flex-1"
		onclick={() => remove.mutate({ albumIds: [albumId], cancel: true })}
	>
		Cancel ask
	</Button>
{/if}

{#if pickerOpen}
	{#await import('$lib/features/library/components/AddForPeopleDialog.svelte') then { default: AddForPeopleDialog }}
		<AddForPeopleDialog bind:open={pickerOpen} albums={[{ id: albumId, title, artist }]} />
	{/await}
{/if}

<ConfirmDialog
	bind:open={confirmRemove}
	title="Remove from your library?"
	message="Adding it back will need an admin's approval."
	confirmLabel="Remove"
	pending={remove.isPending}
	onconfirm={() => remove.mutateAsync({ albumIds: [albumId] })}
/>

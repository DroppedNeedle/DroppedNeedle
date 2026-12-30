<!--
	What the caller can do about single songs in their library, one for a
	whole list. `items()` (read through `bind:this`) gives a song's menu Remove
	from my library, Add to my library (Ask to add, when their adds wait) or
	Cancel ask, and `add()` is a row's own Add. With `album`, taking out the
	last song they have of it asks to take the album out instead, so none is
	left empty. A restricted person confirms every Remove, since adding it back
	waits for an admin.
-->
<script lang="ts">
	import { CircleMinus, Plus, X } from 'lucide-svelte';
	import {
		createAddSongsToLibraryMutation,
		createRemoveFromLibraryMutation,
		createRemoveSongsFromLibraryMutation
	} from '$lib/features/library/queries/LibraryPlaces.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
	import type { LibraryPlace } from '../state/place';

	interface Song {
		/** The local track. */
		id: string;
		title: string;
		place?: LibraryPlace;
	}

	interface Props {
		/** The local album whose songs these are, with all of them. */
		album?: { id: string; title: string; songs: Song[] };
	}

	let { album }: Props = $props();

	const addSongs = createAddSongsToLibraryMutation();
	const removeSongs = createRemoveSongsFromLibraryMutation();
	const removeAlbum = createRemoveFromLibraryMutation();
	let asked = $state<{ song: Song; last: boolean } | null>(null);
	let confirmRemove = $state(false);

	export function add(trackId: string): void {
		addSongs.mutate([trackId]);
	}

	function remove(song: Song): void {
		const mine = album?.songs.filter((each) => each.place === 'yours') ?? [];
		const last = mine.length === 1 && mine[0].id === song.id;
		if (last || authStore.restricted) {
			asked = { song, last };
			confirmRemove = true;
		} else {
			removeSongs.mutate({ trackIds: [song.id] });
		}
	}

	export function items(song: Song): MenuItem[] {
		if (song.place === 'yours') {
			return [
				{
					label: 'Remove from my library',
					icon: CircleMinus,
					disabled: removeSongs.isPending,
					onclick: () => remove(song)
				}
			];
		}
		if (song.place === 'on_server') {
			return [
				{
					label: authStore.restricted ? 'Ask to add' : 'Add to my library',
					icon: Plus,
					disabled: addSongs.isPending,
					onclick: () => add(song.id)
				}
			];
		}
		if (song.place === 'waiting') {
			return [
				{
					label: 'Cancel ask',
					icon: X,
					disabled: removeSongs.isPending,
					onclick: () => removeSongs.mutate({ trackIds: [song.id], cancel: true })
				}
			];
		}
		return [];
	}

	const message = $derived(
		[
			asked?.last &&
				`${asked.song.title} is the last song of ${album?.title} in your library, so the album goes with it.`,
			authStore.restricted && "Adding it back will need an admin's approval."
		]
			.filter(Boolean)
			.join(' ')
	);

	function confirmed(): Promise<unknown> | undefined {
		if (!asked) return;
		return asked.last && album
			? removeAlbum.mutateAsync({ albumIds: [album.id] })
			: removeSongs.mutateAsync({ trackIds: [asked.song.id] });
	}
</script>

{#if asked}
	<ConfirmDialog
		bind:open={confirmRemove}
		title={asked.last ? 'Remove the album from your library?' : 'Remove from your library?'}
		{message}
		confirmLabel={asked.last ? 'Remove album' : 'Remove'}
		pending={removeSongs.isPending || removeAlbum.isPending}
		onconfirm={confirmed}
	/>
{/if}

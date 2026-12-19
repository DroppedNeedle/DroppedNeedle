<!--
	An album page's place in the caller's library and what they can do about
	it, in the action row: On the server with Add (or Ask to add, when their
	adds wait), or Waiting for approval with Cancel ask. In the library, the
	page shows its own mark. `items()` (read through `bind:this`) gives the
	page's menu Remove from my library, and for an admin "Add to someone's
	library...", whose dialog this holds. A restricted person confirms a
	Remove first, since adding it back waits for an admin.
-->
<script lang="ts">
	import { CircleMinus, Plus, UserPlus, X } from 'lucide-svelte';
	import type { components } from '$lib/api/v3/openapi';
	import {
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
	}

	let { albumId, title, artist, place }: Props = $props();

	const add = createAddToLibraryMutation();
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

{#if place === 'on_server' && authStore.restricted}
	<Button
		variant="primary"
		icon={Plus}
		loading={add.isPending}
		class="max-sm:flex-1"
		onclick={() => add.mutate([albumId])}
	>
		Ask to add
	</Button>
	<PlaceMark {place} long size="md" />
{:else if place === 'on_server'}
	<PlaceMark {place} long size="md" />
	<Button
		variant="outline"
		icon={Plus}
		loading={add.isPending}
		class="max-sm:flex-1"
		onclick={() => add.mutate([albumId])}
	>
		Add to my library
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

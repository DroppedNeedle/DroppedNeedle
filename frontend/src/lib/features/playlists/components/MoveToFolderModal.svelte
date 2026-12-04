<!--
	File one playlist in one of the person's folders, or at the top. The
	folders are the person's own; filing never changes the playlist, so any
	playlist they can open can be filed, theirs or someone else's.
-->
<script lang="ts">
	import { FolderInput } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import {
		createMovePlaylistToFolderMutation,
		getPlaylistFoldersQuery
	} from '../queries/folders.svelte';
	import { folderPaths } from '../state/folderTree';

	interface Props {
		playlistId: string;
	}

	let { playlistId }: Props = $props();

	const TOP = '';
	let open = $state(false);
	let chosen = $state(TOP);
	let current = TOP;

	// Read only once the dialog opens, not on every playlist page.
	const folders = getPlaylistFoldersQuery(() => authStore.isAuthenticated && open);
	const move = createMovePlaylistToFolderMutation();

	let options = $derived([
		{ value: TOP, label: 'Top level (no folder)' },
		...folderPaths(folders.data?.folders ?? []).map((folder) => ({
			value: folder.id,
			label: folder.path
		}))
	]);

	// Start from the folder it is filed in, once the folders have loaded.
	let seeded = false;
	export function show() {
		seeded = false;
		open = true;
	}

	$effect(() => {
		const data = folders.data;
		if (!open || seeded || !data) return;
		seeded = true;
		const filed = data.placements.find(
			(placement) => placement.playlist_id === playlistId && placement.folder_id
		);
		current = filed?.folder_id ?? TOP;
		chosen = current;
	});

	async function save() {
		if (move.isPending || !folders.data) return;
		if (chosen === current) {
			open = false;
			return;
		}
		try {
			await move.mutateAsync({ playlistId, folderId: chosen === TOP ? null : chosen });
			open = false;
			toastStore.show({
				message: chosen === TOP ? 'Moved to the top level' : 'Moved to the folder',
				type: 'success'
			});
		} catch (_e) {
			toastStore.show({ message: "Couldn't move the playlist", type: 'error' });
		}
	}
</script>

<Modal
	bind:open
	title="Move to folder"
	description="Folders are yours alone: nobody else sees them"
	icon={FolderInput}
	size="sm"
	dismissible={!move.isPending}
>
	<SelectField
		label="Folder"
		{options}
		bind:value={chosen}
		disabled={move.isPending || !folders.data}
	/>
	{#if folders.isError}
		<p class="mt-2 text-xs text-error" role="alert">Couldn't load your folders.</p>
	{:else if folders.data && folders.data.folders.length === 0}
		<p class="mt-2 text-xs text-muted">Make a folder on the Playlists page first.</p>
	{/if}
	{#snippet actions()}
		<Button variant="ghost" disabled={move.isPending} onclick={() => (open = false)}>Cancel</Button>
		<Button
			variant="accent"
			loading={move.isPending}
			disabled={!folders.data}
			onclick={() => void save()}
		>
			Move
		</Button>
	{/snippet}
</Modal>

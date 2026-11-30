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

	const folders = getPlaylistFoldersQuery(() => authStore.isAuthenticated);
	const move = createMovePlaylistToFolderMutation();

	let options = $derived([
		{ value: TOP, label: 'Top level (no folder)' },
		...folderPaths(folders.data?.folders ?? []).map((folder) => ({
			value: folder.id,
			label: folder.path
		}))
	]);

	export function show() {
		const filed = folders.data?.placements.find(
			(placement) => placement.playlist_id === playlistId && placement.folder_id
		);
		chosen = filed?.folder_id ?? TOP;
		open = true;
	}

	async function save() {
		if (move.isPending) return;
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
	<SelectField label="Folder" {options} bind:value={chosen} disabled={move.isPending} />
	{#if (folders.data?.folders.length ?? 0) === 0 && !folders.isLoading}
		<p class="mt-2 text-xs text-muted">Make a folder on the Playlists page first.</p>
	{/if}
	{#snippet actions()}
		<Button variant="ghost" disabled={move.isPending} onclick={() => (open = false)}>Cancel</Button>
		<Button variant="accent" loading={move.isPending} onclick={() => void save()}>Move</Button>
	{/snippet}
</Modal>

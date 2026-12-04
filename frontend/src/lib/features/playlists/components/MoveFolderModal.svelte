<!--
	Move one of the person's playlist folders to the top or into another
	folder. A folder can't go into itself or a folder it holds, so those are
	left off the list.
-->
<script lang="ts">
	import { FolderInput } from 'lucide-svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import {
		createUpdatePlaylistFolderMutation,
		type PlaylistFolderV3
	} from '../queries/folders.svelte';
	import { folderPaths, holds } from '../state/folderTree';

	interface Props {
		open: boolean;
		/** The folder to move. */
		folder: PlaylistFolderV3 | null;
		/** All of the person's folders. */
		folders: PlaylistFolderV3[];
	}

	let { open = $bindable(false), folder, folders }: Props = $props();

	const TOP = '';
	const update = createUpdatePlaylistFolderMutation();

	let chosen = $state(TOP);

	// Start from where the folder is each time it opens.
	let seeded = false;
	$effect(() => {
		if (!open) {
			seeded = false;
			return;
		}
		if (seeded) return;
		seeded = true;
		chosen = folder?.parent_id ?? TOP;
	});

	let options = $derived([
		{ value: TOP, label: 'Top level' },
		...folderPaths(folders)
			.filter((option) => !folder || !holds(folders, folder.id, option.id))
			.map((option) => ({ value: option.id, label: option.path }))
	]);

	async function save() {
		if (!folder || update.isPending) return;
		if (chosen === (folder.parent_id ?? TOP)) {
			open = false;
			return;
		}
		try {
			await update.mutateAsync({ id: folder.id, parentId: chosen === TOP ? null : chosen });
			open = false;
		} catch (_e) {
			toastStore.show({ message: "Couldn't move the folder", type: 'error' });
		}
	}
</script>

<Modal
	bind:open
	title="Move folder"
	description={folder?.name}
	icon={FolderInput}
	size="sm"
	dismissible={!update.isPending}
>
	<SelectField label="Move into" {options} bind:value={chosen} disabled={update.isPending} />
	{#snippet actions()}
		<Button variant="ghost" disabled={update.isPending} onclick={() => (open = false)}>
			Cancel
		</Button>
		<Button variant="accent" loading={update.isPending} onclick={() => void save()}>Move</Button>
	{/snippet}
</Modal>

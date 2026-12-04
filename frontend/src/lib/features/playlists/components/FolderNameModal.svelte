<!--
	Name a new playlist folder, or rename one. The name field takes focus
	when it opens, so it works the same from any row on any screen.
-->
<script lang="ts">
	import { FolderPlus, PencilLine } from 'lucide-svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import {
		createPlaylistFolderMutation,
		createUpdatePlaylistFolderMutation
	} from '../queries/folders.svelte';

	interface Props {
		open: boolean;
		/** The folder to rename; none makes a new one in `parentId`. */
		folder: { id: string; name: string } | null;
		/** Where a new folder goes; null is the top. */
		parentId: string | null;
	}

	let { open = $bindable(false), folder, parentId }: Props = $props();

	const create = createPlaylistFolderMutation();
	const update = createUpdatePlaylistFolderMutation();

	let name = $state('');
	let busy = $derived(create.isPending || update.isPending);

	// Start from the folder's name each time it opens.
	let seeded = false;
	$effect(() => {
		if (!open) {
			seeded = false;
			return;
		}
		if (seeded) return;
		seeded = true;
		name = folder?.name ?? '';
	});

	async function save(event?: SubmitEvent) {
		event?.preventDefault();
		const trimmed = name.trim();
		if (!trimmed || busy) return;
		if (folder && trimmed === folder.name) {
			open = false;
			return;
		}
		try {
			if (folder) await update.mutateAsync({ id: folder.id, name: trimmed });
			else await create.mutateAsync({ name: trimmed, parentId });
			open = false;
		} catch (_e) {
			toastStore.show({ message: "Couldn't save the folder", type: 'error' });
		}
	}
</script>

<Modal
	bind:open
	title={folder ? 'Rename folder' : 'New folder'}
	icon={folder ? PencilLine : FolderPlus}
	size="sm"
	dismissible={!busy}
>
	<form onsubmit={save}>
		<TextField label="Name" bind:value={name} maxlength={200} disabled={busy} required />
	</form>
	{#snippet actions()}
		<Button variant="ghost" disabled={busy} onclick={() => (open = false)}>Cancel</Button>
		<Button variant="accent" loading={busy} disabled={!name.trim()} onclick={() => void save()}>
			{folder ? 'Save' : 'Create'}
		</Button>
	{/snippet}
</Modal>

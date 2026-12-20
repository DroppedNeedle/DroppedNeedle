<!--
	Import a Navidrome `.nsp` smart playlist as an editor draft. The menu
	item calls `pick()` from its click so the hidden file input keeps the
	user activation; nothing is saved until the normal editor save runs.
-->
<script lang="ts">
	import { onDestroy } from 'svelte';
	import { toastStore } from '$lib/stores/toast';
	import type { ArtistOption, SmartPlaylistSeed } from '$lib/features/library/state/rules/types';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import NspImportReport from './NspImportReport.svelte';
	import SmartPlaylistEditor from './SmartPlaylistEditor.svelte';
	import { createImportSmartPlaylistMutation, type NspImport } from '../queries/smart.svelte';

	const MAX_BYTES = 64 * 1024;

	const mutation = createImportSmartPlaylistMutation();
	let fileInput = $state<HTMLInputElement | null>(null);
	let seed = $state<SmartPlaylistSeed | null>(null);
	let refused = $state<NspImport | null>(null);
	let refusedOpen = $state(false);
	let importing = $state(false);
	let controller: AbortController | null = null;

	onDestroy(() => controller?.abort());

	/** Open the file picker from the Import menu's click. */
	export function pick() {
		if (importing) return;
		fileInput?.click();
	}

	async function handleFile(event: Event) {
		const input = event.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		if (file.size > MAX_BYTES) {
			toastStore.show({ message: 'That file is larger than 64 KB', type: 'error' });
			return;
		}
		controller?.abort();
		const ac = new AbortController();
		controller = ac;
		importing = true;
		try {
			const content = await file.text();
			if (ac.signal.aborted) return;
			const result = await mutation.mutateAsync({
				content,
				fileName: file.name,
				signal: ac.signal
			});
			if (ac.signal.aborted) return;
			if (result.draft) {
				const artists = Object.fromEntries(
					Object.entries(result.artist_names).map(([id, name]): [string, ArtistOption] => [
						id,
						{ id, name }
					])
				);
				seed = {
					ruleGroup: result.draft.rule_group,
					name: result.draft.name,
					sort: result.draft.sort,
					order: result.draft.order,
					limit: result.draft.limit ?? null,
					artists,
					importReport: result,
					favoritesActive: false,
					hasUnsavedToolbarFilters: false
				};
			} else {
				refused = result;
				refusedOpen = true;
			}
		} catch (error) {
			if (ac.signal.aborted) return;
			toastStore.show({
				message:
					error instanceof Error && error.message ? error.message : "Couldn't read that .nsp file",
				type: 'error'
			});
		} finally {
			if (controller === ac) {
				importing = false;
				controller = null;
			}
		}
	}
</script>

<input
	type="file"
	accept=".nsp,application/json"
	class="hidden"
	aria-label="Navidrome smart playlist file"
	bind:this={fileInput}
	onchange={handleFile}
/>

{#if seed}
	<SmartPlaylistEditor {seed} onclose={() => (seed = null)} oncreated={() => (seed = null)} />
{/if}

<Modal
	bind:open={refusedOpen}
	title="Nothing in this file can be used here"
	description="No rule in this .nsp file maps to a DroppedNeedle smart playlist."
	size="sm"
	closeButton
>
	{#if refused}
		<NspImportReport report={refused} refused />
	{/if}
	{#snippet actions()}
		<Button variant="primary" onclick={() => (refusedOpen = false)}>Close</Button>
	{/snippet}
</Modal>

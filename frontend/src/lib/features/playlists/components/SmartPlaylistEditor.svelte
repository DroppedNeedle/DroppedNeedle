<script lang="ts">
	import { untrack } from 'svelte';
	import { ApiError } from '$lib/api/errors';
	import {
		createSaveSmartPlaylistMutation,
		type SmartPlaylist,
		type SmartPlaylistDefinition
	} from '../queries/smart.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import TrackSmartFiltersDialog from '$lib/features/library/components/TrackSmartFiltersDialog.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';

	let {
		playlist,
		initialDefinition,
		onclose
	}: {
		playlist?: SmartPlaylist;
		initialDefinition?: SmartPlaylistDefinition;
		onclose: () => void;
	} = $props();
	const edit = untrack(() => ({
		id: playlist?.id,
		revision: playlist?.revision,
		userId: authStore.user?.id
	}));
	let name = $state(untrack(() => playlist?.name ?? ''));
	let stars = $state(untrack(() => String(playlist?.min_rating ?? 5)));
	let definition = $state(
		untrack(() => $state.snapshot(playlist?.definition ?? initialDefinition))
	);
	let editingRules = $state(false);
	const playOrder = [
		{ value: 'asc', label: 'Ascending' },
		{ value: 'desc', label: 'Descending' }
	];
	const sorts = [
		{ value: 'title', label: 'Song title' },
		{ value: 'artist', label: 'Artist' },
		{ value: 'album', label: 'Album' },
		{ value: 'date_added', label: 'Date added' }
	];
	const validLimit = $derived(
		!definition ||
			(Number.isInteger(definition.limit) && definition.limit >= 1 && definition.limit <= 10000)
	);
	const ratings = [1, 2, 3, 4, 5].map((n) => ({
		value: String(n),
		label: n === 1 ? '1 star' : n + ' stars'
	}));
	const mutation = createSaveSmartPlaylistMutation();

	function save(event: SubmitEvent) {
		event.preventDefault();
		const trimmed = name.trim();
		const { id, revision, userId } = edit;
		if (!userId || !trimmed || !validLimit || mutation.isPending) return;
		const input = definition
			? { name: trimmed, definition }
			: { name: trimmed, min_rating: Number(stars) };
		mutation.mutate({ id, revision, input, userId }, { onSuccess: onclose });
	}
</script>

{#if editingRules && definition}
	<TrackSmartFiltersDialog
		bind:open={editingRules}
		title="Edit playlist rules"
		description="Choose which songs the playlist includes."
		rules={JSON.stringify(definition.rules)}
		onApply={(_serialized, rules) => {
			if (definition) definition.rules = rules;
		}}
	/>
{:else}
	<Modal
		open
		title={playlist ? 'Edit smart playlist' : 'New smart playlist'}
		dismissible={!mutation.isPending}
		{onclose}
	>
		<form class="space-y-4" onsubmit={save}>
			<TextField label="Playlist name" bind:value={name} disabled={mutation.isPending} required />
			{#if definition}
				<Button
					variant="outline"
					disabled={mutation.isPending}
					onclick={() => (editingRules = true)}
				>
					Edit rules
				</Button>
				<div class="grid gap-3 sm:grid-cols-2">
					<SelectField
						label="Sort tracks"
						options={sorts}
						bind:value={definition.sort}
						disabled={mutation.isPending}
					/>
					<SelectField
						label="Sort direction"
						options={playOrder}
						bind:value={definition.order}
						disabled={mutation.isPending}
					/>
				</div>
				<NumberField
					label="Track limit"
					min={1}
					max={10000}
					bind:value={definition.limit}
					disabled={mutation.isPending}
				/>
			{:else}
				<SelectField
					label="My rating is at least"
					options={ratings}
					bind:value={stars}
					disabled={mutation.isPending}
				/>
			{/if}
			{#if mutation.isError}
				<p class="text-error" role="alert">
					{mutation.error instanceof ApiError && [400, 409].includes(mutation.error.status)
						? mutation.error.message
						: "Couldn't save the playlist."}
				</p>
			{/if}
			<div class="flex justify-end gap-2">
				<Button variant="ghost" disabled={mutation.isPending} onclick={onclose}>Cancel</Button>
				<Button
					type="submit"
					variant="primary"
					loading={mutation.isPending}
					disabled={!name.trim() || !validLimit}
				>
					Save
				</Button>
			</div>
		</form>
	</Modal>
{/if}

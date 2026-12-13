<!-- The host's settings for the Jam. What is typed stays as typed when the Jam changes meanwhile. -->
<script lang="ts">
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createJamMutation, setUpJam } from '../queries/jam.svelte';
	import type { Jam } from '../state/copy';

	interface Props {
		open: boolean;
		jam: Jam;
	}

	let { open = $bindable(), jam }: Props = $props();

	const LONGEST = 80;
	let name = $state('');
	let wait = $state(true);
	let steer = $state(false);

	$effect.pre(() => {
		if (!open) ({ name, songs_wait: wait, members_steer: steer } = jam);
	});

	const changed = $derived(
		name.trim() !== jam.name || wait !== jam.songs_wait || steer !== jam.members_steer
	);
	const save = createJamMutation(setUpJam, "Couldn't save the settings");
</script>

<Modal bind:open title="Jam settings" size="sm">
	<div class="flex flex-col gap-4">
		<TextField label="Name" maxlength={LONGEST} bind:value={name} />
		<ToggleRow
			label="Approve songs first"
			description="Songs from others wait for your OK."
			bind:checked={wait}
		/>
		<ToggleRow
			label="Others can skip and move songs"
			description="It works on the device you're playing on."
			bind:checked={steer}
		/>
	</div>
	{#snippet actions()}
		<Button variant="ghost" onclick={() => (open = false)}>Cancel</Button>
		<Button
			variant="primary"
			disabled={!changed || !name.trim()}
			loading={save.isPending}
			onclick={() =>
				save.mutate(
					{ name: name.trim(), songs_wait: wait, members_steer: steer },
					{ onSuccess: () => (open = false) }
				)}
		>
			Save
		</Button>
	{/snippet}
</Modal>

<!-- Who is in the Jam and who is asked to it. The host takes people out and asks more. -->
<script lang="ts">
	import { X } from 'lucide-svelte';
	import { getUserDirectoryV3Query } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import PeoplePicker from '$lib/ui/PeoplePicker.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { createJamMutation, hosts, inviteToJam, removeFromJam } from '../queries/jam.svelte';
	import type { Jam } from '../state/copy';
	import { nameOf } from '../state/jamItems';
	import { CROWD_TEXT, MOST_PEOPLE, NONE_TEXT, sayInvited, type Invitee } from '../state/people';

	interface Props {
		open: boolean;
		jam: Jam;
	}

	let { open = $bindable(), jam }: Props = $props();

	const hosting = $derived(hosts(jam));
	let chosen = $state<Invitee[]>([]);
	const directory = getUserDirectoryV3Query(() => open && hosting);
	const inJam = $derived(new Set(jam.people.flatMap((person) => person.user_id ?? [])));
	const accounts = $derived(inJam.size);
	// Whoever is in by now, or asked, is in the list above.
	const picked = $derived(chosen.filter((person) => !inJam.has(person.id)));

	const invite = createJamMutation(inviteToJam, "Couldn't invite them");
	const remove = createJamMutation(removeFromJam, "Couldn't remove them");

	function ask(): void {
		const asked = picked;
		invite.mutate(
			asked.map((person) => person.id),
			{
				onSuccess: () => {
					chosen = [];
					open = false;
					sayInvited(asked);
				}
			}
		);
	}
</script>

{#snippet inviting()}
	<Button variant="primary" disabled={picked.length === 0} loading={invite.isPending} onclick={ask}>
		Invite
	</Button>
{/snippet}

<Modal
	bind:open
	title="People"
	closeButton
	onclose={() => (chosen = [])}
	actions={hosting ? inviting : undefined}
>
	<ul>
		{#each jam.people as person (person.id)}
			<li class="flex min-h-9 items-center gap-2 text-sm font-medium max-md:min-h-11">
				<span class="min-w-0 truncate">{nameOf(person)}</span>
				{#if person.host}
					<StatusChip size="xs" class="shrink-0">host</StatusChip>
				{:else if person.state === 'invited'}
					<StatusChip size="xs" class="shrink-0">invited</StatusChip>
				{:else if person.state === 'waiting'}
					<StatusChip size="xs" class="shrink-0">at the door</StatusChip>
				{:else if !person.user_id}
					<span class="shrink-0 text-muted">(guest)</span>
				{/if}
				{#if hosting && !person.host}
					<IconButton
						size="xs"
						icon={X}
						label="Remove {person.name}"
						class="ml-auto max-md:size-11"
						onclick={() => remove.mutate(person.id)}
					/>
				{/if}
			</li>
		{/each}
	</ul>
	{#if hosting}
		<div class="mt-4 border-t border-line pt-4">
			<h3 class="mb-2 text-sm">Invite people</h3>
			<PeoplePicker
				bind:chosen={() => picked, (people) => (chosen = people)}
				people={directory}
				placeholder="Find people"
				noneText={NONE_TEXT}
				exclude={inJam}
				max={Math.max(0, MOST_PEOPLE - accounts)}
				maxText={CROWD_TEXT}
			/>
		</div>
	{/if}
</Modal>

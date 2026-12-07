<!--
	"Invite to your queue": people found by name among the server's users.
	Inviting from a queue that is no Jam yet makes it one, from its library
	songs, where it already plays; in a Jam it invites more people to it.
-->
<script lang="ts">
	import { Plus, Search, Users, X } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { getUserDirectoryV3Query } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { jamSession, libraryTrackIds } from '$lib/features/player/state/jamSession.svelte';
	import {
		createInviteToJamMutation,
		createStartJamMutation
	} from '$lib/features/jam/queries/jam.svelte';

	interface Props {
		open: boolean;
	}

	let { open = $bindable() }: Props = $props();

	type Person = { id: string; display_name: string };

	/** Matches shown at once; more letters narrow the rest. */
	const MATCHES = 6;

	let chosen = $state<Person[]>([]);
	let query = $state('');

	const people = getUserDirectoryV3Query(() => open);
	const start = createStartJamMutation();
	const invite = createInviteToJamMutation();
	const saving = $derived(start.isPending || invite.isPending);

	$effect.pre(() => {
		if (!open) return;
		chosen = [];
		query = '';
	});

	/** People already in the Jam, or invited to it. */
	const taken = $derived(
		new Set([
			authStore.user?.id,
			...(jamSession.view?.members.map((member) => member.user_id) ?? [])
		])
	);

	function matches(users: Person[]): Person[] {
		const wanted = query.trim().toLowerCase();
		if (!wanted) return [];
		return users
			.filter(
				(user) =>
					!taken.has(user.id) &&
					!chosen.some((person) => person.id === user.id) &&
					user.display_name.toLowerCase().includes(wanted)
			)
			.slice(0, MATCHES);
	}

	async function send() {
		const userIds = chosen.map((person) => person.id);
		const jam = jamSession.view;
		try {
			if (jam) {
				await invite.mutateAsync({ jamId: jam.id, userIds });
			} else {
				const queue = playerStore.queue;
				const trackIds = libraryTrackIds(queue);
				if (trackIds.length === 0) {
					toastStore.notify('Put songs from the library in your queue to start a Jam', 'warning');
					return;
				}
				const current = queue[playerStore.currentIndex];
				const playing = current ? libraryTrackIds(queue.slice(0, playerStore.currentIndex)) : [];
				const playingIndex =
					current && libraryTrackIds([current]).length === 1 ? playing.length : undefined;
				await start.mutateAsync({ trackIds, playingIndex, userIds });
			}
			open = false;
			const who = chosen.length === 1 ? chosen[0].display_name : `${chosen.length} people`;
			toastStore.notify(`Invited ${who}`, 'success');
		} catch {
			toastStore.notify("Couldn't send the invites", 'error');
		}
	}
</script>

<Modal bind:open title="Invite to your queue" icon={Users} size="md" closeButton>
	<div class="flex flex-col gap-4">
		<p class="text-sm text-muted">
			{jamSession.view
				? 'They join from their own account and add songs to this Jam.'
				: 'Your queue becomes a Jam: the people you invite join from their own account and add songs, and your device keeps playing it.'}
		</p>
		<fieldset class="flex flex-col gap-3">
			<legend class="mb-3 font-mono text-xs font-semibold tracking-[0.16em] text-muted uppercase">
				Inviting
			</legend>
			{#each chosen as person (person.id)}
				<div class="flex items-center gap-3 text-sm font-medium">
					<span class="min-w-0 flex-1 truncate">{person.display_name}</span>
					<IconButton
						size="xs"
						icon={X}
						label="Don't invite {person.display_name}"
						onclick={() => (chosen = chosen.filter((other) => other.id !== person.id))}
					/>
				</div>
			{:else}
				<p class="text-sm text-muted">No one yet. Find people by name below.</p>
			{/each}
		</fieldset>
		<QueryBoundary query={people} what="this server's users">
			{#snippet children(users)}
				<div class="flex flex-col gap-2">
					<Input
						label="Find people"
						placeholder="Find people by name"
						icon={Search}
						class="w-full"
						bind:value={query}
					/>
					{#each matches(users) as user (user.id)}
						<div class="flex items-center justify-between gap-3 px-1 text-sm">
							<span class="truncate">{user.display_name}</span>
							<IconButton
								size="xs"
								icon={Plus}
								label="Invite {user.display_name}"
								onclick={() => {
									chosen = [...chosen, user];
									query = '';
								}}
							/>
						</div>
					{:else}
						{#if query.trim()}
							<p class="px-1 text-sm text-muted">
								No one else by that name. People show up here once they save a display name under
								Profile.
							</p>
						{/if}
					{/each}
				</div>
			{/snippet}
		</QueryBoundary>
	</div>

	{#snippet actions()}
		<Button size="sm" onclick={() => (open = false)} disabled={saving}>Cancel</Button>
		<Button
			variant="primary"
			size="sm"
			loading={saving}
			disabled={chosen.length === 0}
			onclick={() => void send()}
		>
			Invite
		</Button>
	{/snippet}
</Modal>

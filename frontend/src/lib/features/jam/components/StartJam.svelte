<!--
	The queue's way into a Jam of one's own, and its sheet: how many songs go
	in, and who is asked. It starts with nobody picked too. Not drawn while
	the person is in somebody's Jam already.
-->
<script lang="ts">
	import { UsersRound } from 'lucide-svelte';
	import { getUserDirectoryV3Query } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import { createAppMutation } from '$lib/queries/effects';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import PeoplePicker from '$lib/ui/PeoplePicker.svelte';
	import { currentJam, sayJamFailed } from '../queries/jam.svelte';
	import { loadHost } from '../state/loadHost';
	import { CROWD_TEXT, MOST_PEOPLE, NONE_TEXT, sayInvited, type Invitee } from '../state/people';
	import { startSongs } from '../state/startSongs';

	let open = $state(false);
	let chosen = $state<Invitee[]>([]);
	let typed = $state('');

	const songs = $derived(startSongs());
	const directory = getUserDirectoryV3Query(() => open);
	const alone = $derived(directory.data?.every((person) => person.id === authStore.user?.id));

	const goesIn = $derived.by(() => {
		const { items, out, over } = songs;
		const go = items.length === 1 ? '1 song goes in' : `${items.length} songs go in`;
		const unknown = out && `${out} ${out === 1 ? "isn't" : "aren't"} in your library`;
		const spare = over && `${over} ${over === 1 ? "doesn't" : "don't"} fit`;
		if (unknown && spare) return `${go}. ${unknown} and ${spare}, so they stay out.`;
		if (!unknown && !spare) return `${go}, from the one playing.`;
		return `${go}. ${unknown || spare} and ${out + over === 1 ? 'stays' : 'stay'} out.`;
	});

	const start = createAppMutation(() => ({
		mutationFn: async (people: Invitee[]) => {
			const host = await loadHost();
			await host.start(people.map((person) => person.id));
		},
		// The queue this sits in is the Jam's panel by then.
		onSuccess: (_, people) => sayInvited(people),
		onError: (error) => sayJamFailed(error, "Couldn't start the Jam"),
		effects: () => []
	}));

	function show(): void {
		chosen = [];
		typed = '';
		open = true;
	}
</script>

{#if !currentJam()}
	<Button
		variant="ghost"
		size="sm"
		icon={UsersRound}
		aria-label="Start a Jam"
		class="max-md:h-11"
		locked={songs.items.length === 0 ? 'Play a song from your library first' : null}
		lockedTip="bottom"
		onclick={show}
	>
		Jam
	</Button>
{/if}

<Modal bind:open title="Start a Jam" dismissible={!start.isPending}>
	<p class="mb-4 text-muted">{goesIn}</p>
	{#if alone}
		<p class="text-sm font-medium">You're the only one here so far.</p>
	{:else}
		<PeoplePicker
			bind:chosen
			bind:typed
			people={directory}
			placeholder="Find people"
			noneText={NONE_TEXT}
			max={MOST_PEOPLE - 1}
			maxText={CROWD_TEXT}
		>
			{#snippet loading()}
				<div class="flex flex-col gap-3" role="status" aria-label="Loading">
					<span class="skeleton h-10 w-full"></span>
					<span class="skeleton h-5 w-40"></span>
				</div>
			{/snippet}
			{#snippet failed(_, retry)}
				<p class="text-sm">The people here didn't load. You can invite them later.</p>
				<Button variant="outline" size="sm" class="mt-1 self-start max-md:h-11" onclick={retry}>
					Try again
				</Button>
			{/snippet}
		</PeoplePicker>
		{#if directory.data && chosen.length === 0 && !typed.trim()}
			<p class="mt-2 px-1 text-sm text-muted">You can invite people later.</p>
		{/if}
	{/if}
	{#snippet actions()}
		<Button variant="ghost" disabled={start.isPending} onclick={() => (open = false)}>
			Cancel
		</Button>
		<Button variant="primary" loading={start.isPending} onclick={() => start.mutate(chosen)}>
			Start
		</Button>
	{/snippet}
</Modal>

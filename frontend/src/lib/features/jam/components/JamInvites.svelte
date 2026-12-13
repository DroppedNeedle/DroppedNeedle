<!--
	The Jams that invite the person, the newest first. Nothing else of one
	shows before they join it.
-->
<script lang="ts">
	import { UsersRound, X } from 'lucide-svelte';
	import { createAppMutation } from '$lib/queries/effects';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import type { JamInvite } from '../queries/jam.svelte';
	import { enterJam, passJam } from '../state/jamDrawer.svelte';
	import { hostName } from '../state/jamItems';

	interface Props {
		invites: JamInvite[];
		onclose: () => void;
	}

	let { invites, onclose }: Props = $props();

	// Both answer in the Jam's copy, and say themselves when they fail.
	const join = createAppMutation(() => ({ mutationFn: enterJam, effects: () => [] }));
	const pass = createAppMutation(() => ({ mutationFn: passJam, effects: () => [] }));
	const busy = $derived(join.isPending || pass.isPending);
</script>

<header class="flex items-center gap-2 border-b border-line py-2 pr-2 pl-4">
	<h2 class="min-w-0 flex-1 truncate text-lg font-semibold">Jams</h2>
	<IconButton size="sm" icon={X} label="Close Jams" class="max-md:size-11" onclick={onclose} />
</header>
<div class="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4">
	{#each invites as invite, at (invite.jam_id)}
		<Card variant="bordered" padding="md">
			<div>
				<p class="text-sm text-muted">{hostName(invite.host_name, true)} invited you</p>
				<h3 class="truncate text-base font-semibold">{invite.name}</h3>
			</div>
			<div class="mt-1 flex gap-2">
				<Button
					variant={at === 0 ? 'primary' : 'outline'}
					class="min-w-24"
					loading={join.isPending && join.variables === invite.jam_id}
					disabled={busy}
					onclick={() => join.mutate(invite.jam_id)}
				>
					Join
				</Button>
				<Button variant="ghost" disabled={busy} onclick={() => pass.mutate(invite.jam_id)}>
					Not now
				</Button>
			</div>
		</Card>
	{:else}
		<div class="my-auto">
			<EmptyState
				icon={UsersRound}
				title="No Jam right now"
				description="Start one from your queue."
			/>
		</div>
	{/each}
</div>

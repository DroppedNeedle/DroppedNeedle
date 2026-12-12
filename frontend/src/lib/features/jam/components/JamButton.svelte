<!--
	The Jam in the top bar, drawn while the person is in one or invited to
	one. It opens the drawer. Invites show their number until answered.
-->
<script lang="ts">
	import { UsersRound } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { currentInvites, currentJam } from '../queries/jam.svelte';
	import { jamDrawer } from '../state/jamDrawer.svelte';

	const jam = $derived(currentJam());
	const invites = $derived(jam ? 0 : currentInvites().length);
	const label = $derived(jam ? jam.name : `${invites} Jam ${invites === 1 ? 'invite' : 'invites'}`);
</script>

<span class="relative inline-flex">
	<IconButton
		{label}
		icon={UsersRound}
		aria-haspopup="dialog"
		aria-expanded={jamDrawer.open}
		onclick={() => (jamDrawer.open = true)}
	/>
	{#if invites}<span class="count" aria-hidden="true">{invites}</span>{/if}
</span>

<style>
	.count {
		position: absolute;
		top: -0.0625rem;
		right: -0.125rem;
		display: grid;
		min-width: 1.25rem;
		height: 1.25rem;
		place-items: center;
		padding: 0 0.3125rem;
		border: 1px solid var(--dn-action-edge);
		border-radius: 999px;
		background: var(--dn-action);
		color: var(--dn-action-content);
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		line-height: 1;
		pointer-events: none;
	}
</style>

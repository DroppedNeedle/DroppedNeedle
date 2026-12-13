<!--
	The Jam in the top bar, drawn while the person is in one or invited to
	one. It opens the drawer. Its number is what waits for them: invites, or
	for a host the songs people asked for.
-->
<script lang="ts">
	import { UsersRound } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { currentInvites, currentJam, hosts } from '../queries/jam.svelte';
	import { jamDrawer } from '../state/jamDrawer.svelte';

	const jam = $derived(currentJam());
	const count = $derived.by(() => {
		if (!jam) return currentInvites().length;
		return hosts(jam) ? jam.waiting.length : 0;
	});
	const label = $derived.by(() => {
		if (!jam) return `${count} Jam ${count === 1 ? 'invite' : 'invites'}`;
		return count ? `${jam.name}, ${count} ${count === 1 ? 'song' : 'songs'} waiting` : jam.name;
	});
</script>

<span class="relative inline-flex">
	<IconButton
		{label}
		icon={UsersRound}
		aria-haspopup="dialog"
		aria-expanded={jamDrawer.open}
		onclick={() => (jamDrawer.open = true)}
	/>
	{#if count}<span class="count" aria-hidden="true">{count}</span>{/if}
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

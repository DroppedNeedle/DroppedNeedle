<!--
	The Jam's drawer, over whatever page the person is on: the Jam they are
	in, or the ones that invite them.
-->
<script lang="ts">
	import { X } from 'lucide-svelte';
	import { clearOfPlayer, playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SideDrawer from '$lib/ui/SideDrawer.svelte';
	import { getJamQuery } from '../queries/jam.svelte';
	import { jamDrawer } from '../state/jamDrawer.svelte';
	import JamInvites from './JamInvites.svelte';
	import JamPanel from './JamPanel.svelte';

	const query = getJamQuery();
	const label = $derived(query.data ? (query.data.jam?.name ?? 'Jams') : 'Jam');

	const close = () => void (jamDrawer.open = false);

	// One drawer at a time: the one opened last stays.
	$effect(() => {
		if (jamDrawer.open) playerDrawer.open = false;
	});
	$effect(() => {
		if (playerDrawer.open) jamDrawer.open = false;
	});
</script>

<SideDrawer
	bind:open={jamDrawer.open}
	{label}
	closeLabel="Close {label}"
	bottom={clearOfPlayer()}
	onclose={close}
>
	<div class="dn-jam-drawer">
		{#if !query.data}
			<header class="flex items-center gap-2 pt-2.5 pr-2 pl-4">
				<h2 class="flex-1 text-lg leading-7 font-semibold">Jam</h2>
				<IconButton size="sm" icon={X} label="Close" class="max-md:size-11" onclick={close} />
			</header>
		{/if}
		<QueryBoundary {query} what="Your Jam">
			{#snippet loading()}
				<div class="flex flex-col gap-3 px-4 pt-1">
					<span class="skeleton h-4 w-56"></span>
					<span class="mt-1 flex gap-2">
						<span class="skeleton h-5 w-28 rounded-full"></span>
						<span class="skeleton h-5 w-14 rounded-full"></span>
					</span>
					<div class="mt-4 flex flex-col gap-4">
						{#each { length: 8 } as _, at (at)}
							<div class="flex items-center gap-3">
								<span class="skeleton size-10 shrink-0"></span>
								<div class="flex flex-1 flex-col gap-2">
									<span class="skeleton h-3.5 w-3/5"></span>
									<span class="skeleton h-3 w-2/5"></span>
								</div>
							</div>
						{/each}
					</div>
				</div>
			{/snippet}
			{#snippet children({ jam, invites })}
				{#if jam}
					<JamPanel {jam} onclose={close} />
				{:else}
					<JamInvites {invites} onclose={close} />
				{/if}
			{/snippet}
		</QueryBoundary>
	</div>
</SideDrawer>

<style>
	.dn-jam-drawer {
		display: flex;
		min-height: 0;
		flex: 1;
		flex-direction: column;
		overflow: hidden;
	}
	/* On phones the drawer scrolls as one panel so Steer, Listen along and Waiting
	   never crush the queue list to zero height. */
	@media (max-width: 767px) {
		.dn-jam-drawer {
			overflow-y: auto;
			overscroll-behavior: contain;
		}
		.dn-jam-drawer > :global(*) {
			flex-shrink: 0;
		}
		.dn-jam-drawer > :global(.min-h-0.flex-1) {
			min-height: 14rem;
		}
	}
</style>

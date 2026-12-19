<!--
	Where an album stands in the caller's library, in the same words on every
	screen: In library (acid, a tick), On the server (plain, a server) and
	Waiting (dashed, an hourglass). An album the server lacks has no mark.
	`long` says "In your library" and "Waiting for approval", for an album's
	own page. `quiet` is the muted mono line a song row carries, and shows
	only On the server and Waiting.
-->
<script lang="ts">
	import { Check, Hourglass, Server } from 'lucide-svelte';
	import { notMine, type LibraryPlace } from '$lib/features/library/state/place';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		place: LibraryPlace;
		long?: boolean;
		quiet?: boolean;
		size?: 'xs' | 'sm' | 'md';
		/** Layout only: margin, position. */
		class?: string;
	}

	let { place, long = false, quiet = false, size = 'xs', class: className = '' }: Props = $props();
</script>

{#if quiet}
	{#if notMine(place)}
		<span
			class="inline-flex items-center gap-1 whitespace-nowrap font-mono text-xs text-muted {className}"
		>
			{#if place === 'on_server'}
				<Server class="size-3" aria-hidden="true" />On the server
			{:else}
				<Hourglass class="size-3" aria-hidden="true" />{long ? 'Waiting for approval' : 'Waiting'}
			{/if}
		</span>
	{/if}
{:else if place === 'yours'}
	<StatusChip tone="action" {size} icon={Check} class={className}>
		{long ? 'In your library' : 'In library'}
	</StatusChip>
{:else if place === 'on_server'}
	<StatusChip tone="neutral" {size} icon={Server} class={className}>On the server</StatusChip>
{:else if place === 'waiting'}
	<StatusChip look="waiting" class={className}>
		{long ? 'Waiting for approval' : 'Waiting'}
	</StatusChip>
{/if}

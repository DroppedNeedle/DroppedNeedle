<!-- The top of the panel: the Jam's name, one line on what it does, who is in it, and the way out. -->
<script lang="ts">
	import { LogOut, X } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { createJamMutation, leaveJam } from '../queries/jam.svelte';
	import type { Jam, JamPerson } from '../state/copy';
	import { hosts, nameOf } from '../state/jamItems';

	interface Props {
		jam: Jam;
		status: string;
		onpeople: () => void;
		onclose: () => void;
	}

	let { jam, status, onpeople, onclose }: Props = $props();

	// Two lines of names at most, then how many more: fewer fit on a phone.
	const ALL = 7;
	const WIDE = 8;
	const NARROW = 6;
	const some = $derived(jam.people.length > ALL);
	const shown = $derived(some ? jam.people.slice(0, WIDE) : jam.people);

	const leave = createJamMutation(leaveJam, "Couldn't leave the Jam");

	const roleOf = ({ host, state }: JamPerson): string =>
		host ? ' · host' : state === 'invited' ? ' · invited' : '';
</script>

<header class="px-4 pt-2.5 pb-1.5">
	<div class="flex items-center gap-2">
		<h2 class="min-w-0 flex-1 truncate text-lg leading-7 font-semibold">{jam.name}</h2>
		<IconButton
			size="sm"
			icon={X}
			label="Close {jam.name}"
			class="-mr-2 max-md:size-11"
			onclick={onclose}
		/>
	</div>
	<p class="min-h-5 truncate text-sm text-muted" role="status" title={status}>{status}</p>
	<div class="flex items-center gap-2">
		<div class="min-w-0 flex-1">
			<button type="button" class="people" aria-label="People in the Jam" onclick={onpeople}>
				{#each shown as person, at (person.id)}
					<StatusChip size="xs" class="max-w-full {some && at >= NARROW ? 'max-md:hidden' : ''}">
						<span class="flex min-w-0 whitespace-pre">
							<span class="truncate">{nameOf(person)}</span>{roleOf(person)}
						</span>
					</StatusChip>
				{/each}
				{#if some}
					<StatusChip size="xs" class="md:hidden">+{jam.people.length - NARROW}</StatusChip>
					{#if jam.people.length > WIDE}
						<StatusChip size="xs" class="max-md:hidden">+{jam.people.length - WIDE}</StatusChip>
					{/if}
				{/if}
			</button>
		</div>
		{#if !hosts(jam)}
			<Button
				variant="ghost"
				size="sm"
				icon={LogOut}
				class="-mr-2 shrink-0 max-md:h-11"
				loading={leave.isPending}
				onclick={() => leave.mutate()}
			>
				Leave
			</Button>
		{/if}
	</div>
</header>

<style>
	.people {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		align-content: center;
		gap: 0.25rem;
		max-width: 100%;
		min-height: 2.25rem;
		padding-block: 0.375rem;
		border-radius: 0.25rem;
		cursor: pointer;
	}
	@media (max-width: 767px) {
		.people {
			min-height: 2.75rem;
		}
	}
</style>

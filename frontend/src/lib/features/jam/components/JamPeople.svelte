<!-- Who is in the Jam and who is asked to it. -->
<script lang="ts">
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import type { JamPerson } from '../state/copy';
	import { nameOf } from '../state/jamItems';

	interface Props {
		open: boolean;
		people: JamPerson[];
	}

	let { open = $bindable(), people }: Props = $props();
</script>

<Modal bind:open title="People" closeButton>
	<ul>
		{#each people as person (person.id)}
			<li class="flex min-h-9 items-center gap-2 text-sm font-medium max-md:min-h-11">
				<span class="min-w-0 truncate">{nameOf(person)}</span>
				{#if person.host}
					<StatusChip size="xs">host</StatusChip>
				{:else if person.state === 'invited'}
					<StatusChip size="xs">invited</StatusChip>
				{/if}
			</li>
		{/each}
	</ul>
</Modal>

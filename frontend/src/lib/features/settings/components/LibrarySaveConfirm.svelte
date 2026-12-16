<!--
	The question a library save asks when its preview says folders, files or
	queued work are affected (libraryCard.svelte.ts). Mounted once by whoever
	owns the form: Settings > Library, or the card on its own in the setup
	guide.
-->
<script lang="ts">
	import { CircleCheckBig, TriangleAlert } from 'lucide-svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import type { LibraryCard } from './libraryCard.svelte';

	let { card }: { card: LibraryCard } = $props();

	const impact = $derived(card.preview);
</script>

<ConfirmDialog
	bind:open={() => card.asking, (open) => !open && card.answer(false)}
	title="Save library policy changes?"
	confirmLabel="Save policies"
	focusTitle
	onconfirm={() => card.answer(true)}
>
	{#if impact}<div class="space-y-3 text-sm">
			<p>
				<strong>
					{impact.indexed_file_count?.toLocaleString() ?? 'An unknown number of'} indexed files
				</strong>
				and {impact.on_disk_file_count?.toLocaleString() ?? 'an unknown number of'} files on disk are
				in the affected folders.
			</p>
			{#if impact.content_will_become_unavailable}
				<p class="flex items-start gap-2">
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
					<span>Some music will become unavailable once you apply the changes.</span>
				</p>
			{/if}
			{#if impact.queued_work_will_be_cancelled}
				<p class="flex items-start gap-2">
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
					<span>Queued work in these folders will be cancelled when this is saved.</span>
				</p>
			{/if}
			{#each impact.warnings as warning, index (`${index}:${warning}`)}
				<p class="text-muted">{warning}</p>
			{/each}
			<p class="flex items-center gap-2 text-success">
				<CircleCheckBig class="size-4" aria-hidden="true" /> Saving does not start a scan.
			</p>
		</div>{/if}
</ConfirmDialog>

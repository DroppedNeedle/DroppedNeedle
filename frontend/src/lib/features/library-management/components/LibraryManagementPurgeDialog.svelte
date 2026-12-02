<!--
	Purging the original baselines: the panel with its button, and the dialog
	that shows what the purge removes and asks for the typed phrase.
-->
<script lang="ts">
	import { ArchiveRestore } from 'lucide-svelte';

	import { LIBRARY_MANAGEMENT_CONFIRMATION_PHRASE } from '$lib/features/library-management/queries/LibraryManagementConfirmation';
	import {
		createPreviewLibraryManagementBaselinePurgeMutation,
		createPurgeLibraryManagementBaselinesMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import { formatBytes } from '$lib/utils/formatting';
	import { createUuid } from '$lib/utils/uuid';

	interface Props {
		/** Shows why the impact check failed, beside the tab's other errors. */
		onerror: (message: string) => void;
		/** Omit the inline trigger card when opened via the exported `open()` method. */
		hideTrigger?: boolean;
	}

	let { onerror, hideTrigger = false }: Props = $props();

	const purgeImpact = createPreviewLibraryManagementBaselinePurgeMutation();
	const purgeBaselines = createPurgeLibraryManagementBaselinesMutation();

	let purgeOpen = $state(false);

	const blocked = $derived(
		Boolean(purgeImpact.data?.blocked_journal_count || purgeImpact.data?.active_restore_count)
	);

	export async function open(): Promise<void> {
		try {
			await purgeImpact.mutateAsync();
			purgeOpen = true;
		} catch (error) {
			onerror(error instanceof Error ? error.message : 'Could not inspect original backups.');
		}
	}

	async function confirmPurge(): Promise<void> {
		const impact = purgeImpact.data;
		if (!impact) return;
		await purgeBaselines.mutateAsync({
			impact_token: impact.impact_token,
			typed_confirmation: LIBRARY_MANAGEMENT_CONFIRMATION_PHRASE,
			idempotency_key: createUuid()
		});
	}
</script>

{#if !hideTrigger}
	<Card variant="bordered" padding="sm" class="sm:col-span-2">
		<div class="flex flex-wrap items-center justify-between gap-3">
			<div>
				<strong class="text-sm">Original backups</strong>
				<p class="text-xs text-muted">
					Permanently removes saved backups of your files from before DroppedNeedle organized them.
				</p>
			</div>
			<Button
				variant="danger-ghost"
				size="sm"
				icon={ArchiveRestore}
				disabled={purgeImpact.isPending}
				onclick={() => void open()}
			>
				Purge backups...
			</Button>
		</div>
	</Card>
{/if}

<ConfirmDialog
	bind:open={purgeOpen}
	title="Purge original backups?"
	confirmLabel="Purge backups"
	tone="danger"
	paper
	focusTitle
	phrase={LIBRARY_MANAGEMENT_CONFIRMATION_PHRASE}
	pending={purgeBaselines.isPending}
	canConfirm={!blocked}
	onconfirm={confirmPurge}
>
	{#if purgeImpact.data}
		{@const trackCount = purgeImpact.data.baseline_count}
		{@const trackLabel = `${trackCount.toLocaleString()} ${trackCount === 1 ? 'track' : 'tracks'}`}
		<p class="text-sm">
			This permanently deletes saved backups for <strong>{trackLabel}</strong>
			({formatBytes(purgeImpact.data.referenced_blob_bytes)}). Your music files stay untouched, but
			Restore originals can no longer put these tracks back.
		</p>
		{#if blocked}
			<div class="alert alert-error mt-3 text-sm">
				Recovery or restore work is active. Purge is blocked.
			</div>
		{/if}
	{/if}
</ConfirmDialog>

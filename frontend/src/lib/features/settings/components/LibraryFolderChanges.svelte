<!--
	What waits on the person in the Folders row of Settings > Library: saved
	folder changes not applied to the catalog yet, and removed folders whose
	tracks are still in it, each with its action (Apply changes, Restore,
	Drop tracks) and its confirm. The row shows the same on its folded line.
-->
<script lang="ts">
	import { TriangleAlert } from 'lucide-svelte';
	import {
		getLibraryRestorableRootsQuery,
		getRemovedLibraryRootsQuery
	} from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import {
		createDropRemovedRootTracksMutation,
		createPreviewLibraryPolicyApplyMutation,
		createRestoreLibraryRootsMutation
	} from '$lib/features/library-management/queries/LibraryPolicyMutations.svelte';
	import { createRequestLibraryRunMutation } from '$lib/features/library-management/queries/LibraryOperationMutations.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import type { LibraryCard } from './libraryCard.svelte';
	import { removedFolders, type RemovedFolder } from './removedFolders';

	let { library }: { library: LibraryCard } = $props();

	const restorableQuery = getLibraryRestorableRootsQuery(() => authStore.isAdmin);
	const removedRootsQuery = getRemovedLibraryRootsQuery(() => authStore.isAdmin);
	const restore = createRestoreLibraryRootsMutation();
	const dropRemovedTracks = createDropRemovedRootTracksMutation();
	const applyPreview = createPreviewLibraryPolicyApplyMutation();
	const requestRun = createRequestLibraryRunMutation();

	let applyOpen = $state(false);
	let restoreOpen = $state(false);
	let restorePaths = $state<Record<string, string>>({});
	let dropOpen = $state(false);
	let dropTarget = $state<RemovedFolder | null>(null);

	const restorableRoots = $derived(restorableQuery.data?.restorable_roots ?? []);
	const currentSettings = $derived(library.currentSettings);
	const removedRootsRevision = $derived(
		removedRootsQuery.data?.policy_revision || currentSettings?.policy_revision || ''
	);
	const removed = $derived(
		removedFolders(removedRootsQuery.data?.removed_roots ?? [], restorableRoots)
	);

	function openRestore(): void {
		restorePaths = Object.fromEntries(restorableRoots.map((entry) => [entry.root_id, entry.path]));
		restoreOpen = true;
	}

	function openDrop(entry: RemovedFolder): void {
		dropTarget = entry;
		dropOpen = true;
	}

	async function confirmDrop(): Promise<void> {
		if (!dropTarget || !removedRootsRevision) return;
		await dropRemovedTracks.mutateAsync({
			root_id: dropTarget.root_id,
			expected_policy_revision: removedRootsRevision
		});
	}

	function removedStatus(entry: RemovedFolder): string {
		const count =
			entry.indexed_track_count > 0
				? `${entry.indexed_track_count.toLocaleString()} indexed ${entry.indexed_track_count === 1 ? 'track' : 'tracks'}`
				: 'No indexed tracks';
		if (entry.overlapping_root_label) return `${count} · can't restore, it overlaps a folder`;
		if (entry.restorable) return `${count} · restores without a rescan`;
		return count;
	}

	async function confirmRestore(): Promise<void> {
		const revision = restorableQuery.data?.policy_revision;
		const draft = library.section.draft;
		if (!revision || !draft) return;
		const result = await restore.mutateAsync({
			expected_policy_revision: revision,
			paths: restorePaths
		});
		const draftIds = new Set(draft.library_roots.map((root) => root.id));
		draft.library_roots = [
			...draft.library_roots,
			...result.library_roots
				.filter((root) => !draftIds.has(root.id))
				.map((root) => ({
					...root,
					rules: root.rules.map((rule) => ({ ...rule }))
				}))
		];
	}

	async function previewApply(): Promise<void> {
		const settings = currentSettings;
		if (!settings?.pending_policy_revision) return;
		try {
			await applyPreview.mutateAsync({
				scope_ids: settings.affected_scope_ids,
				expected_policy_revision: settings.pending_policy_revision
			});
		} catch {
			return;
		}
		applyOpen = true;
	}

	async function confirmApply(): Promise<void> {
		const preview = applyPreview.data;
		if (!preview) return;
		await requestRun.mutateAsync({
			kind: 'policy_reconcile',
			scope_ids: preview.scope_ids,
			expected_policy_revision: preview.policy_revision
		});
	}
</script>

{#if library.settingsQuery.isError && library.settingsQuery.data}
	<p class="flex items-start gap-2 text-sm">
		<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
		<span>Couldn't refresh these settings. Saving still checks for changes made elsewhere.</span>
	</p>
{/if}

{#if currentSettings?.reconciliation_required}
	<Card variant="note" tone="warning" padding="sm">
		<div class="flex flex-wrap items-center gap-3">
			<div class="min-w-0 flex-1 text-sm">
				<p class="flex items-center gap-2 font-semibold">
					<TriangleAlert class="size-4 shrink-0 text-warning" aria-hidden="true" />
					Changes waiting to be applied
				</p>
				<p class="mt-1 text-muted">
					New work already follows them. Apply them to update what the catalog holds.
				</p>
			</div>
			<Button
				variant="warning"
				size="sm"
				loading={applyPreview.isPending}
				onclick={() => void previewApply()}
			>
				Apply changes...
			</Button>
		</div>
		{#if applyPreview.isError}
			<p class="mt-2 text-sm text-error" role="alert">
				Could not preview the changes. Nothing was started.
			</p>
		{/if}
	</Card>
{/if}

{#if removed.length > 0}
	<Card variant="note" tone="warning" padding="sm">
		<section aria-label="Removed folders still in the catalog" class="flex flex-col gap-3">
			<div class="flex flex-wrap items-start justify-between gap-3">
				<div class="min-w-0 flex-1 text-sm">
					<p class="flex items-center gap-2 font-semibold">
						<TriangleAlert class="size-4 shrink-0 text-warning" aria-hidden="true" />
						Removed folders still in the catalog
					</p>
					<p class="mt-1 text-muted">Restore a folder to keep using it, or drop its tracks.</p>
				</div>
				{#if restorableRoots.length > 0}
					<Button variant="outline" size="sm" loading={restore.isPending} onclick={openRestore}>
						Restore folders...
					</Button>
				{/if}
			</div>
			{#each removed as entry (entry.root_id)}
				<div
					class="flex flex-wrap items-center justify-between gap-3 rounded-field border border-line bg-base-100 px-3.5 py-3"
				>
					<div class="min-w-0 flex-1 space-y-0.5">
						<div class="flex flex-wrap items-center gap-2">
							<strong class="font-mono text-sm break-all">{entry.path ?? entry.root_id}</strong>
							{#if entry.overlapping_root_label}
								<StatusChip tone="warning">Overlaps "{entry.overlapping_root_label}"</StatusChip>
							{:else if entry.restorable}
								<StatusChip tone="neutral">Folder on disk</StatusChip>
							{/if}
						</div>
						<p class="text-xs text-muted">{removedStatus(entry)}</p>
					</div>
					{#if entry.indexed_track_count > 0}
						<Button
							variant="outline"
							size="sm"
							disabled={!removedRootsRevision || dropRemovedTracks.isPending}
							onclick={() => openDrop(entry)}
						>
							Drop tracks...
						</Button>
					{/if}
				</div>
			{/each}
		</section>
	</Card>
{/if}

<ConfirmDialog
	bind:open={applyOpen}
	title="Apply policy changes?"
	confirmLabel="Apply policy changes"
	tone="warning"
	focusTitle
	pending={requestRun.isPending}
	onconfirm={confirmApply}
>
	{#if applyPreview.data}
		<p class="text-sm text-muted">
			About {applyPreview.data.estimated_file_count.toLocaleString()} files will be reconciled. Catalog
			changes already made stay safe if the job is paused or stopped.
		</p>
		{#if applyPreview.data.content_will_become_unavailable}
			<p class="mt-3 flex items-start gap-2 text-sm">
				<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
				<span>
					Music in Excluded folders will become unavailable to DroppedNeedle and connected apps.
				</span>
			</p>
		{/if}
	{/if}
</ConfirmDialog>

<ConfirmDialog
	bind:open={restoreOpen}
	title="Restore removed folders"
	message="These folders still have tracks in the catalog. Restoring keeps their identities, so nothing is scanned twice."
	confirmLabel="Restore {restorableRoots.length === 1 ? 'folder' : 'folders'}"
	tone="warning"
	focusTitle
	pending={restore.isPending}
	onconfirm={confirmRestore}
>
	<div class="mt-4 space-y-4">
		{#each restorableRoots as entry (entry.root_id)}
			<Field
				label={`Folder ${entry.root_id.slice(0, 8)}…`}
				help={`${
					entry.indexed_file_count > 0
						? `Recovered from ${entry.indexed_file_count.toLocaleString()} catalog ${entry.indexed_file_count === 1 ? 'file' : 'files'}.`
						: 'Check this is the original folder path.'
				} A wrong path duplicates your library on the next scan.`}
			>
				{#snippet children(control)}
					<Input
						{...control}
						label={`Path for ${entry.root_id}`}
						mono
						class="w-full"
						bind:value={restorePaths[entry.root_id]}
					/>
				{/snippet}
			</Field>
		{/each}
	</div>
</ConfirmDialog>

<ConfirmDialog
	bind:open={dropOpen}
	title={dropTarget
		? `Drop catalog tracks for ${dropTarget.path ?? dropTarget.root_id}?`
		: 'Drop catalog tracks?'}
	confirmLabel="Drop catalog tracks"
	cancelLabel="Cancel"
	tone="warning"
	focusTitle
	pending={dropRemovedTracks.isPending}
	canConfirm={Boolean(dropTarget && removedRootsRevision)}
	onconfirm={confirmDrop}
>
	{#if dropTarget}
		<p class="text-sm text-muted">
			This marks <strong class="text-base-content">
				{dropTarget.indexed_track_count.toLocaleString()} indexed
				{dropTarget.indexed_track_count === 1 ? 'track' : 'tracks'}
			</strong>
			from the removed folder
			<span class="font-mono break-all text-base-content">
				{dropTarget.path ?? dropTarget.root_id}
			</span>
			as missing in the catalog.{#if dropTarget.overlapping_root_label}
				Your folder "{dropTarget.overlapping_root_label}" is not affected.{/if}
		</p>
		<p class="mt-2 text-xs text-muted">
			No files on disk are deleted. Play history, favorites and ratings stay in the database.
		</p>
	{/if}
</ConfirmDialog>

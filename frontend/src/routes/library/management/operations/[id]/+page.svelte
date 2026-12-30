<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ArrowRight, ChevronDown, RotateCcw, Undo2 } from 'lucide-svelte';

	import MixedUndoSheet from '$lib/features/library-management/components/MixedUndoSheet.svelte';
	import { managementPlanAlbum } from '$lib/features/library-management/components/LibraryManagementDisplay';
	import {
		createReplanFailedManagementJobMutation,
		createUndoLibraryManagementOperationMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import { rememberLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
	import {
		getLibraryManagementOperationQuery,
		getLibraryManagementOperationResultsQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		LibraryManagementUndoBlockedBundle,
		LibraryManagementUndoCleanBundle
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import Receipt, { type ReceiptSection } from '$lib/ui/Receipt.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';

	const jobId = $derived(page.params.id ?? '');
	const opQuery = getLibraryManagementOperationQuery(
		() => authStore.user?.id,
		() => jobId
	);
	const resultsQuery = getLibraryManagementOperationResultsQuery(
		() => authStore.user?.id,
		() => jobId,
		() => 100,
		() => opQuery.data?.state ?? null
	);
	const undoMutation = createUndoLibraryManagementOperationMutation();
	const replanFailed = createReplanFailedManagementJobMutation();

	let undoConfirmOpen = $state(false);
	let mixedUndoOpen = $state(false);
	let mixedBlocked = $state.raw<LibraryManagementUndoBlockedBundle[]>([]);
	let mixedClean = $state.raw<LibraryManagementUndoCleanBundle[]>([]);

	const detail = $derived(opQuery.data ?? null);
	const items = $derived(resultsQuery.data?.pages.flatMap((page) => page.items) ?? []);

	function folderOf(path: string | null | undefined): string {
		if (!path) return '';
		const idx = path.lastIndexOf('/');
		return idx >= 0 ? path.slice(0, idx) : path;
	}

	const albumDiffs = $derived.by(() => {
		const map: Record<
			string,
			{
				key: string;
				title: string;
				sourceFolder: string;
				destFolder: string;
				fileCount: number;
				failedCount: number;
				skippedCount: number;
			}
		> = Object.create(null);
		for (const item of items) {
			const key = item.plan.local_album_id ?? `group-${item.plan.bundle_ordinal}`;
			const existing = map[key];
			if (existing) {
				existing.fileCount += 1;
				if (item.work_state === 'failed') existing.failedCount += 1;
				if (item.work_state === 'skipped') existing.skippedCount += 1;
			} else {
				map[key] = {
					key,
					title: managementPlanAlbum(item.plan) || 'Album',
					sourceFolder: folderOf(item.plan.source_relative_path),
					destFolder: folderOf(item.plan.destination_relative_path),
					fileCount: 1,
					failedCount: item.work_state === 'failed' ? 1 : 0,
					skippedCount: item.work_state === 'skipped' ? 1 : 0
				};
			}
		}
		return Object.values(map);
	});

	const isAutomatic = $derived(
		Boolean(detail && (detail.origin !== 'manual' || detail.mode === 'automatic_apply'))
	);

	const canUndo = $derived(
		Boolean(
			detail &&
			(detail.mode === 'apply' || detail.mode === 'automatic_apply') &&
			detail.phase === 'complete' &&
			detail.succeeded_count > 0 &&
			['succeeded', 'failed', 'stopped'].includes(detail.state) &&
			detail.undo_available_count > 0 &&
			(!detail.undo_expires_at || detail.undo_expires_at * 1000 > Date.now())
		)
	);
	const canRetry = $derived(Boolean(detail && detail.failed_count > 0));

	const receiptTitle = $derived.by(() => {
		if (!detail) return 'ORGANIZE RECEIPT';
		if (detail.mode === 'undo') return 'UNDO RECEIPT';
		if (detail.mode === 'baseline_restore') return 'RESTORE RECEIPT';
		if (detail.mode === 'tag_edit') return 'TAG EDIT RECEIPT';
		return 'ORGANIZE RECEIPT';
	});

	const totalAlbumCount = $derived(Math.max(detail?.summary?.bundle_count ?? 0, albumDiffs.length));

	const receiptSections = $derived.by((): ReceiptSection[] => {
		if (!detail) return [];
		return [
			{
				head: 'SUMMARY',
				rows: [
					{ label: 'Updated', values: [String(detail.succeeded_count)] },
					{ label: 'Skipped', values: [String(detail.skipped_count)] },
					{ label: 'Failed', values: [String(detail.failed_count)] },
					{ label: 'Profile', values: [detail.profile_name] }
				]
			}
		];
	});

	async function confirmDirectUndo(): Promise<void> {
		if (!detail) return;
		try {
			const result = await undoMutation.mutateAsync({
				jobId: detail.job_id,
				request: {
					expected_operation_row_revision: detail.operation_row_revision,
					idempotency_key: createUuid(),
					mode: 'direct'
				}
			});
			if (result.status === 'needs_review') {
				mixedBlocked = result.blocked_bundles;
				mixedClean = result.clean_bundles;
				mixedUndoOpen = true;
			} else if (result.status === 'preview') {
				rememberLibraryManagementPreviewToken(result.job_id, result.preview_token);
				await goto(
					withBasePath(`/library/management/previews/${encodeURIComponent(result.job_id)}`)
				);
			}
		} catch {
			// Mutation onError reports feedback.
		}
	}

	async function confirmMixedUndo(cleanOrdinals: number[]): Promise<void> {
		if (!detail || !cleanOrdinals.length) return;
		try {
			await undoMutation.mutateAsync({
				jobId: detail.job_id,
				request: {
					expected_operation_row_revision: detail.operation_row_revision,
					idempotency_key: createUuid(),
					mode: 'direct',
					bundle_ordinals: cleanOrdinals
				}
			});
			mixedUndoOpen = false;
		} catch {
			// Mutation onError reports feedback.
		}
	}

	async function handleRetry(): Promise<void> {
		if (!detail) return;
		try {
			const created = await replanFailed.mutateAsync({
				jobId: detail.job_id,
				request: { idempotency_key: createUuid() }
			});
			rememberLibraryManagementPreviewToken(created.job_id, created.preview_token);
			await goto(
				withBasePath(`/library/management/previews/${encodeURIComponent(created.job_id)}`)
			);
		} catch {
			// Mutation onError reports feedback.
		}
	}
</script>

<svelte:head><title>Run details - DroppedNeedle</title></svelte:head>

<div class="min-h-[calc(100vh-200px)] pb-16">
	<ListPageHeader
		compact
		title="Run details"
		lede={detail
			? `${isAutomatic ? 'Automatic' : 'Manual'} · ${detail.profile_name}`
			: 'Loading run details...'}
		backHref={withBasePath('/library/management?tab=activity')}
		backLabel="Back to Activity"
		backStyle="link"
	>
		{#snippet actions()}
			{#if canRetry}
				<Button
					variant="outline"
					size="display-sm"
					icon={RotateCcw}
					loading={replanFailed.isPending}
					onclick={() => void handleRetry()}
				>
					Re-plan failed
				</Button>
			{/if}
			{#if canUndo}
				<Button
					variant="outline"
					size="display-sm"
					icon={Undo2}
					onclick={() => (undoConfirmOpen = true)}
				>
					Undo...
				</Button>
			{/if}
		{/snippet}
	</ListPageHeader>

	<div class="mx-auto max-w-4xl space-y-5 px-4 pt-2 sm:px-6 lg:px-8">
		<QueryBoundary query={opQuery} what="this run">
			{#snippet loading()}
				<div class="skeleton h-40 w-full rounded-box"></div>
			{/snippet}
			{#snippet children(loadedDetail)}
				<Receipt
					title={receiptTitle}
					subtitle={loadedDetail.profile_name}
					sections={receiptSections}
				/>

				<section class="space-y-2">
					<h2 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
						Albums ({totalAlbumCount}){#if totalAlbumCount > albumDiffs.length && albumDiffs.length > 0}
							<span class="ml-1 font-normal normal-case tabular-nums">
								(showing {albumDiffs.length} of {totalAlbumCount})
							</span>
						{/if}
					</h2>
					<Card variant="bordered" padding="none">
						{#if albumDiffs.length === 0}
							<p class="p-4 text-sm text-muted">No file changes recorded for this run.</p>
						{:else}
							<ul class="divide-y divide-line">
								{#each albumDiffs as diff (diff.key)}
									<li class="space-y-1 px-4 py-3 text-sm">
										<div class="flex items-center justify-between gap-2">
											<span class="font-medium text-base-content">{diff.title}</span>
											{#if diff.failedCount > 0}
												<StatusChip size="xs" tone="error">{diff.failedCount} failed</StatusChip>
											{:else if diff.skippedCount > 0}
												<StatusChip size="xs" tone="warning">
													{diff.skippedCount} skipped
												</StatusChip>
											{:else}
												<span class="text-xs tabular-nums text-muted">
													{diff.fileCount}
													{diff.fileCount === 1 ? 'file' : 'files'}
												</span>
											{/if}
										</div>
										{#if diff.sourceFolder || diff.destFolder}
											<p class="break-all font-mono text-xs text-muted">
												{diff.sourceFolder || 'Library'}
												{#if diff.destFolder && diff.destFolder !== diff.sourceFolder}
													<ArrowRight class="mx-1 inline size-3" aria-hidden="true" />
													<span class="text-base-content">{diff.destFolder}</span>
												{/if}
											</p>
										{/if}
									</li>
								{/each}
							</ul>
						{/if}
					</Card>
					{#if resultsQuery.hasNextPage}
						<div class="flex justify-center pt-1">
							<Button
								variant="outline"
								size="sm"
								loading={resultsQuery.isFetchingNextPage}
								onclick={() => void resultsQuery.fetchNextPage()}
							>
								Load more
							</Button>
						</div>
					{/if}
				</section>

				<details class="group rounded-box border border-line">
					<summary
						class="flex cursor-pointer list-none items-center justify-between px-4 py-2.5 text-xs font-medium text-muted"
					>
						<span>Technical details</span>
						<ChevronDown
							class="size-3.5 transition-transform group-open:rotate-180"
							aria-hidden="true"
						/>
					</summary>
					<div class="space-y-1 border-t border-line px-4 py-2.5 font-mono text-xs text-muted">
						<p>Run ID: {loadedDetail.job_id}</p>
						<p>Mode: {loadedDetail.mode}</p>
						<p>Origin: {loadedDetail.origin}</p>
						<p>State: {loadedDetail.state}</p>
					</div>
				</details>
			{/snippet}
		</QueryBoundary>
	</div>
</div>

<ConfirmDialog
	bind:open={undoConfirmOpen}
	title="Undo this run?"
	message="Moves files back to their previous paths and restores their earlier tags and artwork."
	confirmLabel="Undo changes"
	tone="warning"
	paper
	focusTitle
	pending={undoMutation.isPending}
	onconfirm={confirmDirectUndo}
/>

<MixedUndoSheet
	bind:open={mixedUndoOpen}
	blockedBundles={mixedBlocked}
	cleanBundles={mixedClean}
	pending={undoMutation.isPending}
	onconfirm={confirmMixedUndo}
/>

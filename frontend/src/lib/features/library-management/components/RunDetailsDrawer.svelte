<script module lang="ts">
	import type { LibraryManagementOperationHistoryItem } from '$lib/features/library-management/queries/types';
	import type { ScanRun } from '$lib/features/library-management/queries/LibraryOperationsTypes';

	export type ActivityDrawerTarget =
		| {
				kind: 'operation';
				item: LibraryManagementOperationHistoryItem;
				title: string;
				subtitle: string;
				canUndo: boolean;
				canRetry: boolean;
		  }
		| { kind: 'scan'; run: ScanRun; title: string; subtitle: string };
</script>

<script lang="ts">
	import { ArrowRight, ChevronDown, RotateCcw, Undo2, X } from 'lucide-svelte';

	import {
		getLibraryManagementOperationQuery,
		getLibraryManagementOperationResultsQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import {
		getLibraryRunFailuresQuery,
		getLibraryRunQuery
	} from '$lib/features/library-management/queries/LibraryOperationQueries.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Receipt, { type ReceiptSection } from '$lib/ui/Receipt.svelte';
	import SideDrawer from '$lib/ui/SideDrawer.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { managementPlanAlbum } from './LibraryManagementDisplay';

	interface Props {
		open: boolean;
		target: ActivityDrawerTarget | null;
		onclose: () => void;
		onundo?: (item: LibraryManagementOperationHistoryItem) => void;
		onretry?: (jobId: string) => void;
	}

	let { open = $bindable(false), target, onclose, onundo, onretry }: Props = $props();

	const opId = $derived(open && target?.kind === 'operation' ? target.item.operation.id : null);
	const scanId = $derived(open && target?.kind === 'scan' ? target.run.id : null);

	const opQuery = getLibraryManagementOperationQuery(
		() => authStore.user?.id,
		() => opId
	);
	const resultsQuery = getLibraryManagementOperationResultsQuery(
		() => authStore.user?.id,
		() => opId,
		() => 50,
		() => opQuery.data?.state ?? null
	);
	const scanQuery = getLibraryRunQuery(() => scanId);
	const scanFailuresQuery = getLibraryRunFailuresQuery(() => scanId);

	const resultItems = $derived(resultsQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const scanFailures = $derived(scanFailuresQuery.data?.pages.flatMap((page) => page.items) ?? []);

	function folderOf(path: string | null | undefined): string {
		if (!path) return '';
		const idx = path.lastIndexOf('/');
		return idx >= 0 ? path.slice(0, idx) : path;
	}

	interface AlbumDiffSummary {
		key: string;
		title: string;
		sourceFolder: string;
		destFolder: string;
		fileCount: number;
		failedCount: number;
		skippedCount: number;
	}

	const albumDiffs = $derived.by((): AlbumDiffSummary[] => {
		const groups: Record<string, AlbumDiffSummary> = Object.create(null);
		for (const item of resultItems) {
			const key = item.plan.local_album_id ?? `group-${item.plan.bundle_ordinal}`;
			const existing = groups[key];
			const sourceFolder = folderOf(item.plan.source_relative_path);
			const destFolder = folderOf(item.plan.destination_relative_path);
			if (existing) {
				existing.fileCount += 1;
				if (item.work_state === 'failed') existing.failedCount += 1;
				if (item.work_state === 'skipped') existing.skippedCount += 1;
			} else {
				groups[key] = {
					key,
					title: managementPlanAlbum(item.plan) || 'Album',
					sourceFolder,
					destFolder,
					fileCount: 1,
					failedCount: item.work_state === 'failed' ? 1 : 0,
					skippedCount: item.work_state === 'skipped' ? 1 : 0
				};
			}
		}
		return Object.values(groups);
	});

	const drawerBottom = $derived(
		playerStore.isPlayerVisible
			? 'calc(var(--ms-bottom-nav-offset, 0px) + var(--ms-player-height, 0px) + 0.5rem)'
			: 'calc(var(--ms-bottom-nav-offset, 0px) + 0.75rem)'
	);

	const receiptTitle = $derived.by(() => {
		if (!target) return 'ORGANIZE RECEIPT';
		if (target.kind === 'scan') return 'SCAN RECEIPT';
		const mode = opQuery.data?.mode ?? target.item.mode;
		if (mode === 'undo') return 'UNDO RECEIPT';
		if (mode === 'baseline_restore') return 'RESTORE RECEIPT';
		if (mode === 'tag_edit') return 'TAG EDIT RECEIPT';
		return 'ORGANIZE RECEIPT';
	});

	const totalAlbumCount = $derived.by(() => {
		if (!target || target.kind !== 'operation') return 0;
		const reported = opQuery.data?.summary?.bundle_count ?? target.item.bundle_count ?? 0;
		return Math.max(reported, albumDiffs.length);
	});

	const receiptSections = $derived.by((): ReceiptSection[] => {
		if (!target) return [];
		if (target.kind === 'operation') {
			const detail = opQuery.data;
			const succeeded = detail?.succeeded_count ?? target.item.operation.succeeded_count;
			const skipped = detail?.skipped_count ?? target.item.operation.skipped_count;
			const failed = detail?.failed_count ?? target.item.operation.failed_count;
			return [
				{
					head: 'SUMMARY',
					rows: [
						{ label: 'Updated', values: [String(succeeded)] },
						{ label: 'Skipped', values: [String(skipped)] },
						{ label: 'Failed', values: [String(failed)] },
						{ label: 'Profile', values: [target.item.profile_name] }
					]
				}
			];
		}
		const run = scanQuery.data?.run ?? target.run;
		return [
			{
				head: 'SCAN SUMMARY',
				rows: [
					{ label: 'Added', values: [String(run.counters.new_count)] },
					{ label: 'Updated', values: [String(run.counters.changed_count)] },
					{ label: 'Missing', values: [String(run.counters.missing_count)] },
					{ label: 'Failed', values: [String(run.counters.errored_count)] }
				]
			}
		];
	});
</script>

<SideDrawer
	bind:open
	label={target?.title ?? 'Run details'}
	closeLabel="Close details"
	bottom={drawerBottom}
	{onclose}
>
	<div class="flex h-full flex-col">
		<header class="flex items-start justify-between gap-3 border-b border-base-content/10 p-4">
			<div class="min-w-0">
				<h2 class="truncate font-display text-lg uppercase text-title">
					{target?.title ?? 'Run details'}
				</h2>
				{#if target?.subtitle}
					<p class="truncate text-xs text-muted">{target.subtitle}</p>
				{/if}
			</div>
			<div class="flex shrink-0 items-center gap-1.5">
				{#if target?.kind === 'operation' && target.canUndo && onundo}
					<Button variant="outline" size="xs" icon={Undo2} onclick={() => onundo(target.item)}>
						Undo...
					</Button>
				{/if}
				{#if target?.kind === 'operation' && target.canRetry && onretry}
					<Button
						variant="outline"
						size="xs"
						icon={RotateCcw}
						onclick={() => onretry(target.item.operation.id)}
					>
						Retry
					</Button>
				{/if}
				<IconButton icon={X} label="Close details" size="sm" onclick={onclose} />
			</div>
		</header>

		<div class="flex-1 space-y-4 overflow-y-auto p-4 text-sm">
			{#if target}
				<Receipt title={receiptTitle} subtitle={target.subtitle} sections={receiptSections} />

				{#if target.kind === 'operation'}
					<section class="space-y-2">
						<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
							Albums ({totalAlbumCount}){#if totalAlbumCount > albumDiffs.length && albumDiffs.length > 0}
								<span class="ml-1 font-normal normal-case">
									(showing first {albumDiffs.length})
								</span>
							{/if}
						</h3>
						{#if resultsQuery.isPending}
							<div class="skeleton h-24 w-full rounded-box"></div>
						{:else if albumDiffs.length === 0}
							<p class="text-xs text-muted">No file changes recorded for this run.</p>
						{:else}
							<Card variant="bordered" padding="none">
								<ul class="divide-y divide-base-content/10">
									{#each albumDiffs as diff (diff.key)}
										<li class="space-y-1 px-3 py-2.5">
											<div class="flex items-center justify-between gap-2">
												<span class="truncate font-medium text-title">{diff.title}</span>
												<div class="flex shrink-0 items-center gap-1">
													{#if diff.failedCount > 0}
														<StatusChip size="xs" tone="error">
															{diff.failedCount} failed
														</StatusChip>
													{:else if diff.skippedCount > 0}
														<StatusChip size="xs" tone="warning">
															{diff.skippedCount} skipped
														</StatusChip>
													{:else}
														<span class="text-xs text-muted">
															{diff.fileCount}
															{diff.fileCount === 1 ? 'file' : 'files'}
														</span>
													{/if}
												</div>
											</div>
											{#if diff.sourceFolder || diff.destFolder}
												<p class="break-all font-mono text-xs text-muted">
													{diff.sourceFolder || 'Library'}
													{#if diff.destFolder && diff.destFolder !== diff.sourceFolder}
														<ArrowRight class="mx-1 inline size-3" aria-hidden="true" />
														<span class="text-title">{diff.destFolder}</span>
													{/if}
												</p>
											{/if}
										</li>
									{/each}
								</ul>
							</Card>
						{/if}
					</section>
				{:else if scanFailures.length > 0}
					<section class="space-y-2">
						<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
							Issues ({scanFailures.length})
						</h3>
						<Card variant="bordered" padding="none">
							<ul class="divide-y divide-base-content/10">
								{#each scanFailures as failure, index (`${failure.root_id}:${failure.relative_path}:${index}`)}
									<li class="space-y-0.5 px-3 py-2 text-xs">
										<p class="break-all font-mono text-title">{failure.relative_path}</p>
										<p class="text-muted">{failure.message}</p>
									</li>
								{/each}
							</ul>
						</Card>
					</section>
				{/if}

				<details class="group rounded-box border border-base-content/10">
					<summary
						class="flex cursor-pointer list-none items-center justify-between px-3 py-2 text-xs font-medium text-muted"
					>
						<span>Technical details</span>
						<ChevronDown
							class="size-3.5 transition-transform group-open:rotate-180"
							aria-hidden="true"
						/>
					</summary>
					<div
						class="space-y-1 border-t border-base-content/10 px-3 py-2 font-mono text-xs text-muted"
					>
						{#if target.kind === 'operation'}
							<p>Run ID: {target.item.operation.id}</p>
							<p>Mode: {target.item.mode}</p>
							<p>Origin: {target.item.origin}</p>
							<p>State: {target.item.operation.state}</p>
						{:else}
							<p>Scan ID: {target.run.id}</p>
							<p>Kind: {target.run.kind}</p>
							<p>State: {target.run.state}</p>
						{/if}
					</div>
				</details>
			{/if}
		</div>
	</div>
</SideDrawer>

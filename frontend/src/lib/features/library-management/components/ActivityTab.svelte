<script lang="ts">
	import { goto } from '$app/navigation';
	import {
		Check,
		ChevronDown,
		ChevronUp,
		History,
		RotateCcw,
		ScanSearch,
		Trash2,
		TriangleAlert,
		Undo2,
		X
	} from 'lucide-svelte';

	import {
		createReplanFailedManagementJobMutation,
		createUndoLibraryManagementOperationMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import { rememberLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
	import { getLibraryManagementOperationsQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import { getLibraryRunHistoryQuery } from '$lib/features/library-management/queries/LibraryOperationQueries.svelte';
	import type { ScanRun } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import type {
		LibraryManagementOperationHistoryItem,
		LibraryManagementUndoBlockedBundle,
		LibraryManagementUndoCleanBundle
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';
	import { shortDate } from './LibraryManagementDisplay';
	import MixedUndoSheet from './MixedUndoSheet.svelte';
	import RestoreOriginalsSheet from './RestoreOriginalsSheet.svelte';
	import RunDetailsDrawer, { type ActivityDrawerTarget } from './RunDetailsDrawer.svelte';

	interface Props {
		onopenpreview?: (jobId: string) => void;
	}

	let { onopenpreview }: Props = $props();

	type FilterKind = 'all' | 'organized' | 'scans';
	let filter = $state<FilterKind>('all');
	let drawerOpen = $state(false);
	let drawerTarget = $state<ActivityDrawerTarget | null>(null);
	let restoreOpen = $state(false);
	let expandedGroups = $state<Record<string, boolean>>({});

	let undoConfirmOpen = $state(false);
	let undoTarget = $state<LibraryManagementOperationHistoryItem | null>(null);

	let mixedUndoOpen = $state(false);
	let mixedUndoTarget = $state<LibraryManagementOperationHistoryItem | null>(null);
	let mixedBlocked = $state<LibraryManagementUndoBlockedBundle[]>([]);
	let mixedClean = $state<LibraryManagementUndoCleanBundle[]>([]);

	const opsQuery = getLibraryManagementOperationsQuery(
		() => authStore.user?.id,
		() => ({ limit: 40 })
	);
	const scansQuery = getLibraryRunHistoryQuery(() => authStore.isAdmin);
	const undoMutation = createUndoLibraryManagementOperationMutation();
	const replanFailed = createReplanFailedManagementJobMutation();

	const operations = $derived(opsQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const scans = $derived(scansQuery.data?.pages.flatMap((page) => page.items) ?? []);

	function formatRelativeTime(epochSeconds: number | null | undefined): string {
		if (!epochSeconds) return '';
		const diffSec = Math.max(0, Math.round(Date.now() / 1000 - epochSeconds));
		if (diffSec < 60) return 'Just now';
		if (diffSec < 3600) {
			const mins = Math.floor(diffSec / 60);
			return `${mins} ${mins === 1 ? 'min' : 'mins'} ago`;
		}
		if (diffSec < 86400) {
			const hours = Math.floor(diffSec / 3600);
			return `${hours} ${hours === 1 ? 'hour' : 'hours'} ago`;
		}
		if (diffSec < 172800) return 'Yesterday';
		return new Date(epochSeconds * 1000).toLocaleDateString(undefined, {
			day: 'numeric',
			month: 'short'
		});
	}

	function formatShortDate(epochSeconds: number | null | undefined): string {
		if (!epochSeconds) return '';
		return shortDate(epochSeconds * 1000);
	}

	/** A grouped row's day: "Today", "Yesterday", then "2 Dec". */
	function dayLabel(epochSeconds: number): string {
		const day = new Date(epochSeconds * 1000);
		const now = new Date();
		const startOf = (date: Date) =>
			new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
		const daysAgo = Math.round((startOf(now) - startOf(day)) / 86_400_000);
		if (daysAgo === 0) return 'Today';
		if (daysAgo === 1) return 'Yesterday';
		return formatShortDate(epochSeconds);
	}

	function calendarDayKey(epochSeconds: number): string {
		const d = new Date(epochSeconds * 1000);
		return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
	}

	function isAutomatic(item: LibraryManagementOperationHistoryItem): boolean {
		return item.origin !== 'manual' || item.mode === 'automatic_apply';
	}

	function isUndoable(item: LibraryManagementOperationHistoryItem): boolean {
		if (item.mode !== 'apply' && item.mode !== 'automatic_apply') return false;
		if (item.phase !== 'complete') return false;
		if (item.operation.succeeded_count <= 0) return false;
		if (!['succeeded', 'failed', 'stopped'].includes(item.operation.state)) return false;
		if (item.undo_available_count <= 0) return false;
		if (item.undo_expires_at && item.undo_expires_at * 1000 <= Date.now()) return false;
		return true;
	}

	function isUndoExpired(item: LibraryManagementOperationHistoryItem): boolean {
		if (item.mode !== 'apply' && item.mode !== 'automatic_apply') return false;
		if (item.operation.succeeded_count <= 0) return false;
		return Boolean(item.undo_expires_at && item.undo_expires_at * 1000 <= Date.now());
	}

	function operationTitle(item: LibraryManagementOperationHistoryItem): string {
		const succeeded = item.operation.succeeded_count;
		const failed = item.operation.failed_count;
		const albums = item.bundle_count;
		const countLabel =
			albums > 0
				? `${albums} ${albums === 1 ? 'album' : 'albums'}`
				: `${succeeded} ${succeeded === 1 ? 'file' : 'files'}`;
		if (item.mode === 'undo') {
			return `Undid changes (${countLabel})`;
		}
		if (item.mode === 'baseline_restore') {
			return `Restored originals (${countLabel})`;
		}
		if (item.mode === 'tag_edit') {
			return `Edited tags (${succeeded} ${succeeded === 1 ? 'file' : 'files'})`;
		}
		if (item.operation.state === 'failed' && succeeded === 0) {
			return `Organize stopped (${failed} failed)`;
		}
		return `Organized ${countLabel}`;
	}

	function operationSubtitle(item: LibraryManagementOperationHistoryItem): string {
		const parts: string[] = [];
		if (item.bundle_count > 0 && item.operation.succeeded_count > 0) {
			parts.push(
				`${item.operation.succeeded_count} ${item.operation.succeeded_count === 1 ? 'file' : 'files'}`
			);
		}
		if (item.operation.skipped_count > 0) {
			parts.push(`${item.operation.skipped_count} skipped`);
		}
		if (item.operation.failed_count > 0) {
			parts.push(`${item.operation.failed_count} failed`);
		}
		if (item.mode === 'undo') {
			parts.push('Restored earlier paths and tags');
		} else if (isUndoExpired(item) && item.undo_expires_at) {
			parts.push(`Undo ended ${formatShortDate(item.undo_expires_at)}`);
		} else if (isUndoable(item) && item.undo_expires_at) {
			parts.push(`Undo available until ${formatShortDate(item.undo_expires_at)}`);
		}
		if (!parts.length) {
			parts.push(item.profile_name);
		}
		return parts.join(' · ');
	}

	function scanTitle(run: ScanRun): string {
		if (run.kind === 'rescan_files') return 'Full library scan';
		if (run.kind === 'policy_reconcile') return 'Updated library folders';
		return 'Scanned library';
	}

	/** A finished scan that found nothing new, changed or missing. */
	function isQuietScan(run: ScanRun): boolean {
		return (
			run.state === 'completed' &&
			run.counters.new_count === 0 &&
			run.counters.changed_count === 0 &&
			run.counters.missing_count === 0 &&
			run.counters.errored_count === 0
		);
	}

	function scanSubtitle(run: ScanRun): string {
		const parts = [
			`Added ${run.counters.new_count}`,
			`Updated ${run.counters.changed_count}`,
			`${run.counters.missing_count} missing`
		];
		if (run.counters.errored_count > 0) parts.push(`${run.counters.errored_count} failed`);
		return parts.join(' · ');
	}

	type FeedRow =
		| {
				id: string;
				kind: 'organized';
				timestamp: number;
				grouped: false;
				item: LibraryManagementOperationHistoryItem;
		  }
		| {
				id: string;
				kind: 'organized';
				timestamp: number;
				grouped: true;
				dayLabel: string;
				items: LibraryManagementOperationHistoryItem[];
		  }
		| {
				id: string;
				kind: 'scans';
				timestamp: number;
				run: ScanRun;
		  }
		| {
				id: string;
				kind: 'quiet_scans';
				timestamp: number;
				dayLabel: string;
				runs: ScanRun[];
		  };

	const feedRows = $derived.by((): FeedRow[] => {
		const rows: FeedRow[] = [];
		const autoByDay: Record<string, LibraryManagementOperationHistoryItem[]> = Object.create(null);

		if (filter === 'all' || filter === 'organized') {
			for (const op of operations) {
				if (op.mode === 'preview') continue;
				const ts = op.operation.updated_at || op.operation.created_at;
				if (isAutomatic(op) && op.operation.state === 'succeeded' && op.mode !== 'undo') {
					const key = calendarDayKey(ts);
					autoByDay[key] = [...(autoByDay[key] ?? []), op];
				} else {
					rows.push({
						id: `op-${op.operation.id}`,
						kind: 'organized',
						timestamp: ts,
						grouped: false,
						item: op
					});
				}
			}
			for (const [dayKey, items] of Object.entries(autoByDay)) {
				const sorted = [...items].sort(
					(a, b) =>
						(b.operation.updated_at || b.operation.created_at) -
						(a.operation.updated_at || a.operation.created_at)
				);
				if (sorted.length === 1) {
					const only = sorted[0];
					rows.push({
						id: `op-${only.operation.id}`,
						kind: 'organized',
						timestamp: only.operation.updated_at || only.operation.created_at,
						grouped: false,
						item: only
					});
				} else {
					const latestTs = sorted[0].operation.updated_at || sorted[0].operation.created_at;
					rows.push({
						id: `auto-${dayKey}`,
						kind: 'organized',
						timestamp: latestTs,
						grouped: true,
						dayLabel: dayLabel(latestTs),
						items: sorted
					});
				}
			}
		}

		if (filter === 'all' || filter === 'scans') {
			// Scans that changed nothing fold into one row a day.
			const quietByDay: Record<string, ScanRun[]> = Object.create(null);
			for (const run of scans) {
				const ts = run.terminal_at ?? run.started_at ?? run.queued_at;
				if (isQuietScan(run)) {
					const key = calendarDayKey(ts);
					quietByDay[key] = [...(quietByDay[key] ?? []), run];
				} else {
					rows.push({ id: `scan-${run.id}`, kind: 'scans', timestamp: ts, run });
				}
			}
			for (const [dayKey, runs] of Object.entries(quietByDay)) {
				const sorted = runs
					.map((run) => ({ run, ts: run.terminal_at ?? run.started_at ?? run.queued_at }))
					.sort((a, b) => b.ts - a.ts);
				if (sorted.length === 1) {
					rows.push({
						id: `scan-${sorted[0].run.id}`,
						kind: 'scans',
						timestamp: sorted[0].ts,
						run: sorted[0].run
					});
				} else {
					rows.push({
						id: `quiet-${dayKey}`,
						kind: 'quiet_scans',
						timestamp: sorted[0].ts,
						dayLabel: dayLabel(sorted[0].ts),
						runs: sorted.map((entry) => entry.run)
					});
				}
			}
		}

		rows.sort((a, b) => b.timestamp - a.timestamp);
		return rows;
	});

	function openOperationDetails(item: LibraryManagementOperationHistoryItem): void {
		const originLabel = isAutomatic(item) ? 'Automatic' : 'Manual';
		const timeLabel = formatRelativeTime(item.operation.updated_at || item.operation.created_at);
		drawerTarget = {
			kind: 'operation',
			item,
			title: operationTitle(item),
			subtitle: `${originLabel} · ${timeLabel}`,
			canUndo: isUndoable(item),
			canRetry: item.operation.failed_count > 0
		};
		drawerOpen = true;
	}

	function openScanDetails(run: ScanRun): void {
		const timeLabel = formatRelativeTime(run.terminal_at ?? run.started_at ?? run.queued_at);
		drawerTarget = {
			kind: 'scan',
			run,
			title: scanTitle(run),
			subtitle: timeLabel
		};
		drawerOpen = true;
	}

	function requestUndo(item: LibraryManagementOperationHistoryItem): void {
		undoTarget = item;
		undoConfirmOpen = true;
	}

	async function confirmDirectUndo(): Promise<void> {
		if (!undoTarget) return;
		const target = undoTarget;
		try {
			const result = await undoMutation.mutateAsync({
				jobId: target.operation.id,
				request: {
					expected_operation_row_revision: target.operation.row_revision,
					idempotency_key: createUuid(),
					mode: 'direct'
				}
			});
			if (result.status === 'needs_review') {
				mixedUndoTarget = target;
				mixedBlocked = result.blocked_bundles;
				mixedClean = result.clean_bundles;
				mixedUndoOpen = true;
			} else if (result.status === 'preview') {
				rememberLibraryManagementPreviewToken(result.job_id, result.preview_token);
				if (onopenpreview) {
					onopenpreview(result.job_id);
				} else {
					await goto(
						withBasePath(`/library/management/previews/${encodeURIComponent(result.job_id)}`)
					);
				}
			}
		} catch {
			// Mutation onError reports feedback.
		}
	}

	async function confirmMixedUndo(cleanOrdinals: number[]): Promise<void> {
		if (!mixedUndoTarget || !cleanOrdinals.length) return;
		try {
			await undoMutation.mutateAsync({
				jobId: mixedUndoTarget.operation.id,
				request: {
					expected_operation_row_revision: mixedUndoTarget.operation.row_revision,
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

	async function retryFailedJob(jobId: string): Promise<void> {
		try {
			const created = await replanFailed.mutateAsync({
				jobId,
				request: { idempotency_key: createUuid() }
			});
			rememberLibraryManagementPreviewToken(created.job_id, created.preview_token);
			drawerOpen = false;
			if (onopenpreview) {
				onopenpreview(created.job_id);
			} else {
				await goto(
					withBasePath(`/library/management/previews/${encodeURIComponent(created.job_id)}`)
				);
			}
		} catch {
			// Mutation onError reports feedback.
		}
	}

	function outcomeTone(
		item: LibraryManagementOperationHistoryItem
	): 'success' | 'warning' | 'error' | 'muted' {
		if (item.mode === 'undo') return 'muted';
		if (item.operation.state === 'failed') return 'error';
		if (item.operation.failed_count > 0 || item.operation.skipped_count > 0) return 'warning';
		return 'success';
	}

	const feedQuery = $derived.by(() => {
		const needsOps = filter !== 'scans';
		const needsScans = filter !== 'organized';
		const hasData =
			(needsOps && opsQuery.data !== undefined) || (needsScans && scansQuery.data !== undefined);
		const isPending =
			(needsOps ? opsQuery.isPending : true) && (needsScans ? scansQuery.isPending : true);
		const isError =
			!hasData && ((needsOps && opsQuery.isError) || (needsScans && scansQuery.isError));
		const error = (needsOps && opsQuery.error) || (needsScans && scansQuery.error) || null;
		return {
			data: hasData ? feedRows : undefined,
			isPending,
			isError,
			error,
			refetch: () => Promise.all([opsQuery.refetch(), scansQuery.refetch()])
		};
	});
</script>

{#snippet rowIcon(tone: 'success' | 'warning' | 'error' | 'muted', oneLine = false)}
	<span
		class="{oneLine
			? ''
			: 'mt-0.5'} grid size-6 shrink-0 place-items-center rounded-full border {tone === 'error'
			? 'border-error/40 bg-error/10 text-error'
			: tone === 'warning'
				? 'border-warning/40 bg-warning/10 text-warning'
				: tone === 'muted'
					? 'border-line bg-base-200 text-muted'
					: 'border-success/40 bg-success/10 text-success'}"
		aria-hidden="true"
	>
		{#if tone === 'error'}
			<X class="size-3.5" />
		{:else if tone === 'warning'}
			<TriangleAlert class="size-3.5" />
		{:else if tone === 'muted'}
			<Undo2 class="size-3.5" />
		{:else}
			<Check class="size-3.5" />
		{/if}
	</span>
{/snippet}

{#snippet groupToggle(id: string, isExpanded: boolean, what: string)}
	<Button
		variant="caps-link"
		size="xs"
		icon={isExpanded ? ChevronUp : ChevronDown}
		iconPosition="end"
		class="max-sm:min-h-11"
		aria-expanded={isExpanded}
		aria-controls="{id}-list"
		aria-label="{isExpanded ? 'Hide' : 'Show'} {what}"
		onclick={() => (expandedGroups = { ...expandedGroups, [id]: !isExpanded })}
	>
		{isExpanded ? 'Hide' : 'Show'}
	</Button>
{/snippet}

<div class="space-y-4">
	<div
		class="dn-toolbar flex flex-wrap items-center justify-between gap-3"
		role="toolbar"
		aria-label="Activity filters and recovery"
	>
		<SegmentedChoice
			label="Filter activity by type"
			options={[
				{ value: 'all', label: 'All' },
				{ value: 'organized', label: 'Organized' },
				{ value: 'scans', label: 'Scans' }
			]}
			size="sm"
			bind:value={filter}
		/>
		<div class="flex flex-wrap items-center gap-2">
			<Button variant="outline" size="sm" icon={Trash2} href={withBasePath('/library/recycle-bin')}>
				Recycle Bin
			</Button>
			<Button variant="ghost" size="sm" icon={Undo2} onclick={() => (restoreOpen = true)}>
				Restore originals
			</Button>
		</div>
	</div>

	<QueryBoundary query={feedQuery} what="library activity" isEmpty={(rows) => rows.length === 0}>
		{#snippet loading()}
			<Card variant="bordered" padding="none">
				<div class="space-y-2 p-4">
					<div class="skeleton h-14 w-full rounded-box"></div>
					<div class="skeleton h-14 w-full rounded-box"></div>
					<div class="skeleton h-14 w-full rounded-box"></div>
				</div>
			</Card>
		{/snippet}
		{#snippet empty()}
			{#if filter === 'organized'}
				<EmptyState
					icon={History}
					title="Nothing organized yet"
					description="Organize runs, automatic ones included, show up here with their Undo."
				/>
			{:else if filter === 'scans'}
				<EmptyState
					icon={ScanSearch}
					title="No scans yet"
					description="Scan library reads your folders. Each scan shows up here."
				/>
			{:else}
				<EmptyState
					icon={History}
					title="No activity yet"
					description="Scans and organize runs show up here."
				/>
			{/if}
		{/snippet}
		{#snippet children(rows)}
			<Card variant="bordered" padding="none">
				<ul class="divide-y divide-line" aria-label="Activity history">
					{#each rows as row (row.id)}
						{#if row.kind === 'scans'}
							{@const scanFailed = row.run.state === 'failed' || row.run.counters.errored_count > 0}
							<li class="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
								<div class="flex min-w-0 flex-1 items-start gap-3">
									{@render rowIcon(scanFailed ? 'warning' : 'success')}
									<div class="min-w-0 flex-1">
										<div class="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
											<span class="font-medium text-base-content">{scanTitle(row.run)}</span>
											<span class="text-xs text-muted">
												{formatRelativeTime(row.timestamp)}
											</span>
										</div>
										<p class="mt-0.5 text-xs text-muted">{scanSubtitle(row.run)}</p>
									</div>
								</div>
								<div class="flex shrink-0 items-center gap-1.5">
									<Button variant="ghost" size="sm" onclick={() => openScanDetails(row.run)}>
										Details
									</Button>
								</div>
							</li>
						{:else if row.kind === 'quiet_scans'}
							{@const isExpanded = Boolean(expandedGroups[row.id])}
							<li class="px-4 py-3">
								<div class="flex min-w-0 items-center gap-3">
									{@render rowIcon('success', true)}
									<div class="min-w-0 flex-1">
										<div class="flex flex-wrap items-center gap-x-2 gap-y-0.5">
											<span class="font-medium text-base-content">
												{row.runs.length} scans, no changes
											</span>
											<span class="text-xs text-muted">{row.dayLabel}</span>
											{@render groupToggle(
												row.id,
												isExpanded,
												`${row.runs.length} scans from ${row.dayLabel}`
											)}
										</div>
									</div>
								</div>
								{#if isExpanded}
									<ul
										id="{row.id}-list"
										class="mt-2.5 ml-9 divide-y divide-line rounded-box border border-line bg-base-200/35"
										aria-label="{row.runs.length} scans from {row.dayLabel}"
									>
										{#each row.runs as run (run.id)}
											<li
												class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-xs"
											>
												<span>
													{scanTitle(run)} ·
													<span class="text-muted">
														{formatRelativeTime(run.terminal_at ?? run.started_at ?? run.queued_at)}
													</span>
												</span>
												<Button
													variant="ghost"
													size="xs"
													class="max-sm:min-h-11"
													onclick={() => openScanDetails(run)}
												>
													Details
												</Button>
											</li>
										{/each}
									</ul>
								{/if}
							</li>
						{:else if row.grouped}
							{@const isExpanded = Boolean(expandedGroups[row.id])}
							{@const totalAlbums = row.items.reduce((sum, entry) => sum + entry.bundle_count, 0)}
							{@const totalFiles = row.items.reduce(
								(sum, entry) => sum + entry.operation.succeeded_count,
								0
							)}
							<li class="px-4 py-3">
								<div class="flex flex-wrap items-center justify-between gap-3">
									<div class="flex min-w-0 flex-1 items-start gap-3">
										{@render rowIcon('success')}
										<div class="min-w-0 flex-1">
											<div class="flex flex-wrap items-center gap-x-2 gap-y-0.5">
												<span class="font-medium text-base-content">
													{#if totalAlbums > 0}
														Auto-organized {totalAlbums}
														{totalAlbums === 1 ? 'album' : 'albums'}
													{:else}
														Auto-organized {row.items.length} runs
													{/if}
												</span>
												<span class="text-xs text-muted">{row.dayLabel}</span>
												{@render groupToggle(
													row.id,
													isExpanded,
													`${row.items.length} runs from ${row.dayLabel}`
												)}
											</div>
											<p class="mt-0.5 text-xs text-muted">
												{row.items.length} runs · {totalFiles}
												{totalFiles === 1 ? 'file' : 'files'} updated automatically
											</p>
										</div>
									</div>
									<div class="flex shrink-0 items-center gap-1.5">
										<Button
											variant="ghost"
											size="sm"
											onclick={() => openOperationDetails(row.items[0])}
										>
											Latest run
										</Button>
									</div>
								</div>
								{#if isExpanded}
									<ul
										id="{row.id}-list"
										class="mt-2.5 ml-9 divide-y divide-line rounded-box border border-line bg-base-200/35"
										aria-label="{row.items.length} runs from {row.dayLabel}"
									>
										{#each row.items as entry (entry.operation.id)}
											<li
												class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-xs"
											>
												<span>
													<strong>{entry.profile_name}</strong> ·
													{#if entry.bundle_count > 0}
														{entry.bundle_count}
														{entry.bundle_count === 1 ? 'album' : 'albums'}
													{:else}
														{entry.operation.succeeded_count}
														{entry.operation.succeeded_count === 1 ? 'file' : 'files'}
													{/if}
												</span>
												<div class="flex items-center gap-2">
													<span class="text-muted">
														{formatRelativeTime(
															entry.operation.updated_at || entry.operation.created_at
														)}
													</span>
													<Button
														variant="ghost"
														size="xs"
														class="max-sm:min-h-11"
														onclick={() => openOperationDetails(entry)}
													>
														Details
													</Button>
													{#if isUndoable(entry)}
														<Button
															variant="outline"
															size="xs"
															class="max-sm:min-h-11"
															onclick={() => requestUndo(entry)}
														>
															Undo...
														</Button>
													{/if}
												</div>
											</li>
										{/each}
									</ul>
								{/if}
							</li>
						{:else}
							<li class="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
								<div class="flex min-w-0 flex-1 items-start gap-3">
									{@render rowIcon(outcomeTone(row.item))}
									<div class="min-w-0 flex-1">
										<div class="flex flex-wrap items-center gap-x-2 gap-y-0.5">
											<span class="font-medium text-base-content">{operationTitle(row.item)}</span>
											{#if row.item.mode === 'undo'}
												<StatusChip size="xs">Undone</StatusChip>
											{/if}
											<span class="text-xs text-muted">
												{isAutomatic(row.item) ? 'Automatic' : 'Manual'} · {formatRelativeTime(
													row.timestamp
												)}
											</span>
										</div>
										<p class="mt-0.5 text-xs text-muted">{operationSubtitle(row.item)}</p>
									</div>
								</div>
								<div class="flex shrink-0 items-center gap-1.5">
									<Button variant="ghost" size="sm" onclick={() => openOperationDetails(row.item)}>
										Details
									</Button>
									{#if row.item.operation.failed_count > 0}
										<Button
											variant="outline"
											size="sm"
											icon={RotateCcw}
											loading={replanFailed.isPending}
											onclick={() => void retryFailedJob(row.item.operation.id)}
										>
											Retry
										</Button>
									{/if}
									{#if isUndoable(row.item)}
										<Button variant="outline" size="sm" onclick={() => requestUndo(row.item)}>
											Undo...
										</Button>
									{/if}
								</div>
							</li>
						{/if}
					{/each}
				</ul>
			</Card>
		{/snippet}
	</QueryBoundary>

	{#if (filter !== 'scans' && opsQuery.hasNextPage) || (filter !== 'organized' && scansQuery.hasNextPage)}
		<div class="flex justify-center gap-2">
			{#if filter !== 'scans' && opsQuery.hasNextPage}
				<Button
					variant="ghost"
					size="sm"
					loading={opsQuery.isFetchingNextPage}
					onclick={() => opsQuery.fetchNextPage()}
				>
					Load older organize runs
				</Button>
			{/if}
			{#if filter !== 'organized' && scansQuery.hasNextPage}
				<Button
					variant="ghost"
					size="sm"
					loading={scansQuery.isFetchingNextPage}
					onclick={() => scansQuery.fetchNextPage()}
				>
					Load older scans
				</Button>
			{/if}
		</div>
	{/if}
</div>

<RunDetailsDrawer
	bind:open={drawerOpen}
	target={drawerTarget}
	onclose={() => (drawerOpen = false)}
	onundo={(item) => {
		drawerOpen = false;
		requestUndo(item);
	}}
	onretry={(jobId) => void retryFailedJob(jobId)}
/>

<ConfirmDialog
	bind:open={undoConfirmOpen}
	title="Undo this run?"
	message={undoTarget
		? `Undoes "${operationTitle(undoTarget)}". Moves files back to their previous paths and restores their earlier tags and artwork. Any album edited in another app since this run will be left as-is.`
		: 'Moves files back to their previous paths and restores their earlier tags and artwork. Any album edited in another app since this run will be left as-is.'}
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

<RestoreOriginalsSheet bind:open={restoreOpen} onpreviewcreated={onopenpreview} />

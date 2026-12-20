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
	import { ArrowRight, ChevronDown, CircleAlert, RotateCcw, Undo2, X } from 'lucide-svelte';

	import type { LibraryManagementResultItem } from '$lib/features/library-management/queries/types';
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
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import Receipt, { type ReceiptSection } from '$lib/ui/Receipt.svelte';
	import SideDrawer from '$lib/ui/SideDrawer.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { albumHref } from '$lib/utils/entityRoutes';
	import { describeServiceError } from '$lib/utils/serviceError';
	import { managementPlanAlbum, managementReasonLabel } from './LibraryManagementDisplay';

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
	const failedCount = $derived.by(() => {
		if (!target || target.kind !== 'operation') return 0;
		return opQuery.data?.failed_count ?? target.item.operation.failed_count;
	});
	const resultsQuery = getLibraryManagementOperationResultsQuery(
		() => authStore.user?.id,
		() => opId,
		() => 50,
		() => opQuery.data?.state ?? null
	);
	const failedQuery = getLibraryManagementOperationResultsQuery(
		() => authStore.user?.id,
		() => (failedCount > 0 ? opId : null),
		() => 200,
		() => opQuery.data?.state ?? null,
		() => undefined,
		() => failedCount > 0
	);
	const scanQuery = getLibraryRunQuery(() => scanId);
	const scanFailuresQuery = getLibraryRunFailuresQuery(() => scanId);

	const resultItems = $derived(resultsQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const failedItems = $derived(failedQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const scanFailures = $derived(scanFailuresQuery.data?.pages.flatMap((page) => page.items) ?? []);

	function folderOf(path: string | null | undefined): string {
		if (!path) return '';
		const idx = path.lastIndexOf('/');
		return idx >= 0 ? path.slice(0, idx) : path;
	}

	interface AlbumFailureReason {
		message: string;
		action: string;
	}

	interface AlbumDiffSummary {
		key: string;
		albumId: string | null;
		title: string;
		sourceFolder: string;
		destFolder: string;
		fileCount: number;
		failedCount: number;
		skippedCount: number;
		reason: AlbumFailureReason | null;
	}

	function albumFailureReason(item: LibraryManagementResultItem): AlbumFailureReason | null {
		if (item.work_state !== 'failed') return null;
		const message = item.failure_reason?.message?.trim();
		if (message) {
			return { message, action: item.failure_reason?.action?.trim() ?? '' };
		}
		if (item.failure_code) {
			return { message: managementReasonLabel(item.failure_code), action: '' };
		}
		return null;
	}

	function groupAlbums(items: LibraryManagementResultItem[]): AlbumDiffSummary[] {
		const groups: Record<string, AlbumDiffSummary> = Object.create(null);
		for (const item of items) {
			const key = item.plan.local_album_id ?? `group-${item.plan.bundle_ordinal}`;
			const existing = groups[key];
			const reason = albumFailureReason(item);
			const sourceFolder = folderOf(item.plan.source_relative_path);
			const destFolder = folderOf(item.plan.destination_relative_path);
			if (existing) {
				existing.fileCount += 1;
				if (item.work_state === 'failed') existing.failedCount += 1;
				if (item.work_state === 'skipped') existing.skippedCount += 1;
				existing.reason ??= reason;
			} else {
				groups[key] = {
					key,
					albumId: item.plan.local_album_id ?? null,
					title: managementPlanAlbum(item.plan) || 'Album',
					sourceFolder,
					destFolder,
					fileCount: 1,
					failedCount: item.work_state === 'failed' ? 1 : 0,
					skippedCount: item.work_state === 'skipped' ? 1 : 0,
					reason
				};
			}
		}
		return Object.values(groups);
	}

	const failedAlbums = $derived(groupAlbums(failedItems));
	const allAlbums = $derived(groupAlbums(resultItems));
	const combinedAlbums = $derived.by(() => {
		const seen = new Set(failedAlbums.map((album) => album.key));
		return [...failedAlbums, ...allAlbums.filter((album) => !seen.has(album.key))];
	});
	const failedLoading = $derived(failedCount > 0 && failedQuery.isPending);
	const albumsView = $derived({
		data: resultsQuery.data === undefined || failedLoading ? undefined : combinedAlbums,
		isPending: resultsQuery.isPending || failedLoading,
		isError: resultsQuery.isError,
		error: resultsQuery.error,
		refetch: () => resultsQuery.refetch()
	});
	const failedError = $derived(
		failedQuery.isError && !resultsQuery.isError
			? describeServiceError(failedQuery.error, 'Failed albums')
			: null
	);

	async function showMore(): Promise<void> {
		if (failedQuery.hasNextPage) await failedQuery.fetchNextPage();
		if (resultsQuery.hasNextPage) await resultsQuery.fetchNextPage();
	}

	const drawerBottom = $derived(
		playerStore.isPlayerVisible
			? 'calc(var(--ms-bottom-nav-offset, 0px) + var(--ms-player-clearance, var(--ms-player-height, 0px)) + 0.5rem)'
			: 'calc(var(--ms-bottom-nav-offset, 0px) + 0.75rem)'
	);

	const receiptTitle = $derived.by(() => {
		if (!target) return 'SUMMARY';
		if (target.kind === 'scan') return 'SUMMARY';
		const mode = opQuery.data?.mode ?? target.item.mode;
		if (mode === 'undo') return 'UNDO SUMMARY';
		if (mode === 'baseline_restore') return 'RESTORE SUMMARY';
		if (mode === 'tag_edit') return 'TAG EDIT SUMMARY';
		return 'SUMMARY';
	});

	const totalAlbumCount = $derived.by(() => {
		if (!target || target.kind !== 'operation') return 0;
		const reported = opQuery.data?.summary?.bundle_count ?? target.item.bundle_count ?? 0;
		return Math.max(reported, combinedAlbums.length);
	});

	function formatStarted(epochSeconds: number): string {
		return new Date(epochSeconds * 1000).toLocaleString(undefined, {
			day: 'numeric',
			month: 'short',
			hour: '2-digit',
			minute: '2-digit'
		});
	}

	function formatDuration(seconds: number): string {
		const total = Math.round(seconds);
		if (total === 0) return '<1s';
		if (total < 60) return `${total}s`;
		const minutes = Math.floor(total / 60);
		if (minutes < 60) return `${minutes}m ${total % 60}s`;
		return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
	}

	const receiptSections = $derived.by((): ReceiptSection[] => {
		if (!target) return [];
		if (target.kind === 'operation') {
			const detail = opQuery.data;
			const succeeded = detail?.succeeded_count ?? target.item.operation.succeeded_count;
			const skipped = detail?.skipped_count ?? target.item.operation.skipped_count;
			const failed = detail?.failed_count ?? target.item.operation.failed_count;
			return [
				{
					head: 'RESULTS',
					rows: [
						{ label: 'Updated', values: [String(succeeded)] },
						{ label: 'Skipped', values: [String(skipped)] },
						{ label: 'Failed', values: [String(failed)] },
						{ label: 'Rule set', values: [target.item.profile_name] }
					]
				}
			];
		}
		const run = scanQuery.data?.run ?? target.run;
		const timeRows: ReceiptSection['rows'] = [];
		if (run.started_at) {
			timeRows.push({ label: 'Started', values: [formatStarted(run.started_at)] });
			if (run.terminal_at && run.terminal_at >= run.started_at) {
				timeRows.push({
					label: 'Took',
					values: [formatDuration(run.terminal_at - run.started_at)]
				});
			}
		}
		return [
			...(timeRows.length > 0 ? [{ head: 'TIME', rows: timeRows }] : []),
			{
				head: 'FILES',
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
		<header class="flex items-start justify-between gap-3 border-b border-line p-4">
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

		<div class="flex-1 space-y-3 overflow-y-auto p-4 text-sm">
			{#if target}
				<Receipt compact title={receiptTitle} sections={receiptSections} />

				{#if target.kind === 'operation'}
					<section class="space-y-2">
						<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
							Albums ({totalAlbumCount})
						</h3>
						{#if failedError}
							<Card variant="bordered" padding="sm" role="alert">
								<div class="flex flex-wrap items-start justify-between gap-2">
									<div class="min-w-0 space-y-0.5">
										<p class="flex items-center gap-2 text-sm font-medium text-error">
											<CircleAlert class="size-4 shrink-0" aria-hidden="true" />
											{failedError.title}
										</p>
										<p class="text-sm text-base-content">{failedError.message}</p>
										{#if failedError.ref}
											<p class="font-mono text-xs break-all text-muted">
												Ref {failedError.ref}
											</p>
										{/if}
									</div>
									<Button variant="outline" size="xs" onclick={() => void failedQuery.refetch()}>
										Retry
									</Button>
								</div>
							</Card>
						{/if}
						<QueryBoundary
							query={albumsView}
							what="this run's albums"
							isEmpty={(albums) => albums.length === 0}
						>
							{#snippet loading()}
								<div class="space-y-2">
									{#if failedLoading}
										<div class="skeleton h-20 w-full rounded-box"></div>
									{/if}
									<div class="skeleton h-24 w-full rounded-box"></div>
								</div>
							{/snippet}
							{#snippet empty()}
								<p class="text-xs text-muted">No file changes recorded for this run.</p>
							{/snippet}
							{#snippet children(albums)}
								<Card variant="bordered" padding="none">
									<ul class="divide-y divide-line">
										{#each albums as diff (diff.key)}
											<li class="space-y-1 px-3 py-2.5">
												<div class="flex items-center justify-between gap-2">
													{#if diff.albumId}
														<a
															class="truncate font-medium text-title hover:underline"
															href={albumHref(diff.albumId)}
														>
															{diff.title}
														</a>
													{:else}
														<span class="truncate font-medium text-base-content">{diff.title}</span>
													{/if}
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
												{#if diff.reason}
													<p class="text-sm text-base-content">{diff.reason.message}</p>
													{#if diff.reason.action}
														<p class="text-xs text-muted">{diff.reason.action}</p>
													{/if}
												{/if}
											</li>
										{/each}
									</ul>
								</Card>
							{/snippet}
						</QueryBoundary>
						{#if !albumsView.isPending && (failedQuery.hasNextPage || resultsQuery.hasNextPage)}
							<div class="flex justify-center">
								<Button
									variant="ghost"
									size="sm"
									loading={failedQuery.isFetchingNextPage || resultsQuery.isFetchingNextPage}
									onclick={() => void showMore()}
								>
									Show more
								</Button>
							</div>
						{/if}
					</section>
				{:else if scanFailures.length > 0}
					<section class="space-y-2">
						<h3 class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
							Issues ({scanFailures.length})
						</h3>
						<Card variant="bordered" padding="none">
							<ul class="divide-y divide-line">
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

				<details class="group rounded-box border border-line">
					<summary
						class="flex cursor-pointer list-none items-center justify-between px-3 py-2 text-xs font-medium text-muted"
					>
						<span>Technical details</span>
						<ChevronDown
							class="size-3.5 transition-transform group-open:rotate-180"
							aria-hidden="true"
						/>
					</summary>
					<div class="space-y-1 border-t border-line px-3 py-2 font-mono text-xs text-muted">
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

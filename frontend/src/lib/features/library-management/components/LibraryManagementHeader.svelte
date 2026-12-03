<script module lang="ts">
	export type ManagementTabId = 'organize' | 'rules' | 'activity';
</script>

<script lang="ts">
	import { goto } from '$app/navigation';
	import {
		ArchiveRestore,
		ChevronRight,
		FolderCog,
		History,
		RefreshCw,
		ScanSearch,
		SlidersHorizontal,
		TriangleAlert,
		Undo2,
		Users,
		Wrench
	} from 'lucide-svelte';

	import {
		createControlLibraryManagementOperationMutation,
		createResolveLibraryManagementImportBundleMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import {
		getLibraryManagementOperationQuery,
		getLibraryManagementOverviewQuery,
		getLibraryManagementRecoveryQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import {
		createControlLibraryRunMutation,
		createRequestLibraryRunMutation
	} from '$lib/features/library-management/queries/LibraryOperationMutations.svelte';
	import { getCurrentLibraryRunsQuery } from '$lib/features/library-management/queries/LibraryOperationQueries.svelte';
	import { getLibraryActivityQuery } from '$lib/features/library-management/queries/LibraryActivityQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import PageTabs, { type PageTab } from '$lib/ui/PageTabs.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import LibraryManagementPurgeDialog from './LibraryManagementPurgeDialog.svelte';
	import LibraryRepairPanel from './LibraryRepairPanel.svelte';
	import RestoreOriginalsSheet from './RestoreOriginalsSheet.svelte';

	interface Props {
		activeTab: ManagementTabId;
		policyRevision: string;
		libraryEnabled: boolean;
		hasRoots: boolean;
		onselecttab: (tab: ManagementTabId) => void;
		onopenpreview?: (jobId: string) => void;
	}

	let { activeTab, policyRevision, libraryEnabled, hasRoots, onselecttab, onopenpreview }: Props =
		$props();

	let repairModalOpen = $state(false);
	let restoreSheetOpen = $state(false);
	let purgeDialog = $state<ReturnType<typeof LibraryManagementPurgeDialog> | null>(null);

	const overviewQuery = getLibraryManagementOverviewQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);
	const activityQuery = getLibraryActivityQuery(() => authStore.user?.id);
	const currentRunsQuery = getCurrentLibraryRunsQuery(() => authStore.isAdmin);
	const recoveryQuery = getLibraryManagementRecoveryQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);

	const requestRun = createRequestLibraryRunMutation();
	const pauseScan = createControlLibraryRunMutation('pause');
	const resumeScan = createControlLibraryRunMutation('resume');
	const stopScan = createControlLibraryRunMutation('stop');
	const pauseMgmt = createControlLibraryManagementOperationMutation('pause');
	const resumeMgmt = createControlLibraryManagementOperationMutation('resume');
	const stopMgmt = createControlLibraryManagementOperationMutation('stop');
	const resolveBundle = createResolveLibraryManagementImportBundleMutation();

	const overview = $derived(overviewQuery.data ?? null);
	const recovery = $derived(recoveryQuery.data ?? null);
	const workItems = $derived(activityQuery.data?.work_items ?? []);

	const runningWork = $derived(
		workItems.find(
			(item) =>
				item.state === 'running' ||
				item.state === 'paused' ||
				item.state === 'queued' ||
				item.state === 'pausing' ||
				item.state === 'stopping'
		) ?? null
	);
	const isTransitioning = $derived(
		runningWork?.state === 'stopping' || runningWork?.state === 'pausing'
	);
	const activeMgmtOpQuery = getLibraryManagementOperationQuery(
		() => authStore.user?.id,
		() => (runningWork?.kind === 'library_management' ? runningWork.id : null)
	);

	const unsettledBundles = $derived(recovery?.needs_attention_bundles ?? []);
	const needsAttentionCount = $derived(recovery?.needs_attention_count ?? 0);
	const hasRecoveryAttention = $derived(needsAttentionCount > 0 || unsettledBundles.length > 0);

	const pageTabs = $derived<PageTab[]>([
		{
			id: 'organize',
			label: 'Organize',
			href: withBasePath('/library/management?tab=organize'),
			icon: FolderCog,
			count: overview && overview.waiting_clean_albums > 0 ? overview.waiting_clean_albums : null
		},
		{
			id: 'rules',
			label: 'Rules',
			href: withBasePath('/library/management?tab=rules'),
			icon: SlidersHorizontal
		},
		{
			id: 'activity',
			label: 'Activity',
			href: withBasePath('/library/management?tab=activity'),
			icon: History
		}
	]);

	async function startScan(kind: 'incremental' | 'rescan_files'): Promise<void> {
		if (!policyRevision || !libraryEnabled || !hasRoots) return;
		try {
			await requestRun.mutateAsync({
				kind,
				scope_ids: [],
				expected_policy_revision: policyRevision
			});
		} catch {
			// Mutation onError already surfaces feedback.
		}
	}

	const overflowItems = $derived<MenuItem[]>([
		{
			label: 'Full rescan',
			icon: RefreshCw,
			disabled: !libraryEnabled || !hasRoots || requestRun.isPending,
			onclick: () => void startScan('rescan_files')
		},
		{
			label: 'Re-check matches',
			icon: Wrench,
			onclick: () => (repairModalOpen = true)
		},
		{
			label: 'Artist identities',
			icon: Users,
			onclick: () => void goto(withBasePath('/library/management/artists'))
		},
		{
			label: 'Restore originals',
			icon: Undo2,
			onclick: () => (restoreSheetOpen = true)
		},
		{
			label: 'Purge original backups',
			icon: ArchiveRestore,
			className: 'text-error',
			onclick: () => void purgeDialog?.open()
		}
	]);

	const canControlRunning = $derived.by(() => {
		if (!runningWork) return false;
		if (runningWork.kind === 'library_management') return Boolean(activeMgmtOpQuery.data);
		if (runningWork.kind === 'scan') return Boolean(currentRunsQuery.data?.active);
		return false;
	});

	async function controlRunning(action: 'pause' | 'resume' | 'stop'): Promise<void> {
		if (!runningWork) return;
		try {
			if (runningWork.kind === 'library_management' && activeMgmtOpQuery.data) {
				const mut = action === 'pause' ? pauseMgmt : action === 'resume' ? resumeMgmt : stopMgmt;
				await mut.mutateAsync({
					jobId: activeMgmtOpQuery.data.job_id,
					expectedRevision: activeMgmtOpQuery.data.operation_row_revision
				});
			} else if (runningWork.kind === 'scan' && currentRunsQuery.data?.active) {
				const mut = action === 'pause' ? pauseScan : action === 'resume' ? resumeScan : stopScan;
				await mut.mutateAsync({
					runId: currentRunsQuery.data.active.id,
					expectedRevision: currentRunsQuery.data.active.row_revision
				});
			}
		} catch (error) {
			toastStore.show({
				message: error instanceof Error ? error.message : 'Could not update running job',
				type: 'error'
			});
		}
	}

	const runningWorkTitle = $derived.by(() => {
		if (!runningWork) return '';
		if (runningWork.state === 'stopping') {
			return runningWork.kind === 'library_management' && runningWork.mode === 'preview'
				? 'Stopping review plan'
				: 'Stopping...';
		}
		if (runningWork.state === 'pausing') {
			return 'Pausing...';
		}
		if (runningWork.kind === 'library_management') {
			return runningWork.mode === 'undo'
				? 'Undoing changes'
				: runningWork.mode === 'preview'
					? 'Building review plan'
					: 'Organizing library';
		}
		if (runningWork.kind === 'scan') return 'Scanning library';
		if (runningWork.kind === 'identification' || runningWork.kind === 'reidentification') {
			return 'Matching albums';
		}
		return 'Updating library';
	});

	const runningWorkDetail = $derived.by(() => {
		if (!runningWork) return null;
		return runningWork.scope_label || runningWork.profile_name || runningWork.phase || null;
	});

	const runningWorkProgress = $derived.by(() => {
		if (!runningWork || !runningWork.total || runningWork.indeterminate) return null;
		const unit = runningWork.unit ?? 'items';
		return `${runningWork.processed.toLocaleString()} / ${runningWork.total.toLocaleString()} ${unit}`;
	});

	async function handleResolveBundle(bundleId: string): Promise<void> {
		try {
			await resolveBundle.mutateAsync({ bundleId });
			toastStore.show({ message: 'Interrupted import marked handled', type: 'success' });
			void recoveryQuery.refetch();
		} catch (error) {
			toastStore.show({
				message: error instanceof Error ? error.message : 'Could not resolve interrupted import',
				type: 'error'
			});
		}
	}

	const progressPct = $derived.by(() => {
		if (!runningWork || !runningWork.total || runningWork.indeterminate) return null;
		return Math.min(100, Math.round((runningWork.processed / runningWork.total) * 100));
	});
</script>

<ListPageHeader
	compact
	title="Library Management"
	lede="Scan, tidy and organize your music files."
	ticket="DN / CC 3.2"
>
	{#snippet actions()}
		<Button
			variant="outline"
			size="sm"
			icon={ScanSearch}
			disabled={!libraryEnabled || !hasRoots}
			loading={requestRun.isPending}
			onclick={() => void startScan('incremental')}
		>
			Scan library
		</Button>
		<ContextMenu
			trigger="button"
			label="More library actions"
			items={overflowItems}
			position="end"
		/>
	{/snippet}
</ListPageHeader>

<div class="space-y-4 px-4 sm:px-6 lg:px-8">
	<nav class="flex flex-wrap items-center gap-2 text-sm text-muted" aria-label="Library pipeline">
		<button
			type="button"
			class="inline-flex items-baseline gap-1.5 rounded px-1.5 py-0.5 transition-colors hover:text-title focus-visible:outline-2 focus-visible:outline-focus"
			disabled={!libraryEnabled || !hasRoots}
			onclick={() => void startScan('incremental')}
		>
			<span>Scan</span>
			<strong class="font-semibold tabular-nums text-title">
				{(overview?.total_albums ?? 0).toLocaleString()}
			</strong>
			<span class="hidden sm:inline">albums</span>
			<span class="sr-only">Scan now</span>
		</button>
		<ChevronRight class="size-3.5 shrink-0 opacity-60" aria-hidden="true" />
		<a
			href={withBasePath('/library/review')}
			class="inline-flex items-baseline gap-1.5 rounded px-1.5 py-0.5 transition-colors hover:text-title focus-visible:outline-2 focus-visible:outline-focus"
		>
			<span>Match</span>
			<strong class="font-semibold tabular-nums text-title">
				{(overview?.matched_albums ?? 0).toLocaleString()}
			</strong>
			{#if overview && overview.needs_identification_albums > 0}
				<span class="text-xs text-muted">
					· {overview.needs_identification_albums.toLocaleString()} to check
				</span>
			{/if}
		</a>
		<ChevronRight class="size-3.5 shrink-0 opacity-60" aria-hidden="true" />
		<button
			type="button"
			class="inline-flex items-baseline gap-1.5 rounded px-1.5 py-0.5 transition-colors hover:text-title focus-visible:outline-2 focus-visible:outline-focus {activeTab ===
			'organize'
				? 'text-title'
				: ''}"
			aria-current={activeTab === 'organize' ? 'page' : undefined}
			onclick={() => onselecttab('organize')}
		>
			<span>Organize</span>
			<strong class="font-semibold tabular-nums text-title">
				{(overview?.organized_albums ?? 0).toLocaleString()}
			</strong>
			<span>up to date</span>
			{#if overview && overview.waiting_clean_albums > 0}
				<span class="text-xs text-muted">
					· {overview.waiting_clean_albums.toLocaleString()} to go
				</span>
			{/if}
		</button>
	</nav>

	<PageTabs tabs={pageTabs} current={activeTab} label="Library Management sections" />

	{#if runningWork}
		<div
			class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-base-content/15 bg-base-200/55 px-3.5 py-2.5 text-sm"
			role="status"
			aria-live="polite"
		>
			<div class="flex min-w-0 flex-1 flex-wrap items-center gap-3">
				<span class="size-2 shrink-0 rounded-full bg-primary" aria-hidden="true"></span>
				<span class="font-medium text-title">{runningWorkTitle}</span>
				{#if runningWorkDetail}
					<span class="truncate text-xs text-muted">{runningWorkDetail}</span>
				{/if}
				{#if progressPct !== null}
					<progress class="progress progress-primary h-1.5 w-28" value={progressPct} max="100"
					></progress>
					<span class="font-mono text-xs tabular-nums text-muted">
						{runningWorkProgress ? `${runningWorkProgress} · ${progressPct}%` : `${progressPct}%`}
					</span>
				{/if}
			</div>
			{#if canControlRunning}
				<div class="flex shrink-0 items-center gap-1.5">
					{#if runningWork.state === 'paused'}
						<AsyncButton variant="outline" size="xs" onclick={() => controlRunning('resume')}>
							Resume
						</AsyncButton>
					{:else if runningWork.state === 'running' || runningWork.state === 'pausing'}
						<AsyncButton
							variant="outline"
							size="xs"
							disabled={isTransitioning}
							onclick={() => controlRunning('pause')}
						>
							Pause
						</AsyncButton>
					{/if}
					<AsyncButton
						variant="ghost"
						size="xs"
						disabled={isTransitioning}
						onclick={() => controlRunning('stop')}
					>
						Stop
					</AsyncButton>
				</div>
			{/if}
		</div>
	{/if}

	{#if hasRecoveryAttention}
		<div
			class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-warning/45 bg-warning/10 px-3.5 py-2.5 text-sm"
			role="status"
		>
			<div class="flex min-w-0 items-start gap-2.5">
				<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
				<div class="min-w-0">
					<p class="font-medium text-title">Recovery needs attention</p>
					<p class="text-xs text-muted">
						{#if needsAttentionCount > 0}
							{needsAttentionCount} unfinished {needsAttentionCount === 1
								? 'file write needs'
								: 'file writes need'}
							attention before automatic work resumes.
						{:else}
							{unsettledBundles.length} interrupted {unsettledBundles.length === 1
								? 'import needs'
								: 'imports need'}
							to be checked.
						{/if}
					</p>
				</div>
			</div>
			{#if unsettledBundles.length > 0}
				<AsyncButton
					variant="outline"
					size="xs"
					pending={resolveBundle.isPending}
					onclick={() => handleResolveBundle(unsettledBundles[0].bundle_id)}
				>
					Resolve interrupted import
				</AsyncButton>
			{/if}
		</div>
	{/if}
</div>

<Modal
	bind:open={repairModalOpen}
	size="sheet"
	title="Re-check matches"
	description="Verify stored MusicBrainz matches against your files and clear stale mismatches."
	closeButton
>
	<div class="p-4 md:p-6">
		<LibraryRepairPanel />
	</div>
</Modal>

<RestoreOriginalsSheet bind:open={restoreSheetOpen} onpreviewcreated={onopenpreview} />

<LibraryManagementPurgeDialog
	bind:this={purgeDialog}
	hideTrigger
	onerror={(message) => toastStore.show({ message, type: 'error' })}
/>

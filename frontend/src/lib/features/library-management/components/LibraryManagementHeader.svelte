<script module lang="ts">
	export type ManagementTabId = 'organize' | 'rules' | 'genres' | 'activity' | 'audio-health';
</script>

<script lang="ts">
	import { goto } from '$app/navigation';
	import {
		ArchiveRestore,
		FolderCog,
		HeartPulse,
		History,
		RefreshCw,
		ScanSearch,
		SlidersHorizontal,
		Tags,
		TriangleAlert,
		Undo2,
		Users,
		Wrench
	} from 'lucide-svelte';

	import { ApiError } from '$lib/api/errors';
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
	import { getAudioHealthSummaryQuery } from '$lib/features/library-management/queries/AudioHealthQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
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
		onopenpreview?: (jobId: string) => void;
		/** The review plan Organize shows; its build reports progress there, not here. */
		previewJobId?: string | null;
	}

	let {
		activeTab,
		policyRevision,
		libraryEnabled,
		hasRoots,
		onopenpreview,
		previewJobId = null
	}: Props = $props();

	let repairModalOpen = $state(false);
	let restoreSheetOpen = $state(false);
	let purgeDialog = $state<ReturnType<typeof LibraryManagementPurgeDialog> | null>(null);
	let changedPaths = $state<string[]>([]);
	let keepOpen = $state(false);
	let pendingBundle = $state<string | null>(null);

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
	const audioHealthSummaryQuery = getAudioHealthSummaryQuery(() => authStore.isAdmin);

	const requestRun = createRequestLibraryRunMutation();
	const pauseScan = createControlLibraryRunMutation('pause');
	const resumeScan = createControlLibraryRunMutation('resume');
	const stopScan = createControlLibraryRunMutation('stop');
	const pauseMgmt = createControlLibraryManagementOperationMutation('pause');
	const resumeMgmt = createControlLibraryManagementOperationMutation('resume');
	const stopMgmt = createControlLibraryManagementOperationMutation('stop');
	const resolveBundle = createResolveLibraryManagementImportBundleMutation();

	const overview = $derived(overviewQuery.data ?? null);
	const audioHealthAttention = $derived(audioHealthSummaryQuery.data?.counts.attention_count ?? 0);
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
	const shownInPreview = $derived(
		activeTab === 'organize' && Boolean(runningWork && runningWork.id === previewJobId)
	);
	const isTransitioning = $derived(
		runningWork?.state === 'stopping' || runningWork?.state === 'pausing'
	);
	const activeMgmtOpQuery = getLibraryManagementOperationQuery(
		() => authStore.user?.id,
		() => (runningWork?.kind === 'library_management' ? runningWork.id : null)
	);

	const unsettledBundles = $derived(recovery?.needs_attention_bundles ?? []);
	const hasRecoveryAttention = $derived(unsettledBundles.length > 0);
	const firstBundle = $derived(unsettledBundles[0] ?? null);
	const firstBundleFolder = $derived.by(() => {
		const sample = firstBundle?.sample_paths[0];
		if (!sample) return null;
		const slash = sample.lastIndexOf('/');
		const folder = slash === -1 ? sample : sample.slice(0, slash);
		return folder || null;
	});
	const recoveryTitle = $derived(
		unsettledBundles.length === 1
			? '1 interrupted write needs a check'
			: `${unsettledBundles.length} interrupted writes need a check`
	);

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
			id: 'genres',
			label: 'Genres',
			href: withBasePath('/library/management?tab=genres'),
			icon: Tags
		},
		{
			id: 'activity',
			label: 'Activity',
			href: withBasePath('/library/management?tab=activity'),
			icon: History
		},
		{
			id: 'audio-health',
			label: 'Audio health',
			href: withBasePath('/library/management?tab=audio-health'),
			icon: HeartPulse,
			count: audioHealthAttention > 0 ? audioHealthAttention : null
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
			className: 'text-error whitespace-nowrap',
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
			toastStore.fromError(error, 'Could not update running job');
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

	function changedPathsFrom(error: unknown): string[] | null {
		if (!(error instanceof ApiError) || error.code !== 'RECOVERY_FILES_CHANGED') return null;
		const paths = (error.details as { paths?: unknown } | null)?.paths;
		if (!Array.isArray(paths) || !paths.every((path): path is string => typeof path === 'string'))
			return null;
		return paths;
	}

	async function handleResolveBundle(bundleId: string): Promise<void> {
		try {
			await resolveBundle.mutateAsync({ bundleId });
			toastStore.show({ message: 'Write closed', type: 'success' });
		} catch (error) {
			const paths = changedPathsFrom(error);
			if (paths) {
				pendingBundle = bundleId;
				changedPaths = paths;
				keepOpen = true;
				return;
			}
			toastStore.fromError(error, 'Could not close this write');
		}
	}

	async function keepChangedFiles(): Promise<void> {
		if (!pendingBundle) return;
		await resolveBundle.mutateAsync({
			bundleId: pendingBundle,
			keepCurrentFiles: true
		});
		toastStore.show({ message: 'Write closed', type: 'success' });
		pendingBundle = null;
		changedPaths = [];
	}

	const progressPct = $derived.by(() => {
		if (!runningWork || !runningWork.total || runningWork.indeterminate) return null;
		return Math.min(100, Math.round((runningWork.processed / runningWork.total) * 100));
	});

	const phaseDetail = $derived(
		runningWork?.phase && runningWork.phase !== runningWorkDetail ? runningWork.phase : null
	);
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
			size="display"
			icon={ScanSearch}
			disabled={!libraryEnabled || !hasRoots}
			loading={requestRun.isPending}
			onclick={() => void startScan('incremental')}
		>
			Scan library
		</Button>
		<ContextMenu
			trigger="text"
			label="Tools"
			textIcon={Wrench}
			items={overflowItems}
			position="end"
		/>
	{/snippet}
	{#snippet below()}
		<p
			class="min-h-5 font-mono text-xs font-medium tracking-normal tabular-nums text-muted normal-case"
		>
			{#if overview}
				{overview.total_albums.toLocaleString()} scanned<span aria-hidden="true">
					&nbsp;·&nbsp;
				</span>{overview.matched_albums.toLocaleString()} matched{#if overview.needs_identification_albums > 0}<span
						aria-hidden="true"
					>
						&nbsp;·&nbsp;
					</span><a class="link link-primary" href={withBasePath('/library/review')}>
						{overview.needs_identification_albums.toLocaleString()} to identify
					</a>{/if}<span aria-hidden="true">
					&nbsp;·&nbsp;
				</span>{overview.organized_albums.toLocaleString()}
				up to date
			{/if}
		</p>
	{/snippet}
</ListPageHeader>

<div class="space-y-4 px-4 sm:px-6 lg:px-8">
	<PageTabs tabs={pageTabs} current={activeTab} label="Library Management sections" />

	{#if runningWork && !shownInPreview}
		<div
			class="space-y-2 rounded-box border border-line bg-base-200 px-3.5 py-2.5 text-sm"
			role="status"
			aria-live="polite"
		>
			<div class="flex flex-wrap items-center justify-between gap-x-3 gap-y-2">
				<div class="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-0.5">
					<span class="font-medium text-base-content">{runningWorkTitle}</span>
					{#if runningWorkDetail}
						<span class="min-w-0 truncate text-xs text-muted">{runningWorkDetail}</span>
					{/if}
					{#if phaseDetail}
						<span class="min-w-0 truncate text-xs text-muted">{phaseDetail}</span>
					{/if}
					{#if progressPct !== null}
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
							variant="danger-outline"
							size="xs"
							disabled={isTransitioning}
							onclick={() => controlRunning('stop')}
						>
							Stop
						</AsyncButton>
					</div>
				{/if}
			</div>
			{#if progressPct !== null}
				<progress
					class="progress progress-primary block h-1.5 w-full"
					value={progressPct}
					max="100"
					aria-label="{runningWorkTitle} progress"
				></progress>
			{:else if runningWork.state === 'running'}
				<progress
					class="progress progress-primary block h-1.5 w-full"
					aria-label="{runningWorkTitle} progress"
				></progress>
			{:else}
				<progress
					class="progress progress-primary block h-1.5 w-full"
					value="0"
					max="100"
					aria-label="{runningWorkTitle} progress"
				></progress>
			{/if}
		</div>
	{/if}

	{#if hasRecoveryAttention}
		<Card variant="note" tone="warning" padding="sm" role="status">
			<div class="flex flex-wrap items-center justify-between gap-x-3 gap-y-2">
				<div class="flex min-w-0 items-start gap-2.5">
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
					<div class="min-w-0">
						<p class="font-medium text-base-content">{recoveryTitle}</p>
						{#if firstBundle}
							<p class="font-mono text-xs tabular-nums text-muted">
								{#if firstBundleFolder}
									<span class="break-all">{firstBundleFolder}</span>
									<span aria-hidden="true">&nbsp;·&nbsp;</span>
								{/if}
								{firstBundle.file_count}
								{firstBundle.file_count === 1 ? 'file' : 'files'}
							</p>
						{/if}
						<p class="text-xs text-muted">
							Until then, scans leave {unsettledBundles.length === 1 ? 'its' : 'their'} tracks as they
							are.
						</p>
					</div>
				</div>
				{#if firstBundle}
					<AsyncButton
						variant="outline"
						size="xs"
						pending={resolveBundle.isPending}
						onclick={() => handleResolveBundle(firstBundle.bundle_id)}
					>
						Check and close
					</AsyncButton>
				{/if}
			</div>
		</Card>
	{/if}
</div>

<ConfirmDialog
	bind:open={keepOpen}
	title="Keep these files as they are?"
	confirmLabel="Keep as they are"
	tone="warning"
	focusTitle
	onconfirm={keepChangedFiles}
	onclose={() => {
		pendingBundle = null;
		changedPaths = [];
	}}
>
	<p class="text-muted">
		These files changed after the write stopped, and DroppedNeedle did not change them:
	</p>
	<ul class="mt-3 space-y-1 font-mono text-sm break-all">
		{#each changedPaths.slice(0, 5) as path, index (`${index}-${path}`)}
			<li>{path}</li>
		{/each}
	</ul>
	{#if changedPaths.length > 5}
		<p class="mt-2 text-sm text-muted">and {changedPaths.length - 5} more</p>
	{/if}
	<p class="mt-3 text-sm text-muted">
		Nothing on disk changes. A scan then reads them as they are.
	</p>
</ConfirmDialog>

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
	onerror={(error, fallback) => toastStore.fromError(error, fallback)}
/>

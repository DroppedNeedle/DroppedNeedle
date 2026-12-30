<script lang="ts">
	import {
		Check,
		ChevronRight,
		FolderCog,
		RefreshCw,
		RotateCcw,
		SlidersHorizontal,
		TriangleAlert,
		X
	} from 'lucide-svelte';

	import {
		createDirectOrganizeMutation,
		createLibraryManagementPreviewMutation,
		createReplanBlockedManagementOperationMutation,
		createReplanFailedManagementJobMutation,
		createUndoLibraryManagementOperationMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import { rememberLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
	import {
		fetchLibraryManagementOperation,
		getLibraryManagementOperationQuery,
		getLibraryManagementOverviewQuery,
		getLibraryManagementPreviewQuery,
		getLibraryManagementSettingsQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import type {
		AlbumBucket,
		LibraryManagementSelection,
		LibraryManagementUndoBlockedBundle,
		LibraryManagementUndoCleanBundle
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { createUserChoice } from '$lib/stores/userChoice.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button, { type KitIcon } from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatRow from '$lib/ui/StatRow.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';
	import {
		changeKindsSentence,
		effectiveChangeKinds,
		profileChangeKinds,
		undoUntilDate,
		unionChangeKinds
	} from './LibraryManagementDisplay';
	import MixedUndoSheet from './MixedUndoSheet.svelte';
	import NeedsCallQueue from './NeedsCallQueue.svelte';
	import { distinctProfileIds, setupBand, type SetupCell, type SetupFolder } from './organizeSetup';
	import {
		albumCount,
		detailCounts,
		lastRunStatus,
		tryFiveStatus,
		type RunAction,
		type RunChip,
		type RunIcon,
		type RunStatus,
		type TryFiveState
	} from './organizeRunStatus';
	import PreviewReviewWorkspace from './PreviewReviewWorkspace.svelte';

	const TRY_FIVE_STORAGE_KEY = 'dn:mgmt:try-five';

	interface StoredTryFive {
		jobId: string;
		count: number;
	}

	function readStoredTryFive(): StoredTryFive | null {
		try {
			const raw = sessionStorage.getItem(TRY_FIVE_STORAGE_KEY);
			if (!raw) return null;
			const parsed = JSON.parse(raw) as Partial<StoredTryFive>;
			if (typeof parsed.jobId === 'string' && typeof parsed.count === 'number') {
				return { jobId: parsed.jobId, count: parsed.count };
			}
			return null;
		} catch {
			return null;
		}
	}

	function writeStoredTryFive(value: StoredTryFive | null): void {
		try {
			if (!value) {
				sessionStorage.removeItem(TRY_FIVE_STORAGE_KEY);
			} else {
				sessionStorage.setItem(TRY_FIVE_STORAGE_KEY, JSON.stringify(value));
			}
		} catch {
			// Ignore storage errors in restricted contexts.
		}
	}

	/** One action on a status bar: an outline or ghost button, or a ghost link. */
	interface BarAction {
		label: string;
		variant: 'outline' | 'ghost';
		icon?: KitIcon;
		href?: string;
		disabled?: boolean;
		pending?: boolean;
		run?: () => unknown;
	}

	/** A bordered status bar under the run buttons; the icon and chips carry its tone. */
	interface StatusBarView {
		icon: RunIcon;
		/** A bold lead-in before the text. */
		label?: string;
		text: string;
		chips?: RunChip[];
		actions: BarAction[];
		/** Announced as a status; off for a standing note. */
		live?: boolean;
	}

	interface Props {
		activePreviewId?: string | null;
		onpreviewchange?: (jobId: string | null) => void;
	}

	let { activePreviewId = $bindable(null), onpreviewchange }: Props = $props();

	const overviewQuery = getLibraryManagementOverviewQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);
	const settingsQuery = getLibraryManagementSettingsQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);
	const policyQuery = getTargetLibrarySettingsQuery(() => authStore.isAdmin);

	const directOrganize = createDirectOrganizeMutation();
	const createPreview = createLibraryManagementPreviewMutation();
	const replanFailed = createReplanFailedManagementJobMutation();
	const replanBlocked = createReplanBlockedManagementOperationMutation();
	const undoRun = createUndoLibraryManagementOperationMutation();
	// The last run whose status bar was dismissed, kept per person.
	const dismissedRun = createUserChoice<string | null>({
		keyPrefix: 'dn:mgmt:dismissed-run',
		fallback: null,
		parse: (raw) => raw || null,
		serialize: (value) => value ?? ''
	});

	let selectedRootId = $state('');
	let selectedProfileId = $state('');
	let includeOrganized = $state(false);
	let organizeConfirmOpen = $state(false);
	let tryFiveConfirmOpen = $state(false);
	let tryFiveUndoConfirmOpen = $state(false);
	let tryFiveLocal = $state<StoredTryFive | null>(readStoredTryFive());
	let pendingDirectAction = $state<'try5' | 'all' | null>(null);
	let mixedUndoOpen = $state(false);
	let mixedUndoTarget = $state<{ jobId: string; revision: number } | null>(null);
	let mixedBlocked = $state.raw<LibraryManagementUndoBlockedBundle[]>([]);
	let mixedClean = $state.raw<LibraryManagementUndoCleanBundle[]>([]);
	let errorMessage = $state<string | null>(null);
	/** The review plan built from "Review updates", and how many albums it set out to check. */
	let staleReview = $state<{ jobId: string; count: number } | null>(null);
	/** The tab the inline review opens on. */
	let previewBucket = $state<AlbumBucket>('ready');

	const overview = $derived(overviewQuery.data ?? null);
	const roots = $derived(policyQuery.data?.library_roots ?? []);
	const profiles = $derived(settingsQuery.data?.profiles ?? []);

	// Each folder's saved setup. A folder with no saved row is organized when asked,
	// with no automatic triggers, under the default rule set.
	const folders = $derived.by((): SetupFolder[] => {
		const settings = settingsQuery.data;
		const fallbackProfile = settings?.default_profile_id ?? profiles[0]?.id ?? '';
		const listed =
			roots.length > 0
				? roots.map((root) => ({ id: root.id, name: root.label || root.path }))
				: (overview?.roots.map((root) => ({ id: root.root_id, name: root.name })) ?? []);
		return listed.map(({ id, name }) => {
			const assignment = settings?.root_assignments.find((item) => item.root_id === id);
			const summary = overview?.roots.find((item) => item.root_id === id);
			return {
				id,
				name,
				enabled: assignment ? assignment.enabled !== false : summary?.enabled !== false,
				profileId: assignment?.profile_id || summary?.assigned_profile_id || fallbackProfile,
				overrides: assignment?.overrides ?? null,
				downloads: Boolean(assignment?.automatic_acquisitions),
				imports: Boolean(assignment?.automatic_drop_imports),
				scans: Boolean(assignment?.automatic_scan_discovered)
			};
		});
	});
	// A wide run covers only the folders that are not left alone.
	const rootIds = $derived(folders.filter((folder) => folder.enabled).map((folder) => folder.id));
	// A chosen folder that is removed or left alone while the tab is open drops back
	// to the whole library.
	const effectiveRootId = $derived.by(() => {
		if (!selectedRootId) return '';
		if (folders.length === 0) return selectedRootId;
		const folder = folders.find((item) => item.id === selectedRootId);
		return folder?.enabled === true ? selectedRootId : '';
	});
	const selectedFolder = $derived(folders.find((folder) => folder.id === effectiveRootId));
	const hasScopeRoots = $derived(
		effectiveRootId ? selectedFolder?.enabled !== false : rootIds.length > 0
	);
	const noManagedFolder = $derived(folders.length > 0 && !hasScopeRoots);
	// The folder list has loaded and holds nothing.
	const noFolders = $derived(
		Boolean(settingsQuery.data && policyQuery.data) && folders.length === 0
	);

	function profileName(id: string): string {
		return profiles.find((profile) => profile.id === id)?.name ?? 'Default rules';
	}
	function profileById(id: string) {
		return profiles.find((profile) => profile.id === id);
	}

	const band = $derived(
		settingsQuery.data && (folders.length > 0 || noFolders) ? setupBand(folders, profileName) : null
	);

	// The rule sets this run uses: the chosen override, else each folder's own.
	const scopeFolders = $derived(
		effectiveRootId ? folders.filter((folder) => folder.id === effectiveRootId) : folders
	);
	const savedProfileIds = $derived(distinctProfileIds(scopeFolders));
	const runProfileIds = $derived(selectedProfileId ? [selectedProfileId] : savedProfileIds);
	const runRulesLabel = $derived.by(() => {
		if (selectedProfileId) {
			const name = profileName(selectedProfileId);
			if (!savedProfileIds.some((id) => id !== selectedProfileId)) return name;
			return effectiveRootId ? `${name} (for this run)` : `${name} (override)`;
		}
		if (runProfileIds.length > 1) return "each folder's rules";
		if (runProfileIds.length === 1) return profileName(runProfileIds[0]);
		return 'no folders organized';
	});
	// The confirms' "Uses ..." sentence.
	const usesSentence = $derived(
		selectedProfileId
			? `Uses ${profileName(selectedProfileId)} for this run.`
			: runProfileIds.length > 1
				? "Uses each folder's rules."
				: `Uses ${profileName(runProfileIds[0] ?? '')}.`
	);
	// What the confirms promise, matching how the server pins the run: a chosen rule
	// set as it is, else each organized folder's rule set with its own overrides on top.
	const changeKindsLine = $derived(
		changeKindsSentence(
			selectedProfileId
				? profileChangeKinds(profileById(selectedProfileId))
				: unionChangeKinds(
						scopeFolders
							.filter((folder) => folder.enabled)
							.map((folder) =>
								effectiveChangeKinds(profileById(folder.profileId), folder.overrides)
							)
					)
		)
	);
	const undoUntil = $derived(undoUntilDate(settingsQuery.data?.undo_retention_days ?? 90));
	let workspace = $state<ReturnType<typeof PreviewReviewWorkspace> | null>(null);

	// The plan on show, read from the cache the review workspace fills.
	const shownPreviewQuery = getLibraryManagementPreviewQuery(
		() => authStore.user?.id,
		() => activePreviewId
	);
	const staleReviewShown = $derived(Boolean(staleReview && activePreviewId === staleReview.jobId));
	// Where a Review updates plan stands, read from the plan itself.
	const staleReviewOutcome = $derived.by(
		():
			| { kind: 'checking' | 'stopped' | 'failed' | 'out_of_date' }
			| {
					kind: 'done';
					text: string;
					needsCall: number;
			  }
			| null => {
			if (!staleReviewShown) return null;
			const shown = shownPreviewQuery.data;
			if (!shown) return { kind: 'checking' };
			if (shown.stale || shown.expired) return { kind: 'out_of_date' };
			if (shown.state === 'stopped' || shown.state === 'cancelled') return { kind: 'stopped' };
			if (shown.state === 'failed') return { kind: 'failed' };
			if (!shown.ready_for_confirmation) return { kind: 'checking' };
			const parts: string[] = [];
			const ready = shown.summary.ready_bundle_count;
			const needsCall = shown.summary.needs_call_bundle_count;
			const later = shown.summary.deferred_no_change_bundle_count;
			const unchanged = shown.summary.organized_bundle_count - later;
			if (ready > 0) parts.push(`${ready} ready`);
			if (needsCall > 0) parts.push(`${needsCall} ${needsCall === 1 ? 'needs' : 'need'} a check`);
			if (unchanged > 0) parts.push(`${unchanged} already match`);
			if (later > 0) parts.push(`${later} to finish later`);
			return {
				kind: 'done',
				text: parts.length > 0 ? parts.join(' · ') : 'Nothing to change',
				needsCall
			};
		}
	);
	const staleReviewEnded = $derived(
		staleReviewOutcome?.kind === 'stopped' ||
			staleReviewOutcome?.kind === 'failed' ||
			staleReviewOutcome?.kind === 'out_of_date'
	);

	const scopeLabel = $derived.by(() => {
		if (staleReview && staleReviewShown) {
			return `Review updates · ${staleReview.count.toLocaleString()} ${staleReview.count === 1 ? 'album' : 'albums'}`;
		}
		if (!effectiveRootId) return 'Whole library';
		return selectedFolder?.name ?? 'Selected folder';
	});

	const waitingCount = $derived.by(() => {
		if (!overview) return 0;
		if (effectiveRootId) {
			const root = overview.roots.find((item) => item.root_id === effectiveRootId);
			return root?.waiting_clean_albums ?? 0;
		}
		return overview.waiting_clean_albums;
	});

	const organizedCount = $derived.by(() => {
		if (!overview) return 0;
		if (effectiveRootId) {
			const root = overview.roots.find((item) => item.root_id === effectiveRootId);
			return root?.organized_albums ?? 0;
		}
		return overview.organized_albums;
	});

	const needsCallCount = $derived.by(() => {
		if (!overview) return 0;
		if (effectiveRootId) {
			const root = overview.roots.find((item) => item.root_id === effectiveRootId);
			return root?.needs_call_albums ?? 0;
		}
		return overview.needs_call_albums;
	});

	const staleRulesCount = $derived.by(() => {
		if (!overview) return 0;
		if (effectiveRootId) {
			const root = overview.roots.find((item) => item.root_id === effectiveRootId);
			return root?.stale_rules_albums ?? 0;
		}
		return overview.stale_rules_albums;
	});

	const activeJob = $derived(overview?.active_job ?? null);
	const activeJobRunning = $derived(
		Boolean(
			activeJob &&
			!['succeeded', 'failed', 'cancelled', 'discarded', 'stopped'].includes(activeJob.state)
		)
	);
	const busyReason = $derived(
		activeJobRunning
			? activeJob?.mode === 'preview'
				? 'Wait for the current review build to finish.'
				: 'Wait for the current run to finish.'
			: undefined
	);
	// Why the run buttons wait, for the reserved line under them.
	const waitReason = $derived(
		busyReason ??
			(noFolders
				? 'Add a library folder in Settings first.'
				: noManagedFolder
					? 'Turn on a folder in Rules first.'
					: undefined)
	);
	const activeTryFive = $derived(tryFiveLocal);

	const tryFiveOpQuery = getLibraryManagementOperationQuery(
		() => authStore.user?.id,
		() => activeTryFive?.jobId ?? null
	);

	const tryFiveDetail = $derived(tryFiveOpQuery.data ?? null);
	const tryFiveError = $derived(Boolean(activeTryFive && tryFiveOpQuery.isError));
	const tryFiveState = $derived(tryFiveDetail?.state ?? 'queued');
	const tryFiveRunning = $derived(
		Boolean(
			activeTryFive &&
			!tryFiveError &&
			!['succeeded', 'failed', 'cancelled', 'discarded', 'stopped', 'ready'].includes(tryFiveState)
		)
	);
	const tryFiveFailed = $derived(
		Boolean(
			activeTryFive &&
			!tryFiveError &&
			['failed', 'cancelled', 'discarded', 'stopped'].includes(tryFiveState)
		)
	);
	const tryFiveCanUndo = $derived(
		Boolean(
			activeTryFive &&
			!tryFiveRunning &&
			!tryFiveFailed &&
			!tryFiveError &&
			tryFiveDetail &&
			tryFiveDetail.succeeded_count > 0 &&
			tryFiveDetail.undo_available_count > 0
		)
	);
	const tryFiveAlbumCount = $derived(
		activeTryFive?.count ?? tryFiveDetail?.summary?.bundle_count ?? null
	);
	const tryFiveUndoCount = $derived(tryFiveDetail?.succeeded_count || (tryFiveAlbumCount ?? 5));

	function barActions(actions: RunAction[], jobId: string, dismiss: () => void): BarAction[] {
		return actions.map((action): BarAction => {
			switch (action) {
				case 'review_parked':
					return {
						label: 'Review blocked',
						variant: 'outline',
						run: () => reviewBlocked(jobId, true)
					};
				case 'review_blocked':
					return {
						label: 'Review blocked',
						variant: 'outline',
						pending: replanBlocked.isPending,
						run: () => reviewBlocked(jobId, false)
					};
				case 'replan_failed':
					return {
						label: 'Re-plan failed',
						variant: 'outline',
						icon: RotateCcw,
						pending: replanFailed.isPending,
						run: () => handleReplanFailed(jobId)
					};
				case 'review_changes':
					return {
						label: 'Review changes',
						variant: 'outline',
						disabled: !hasScopeRoots,
						pending: createPreview.isPending,
						run: () => runReviewFirst()
					};
				case 'view_run':
					return {
						label: 'View run',
						variant: 'ghost',
						href: withBasePath(`/library/management/operations/${encodeURIComponent(jobId)}`)
					};
				case 'undo':
				case 'undo_waiting':
					return {
						label: 'Undo',
						variant: 'outline',
						disabled: action === 'undo_waiting' || !tryFiveCanUndo,
						pending: undoRun.isPending,
						run: () => (tryFiveUndoConfirmOpen = true)
					};
				case 'dismiss':
					return { label: 'Dismiss', variant: 'ghost', run: dismiss };
			}
		});
	}

	function runBarView(status: RunStatus, jobId: string, dismiss: () => void): StatusBarView {
		return { ...status, actions: barActions(status.actions, jobId, dismiss), live: true };
	}

	// One slot under the run buttons: a Try it on 5 run, else the newest manual
	// run that left albums to look at, until it is dismissed.
	const runBar = $derived.by((): StatusBarView | null => {
		if (activeTryFive) {
			const state: TryFiveState = tryFiveError
				? 'unknown'
				: tryFiveRunning || !tryFiveDetail
					? 'running'
					: tryFiveFailed
						? 'failed'
						: tryFiveState === 'ready'
							? 'parked'
							: 'done';
			const status = tryFiveStatus(
				state,
				tryFiveAlbumCount ?? 5,
				tryFiveDetail ? detailCounts(tryFiveDetail) : null
			);
			return runBarView(status, activeTryFive.jobId, clearTryFive);
		}
		const run = overview?.last_direct_run;
		if (!run || activeJobRunning || dismissedRun.value === run.job_id) return null;
		return runBarView(lastRunStatus(run), run.job_id, () => dismissedRun.set(run.job_id));
	});

	// Albums that follow older rules, or how their review went.
	const staleBar = $derived.by((): StatusBarView | null => {
		const reviewAgain: BarAction = {
			label: 'Review updates',
			variant: 'outline',
			run: () => runReviewFirst({ staleRulesOnly: true })
		};
		if (staleReview && staleReviewOutcome) {
			const outcome = staleReviewOutcome;
			const text =
				outcome.kind === 'done'
					? outcome.text
					: outcome.kind === 'stopped'
						? 'Review updates stopped.'
						: outcome.kind === 'failed'
							? 'Review updates failed.'
							: outcome.kind === 'out_of_date'
								? 'This review is out of date.'
								: `Checking ${albumCount(staleReview.count)} that follow older rules...`;
			return {
				icon:
					outcome.kind === 'failed'
						? 'error'
						: outcome.kind === 'done' && outcome.needsCall === 0
							? 'done'
							: 'refresh',
				label: outcome.kind === 'done' ? 'Review updates:' : undefined,
				text,
				actions: staleReviewEnded ? [reviewAgain] : [],
				live: true
			};
		}
		if (staleRulesCount > 0) {
			return {
				icon: 'refresh',
				text: `${staleRulesCount.toLocaleString()} ${staleRulesCount === 1 ? 'album follows' : 'albums follow'} older rules.`,
				actions: [reviewAgain]
			};
		}
		return null;
	});

	const scopeCount = $derived(
		Number(Boolean(effectiveRootId)) + Number(Boolean(selectedProfileId)) + Number(includeOrganized)
	);

	function buildSelection(): LibraryManagementSelection {
		if (effectiveRootId) return { kind: 'roots', ids: [effectiveRootId] };
		return { kind: 'roots', ids: rootIds };
	}

	function setPreview(jobId: string | null, bucket: AlbumBucket = 'ready'): void {
		if (staleReview?.jobId !== jobId) staleReview = null;
		previewBucket = bucket;
		activePreviewId = jobId;
		onpreviewchange?.(jobId);
	}

	// Once a sample run's bar goes, the same run does not come back as the last run.
	function clearTryFive(): void {
		if (tryFiveLocal) dismissedRun.set(tryFiveLocal.jobId);
		tryFiveLocal = null;
		writeStoredTryFive(null);
	}

	// A parked run is still a plan, opened as it is; a finished run's blocked
	// albums are planned again on their own.
	async function reviewBlocked(jobId: string, parked: boolean): Promise<void> {
		errorMessage = null;
		if (parked) {
			setPreview(jobId, 'needs_call');
			return;
		}
		try {
			const created = await replanBlocked.mutateAsync({
				jobId,
				request: { idempotency_key: createUuid() }
			});
			rememberLibraryManagementPreviewToken(created.job_id, created.preview_token);
			setPreview(created.job_id, 'needs_call');
		} catch (error) {
			errorMessage =
				error instanceof Error && error.message
					? error.message
					: 'Could not review the blocked albums.';
		}
	}

	async function runTryFive(): Promise<void> {
		errorMessage = null;
		pendingDirectAction = 'try5';
		try {
			const result = await directOrganize.mutateAsync({
				selection: buildSelection(),
				profile_id: selectedProfileId || null,
				limit: 5,
				idempotency_key: createUuid()
			});
			const next: StoredTryFive = {
				jobId: result.job_id,
				count: result.selected_album_count
			};
			tryFiveLocal = next;
			writeStoredTryFive(next);
			void overviewQuery.refetch();
		} catch (error) {
			errorMessage =
				error instanceof Error && error.message
					? error.message
					: 'Could not start organizing 5 albums.';
		} finally {
			pendingDirectAction = null;
		}
	}

	async function runOrganizeAll(): Promise<void> {
		errorMessage = null;
		pendingDirectAction = 'all';
		try {
			await directOrganize.mutateAsync({
				selection: buildSelection(),
				profile_id: selectedProfileId || null,
				limit: null,
				idempotency_key: createUuid()
			});
			clearTryFive();
			void overviewQuery.refetch();
		} finally {
			pendingDirectAction = null;
		}
	}

	async function runReviewFirst(options: { staleRulesOnly?: boolean } = {}): Promise<void> {
		const staleRulesOnly = options.staleRulesOnly ?? false;
		const settingsRevision = settingsQuery.data?.settings_revision;
		const policyRevision = policyQuery.data?.policy_revision;
		if (!settingsRevision || !policyRevision || !hasScopeRoots) {
			errorMessage = 'Library rules are still loading. Try again in a moment.';
			return;
		}
		errorMessage = null;
		try {
			const created = await createPreview.mutateAsync({
				selection: buildSelection(),
				profile_id: selectedProfileId || null,
				expected_settings_revision: settingsRevision,
				expected_policy_revision: policyRevision,
				include_organized: staleRulesOnly ? false : includeOrganized,
				fetch_online: false,
				stale_rules_only: staleRulesOnly,
				idempotency_key: createUuid()
			});
			rememberLibraryManagementPreviewToken(created.job_id, created.preview_token);
			staleReview = staleRulesOnly ? { jobId: created.job_id, count: staleRulesCount } : null;
			setPreview(created.job_id);
		} catch (error) {
			errorMessage =
				error instanceof Error && error.message
					? error.message
					: 'Could not build an organization preview.';
		}
	}

	async function undoTryFive(): Promise<void> {
		const target = activeTryFive;
		if (!target) return;
		errorMessage = null;
		try {
			const live =
				tryFiveDetail && !['queued', 'running'].includes(tryFiveDetail.state)
					? tryFiveDetail
					: await fetchLibraryManagementOperation(target.jobId);
			const revision = live.operation_row_revision;
			const result = await undoRun.mutateAsync({
				jobId: target.jobId,
				request: {
					expected_operation_row_revision: revision,
					idempotency_key: createUuid(),
					mode: 'direct'
				}
			});
			if (result.status === 'needs_review') {
				mixedUndoTarget = { jobId: target.jobId, revision };
				mixedBlocked = result.blocked_bundles;
				mixedClean = result.clean_bundles;
				mixedUndoOpen = true;
			} else if (result.status === 'preview') {
				rememberLibraryManagementPreviewToken(result.job_id, result.preview_token);
				clearTryFive();
				setPreview(result.job_id);
			} else {
				clearTryFive();
				void overviewQuery.refetch();
			}
		} catch (error) {
			errorMessage =
				error instanceof Error && error.message ? error.message : 'Could not undo that run.';
		}
	}

	async function confirmMixedUndo(cleanOrdinals: number[]): Promise<void> {
		if (!mixedUndoTarget || !cleanOrdinals.length) return;
		try {
			await undoRun.mutateAsync({
				jobId: mixedUndoTarget.jobId,
				request: {
					expected_operation_row_revision: mixedUndoTarget.revision,
					idempotency_key: createUuid(),
					mode: 'direct',
					bundle_ordinals: cleanOrdinals
				}
			});
			mixedUndoOpen = false;
			mixedUndoTarget = null;
			clearTryFive();
			void overviewQuery.refetch();
		} catch (error) {
			toastStore.fromError(error, 'Could not undo clean albums.');
		}
	}

	async function handleReplanFailed(jobId: string): Promise<void> {
		try {
			const created = await replanFailed.mutateAsync({
				jobId,
				request: { idempotency_key: createUuid() }
			});
			rememberLibraryManagementPreviewToken(created.job_id, created.preview_token);
			setPreview(created.job_id);
		} catch (error) {
			errorMessage =
				error instanceof Error && error.message ? error.message : 'Could not re-plan failed files.';
		}
	}
</script>

{#snippet responsive(phone: string, wide: string)}
	{#if phone === wide}{wide}{:else}<span class="sm:hidden">{phone}</span><span
			class="max-sm:hidden"
		>
			{wide}
		</span>{/if}
{/snippet}

{#snippet statusBar(bar: StatusBarView)}
	<div
		class="mt-4 flex flex-wrap items-center gap-x-2.5 gap-y-2 rounded-box border border-line bg-base-200 px-3.5 py-2.5 text-sm"
		role={bar.live ? 'status' : undefined}
	>
		<span class="flex min-w-0 items-center gap-2">
			{#if bar.icon === 'busy'}
				<span class="loading loading-spinner loading-xs shrink-0" aria-hidden="true"></span>
			{:else if bar.icon === 'error' || bar.icon === 'warning'}
				<TriangleAlert
					class="size-4 shrink-0 {bar.icon === 'error' ? 'text-error' : 'text-warning'}"
					aria-hidden="true"
				/>
			{:else if bar.icon === 'success' || bar.icon === 'done'}
				<Check
					class="size-4 shrink-0 {bar.icon === 'success' ? 'text-success' : 'text-muted'}"
					aria-hidden="true"
				/>
			{:else}
				<RefreshCw class="size-4 shrink-0 text-muted" aria-hidden="true" />
			{/if}
			<span class="min-w-0">
				{#if bar.label}<strong>{`${bar.label} `}</strong>{/if}{bar.text}
			</span>
		</span>
		{#each bar.chips ?? [] as chip (chip.label)}
			<StatusChip size="xs" tone={chip.tone}>{chip.label}</StatusChip>
		{/each}
		{#if bar.actions.length > 0}
			<span class="ml-auto flex flex-wrap items-center gap-1.5 max-sm:ml-0">
				{#each bar.actions as action (action.label)}
					{#if action.href}
						<Button variant={action.variant} size="xs" class="max-sm:min-h-11" href={action.href}>
							{action.label}
						</Button>
					{:else}
						<AsyncButton
							variant={action.variant}
							size="xs"
							class="max-sm:min-h-11"
							icon={action.icon}
							disabled={action.disabled}
							pending={action.pending}
							onclick={action.run}
						>
							{action.label}
						</AsyncButton>
					{/if}
				{/each}
			</span>
		{/if}
	</div>
{/snippet}

{#snippet setupCell(cell: SetupCell)}
	<div
		class="relative flex min-h-11 min-w-0 items-center gap-2.5 py-1.5 max-sm:not-first:border-t max-sm:not-first:border-line sm:not-first:border-l sm:not-first:border-line sm:not-first:pl-4 sm:not-last:pr-4"
	>
		<span
			class="min-w-12 shrink-0 font-mono text-[0.6875rem] font-semibold tracking-[0.12em] text-muted uppercase"
		>
			{@render responsive(cell.phoneLabel, cell.label)}
		</span>
		{#if cell.on !== null}
			<StatusChip size="xs" tone={cell.on ? 'success' : 'neutral'}>
				{cell.on ? 'On' : 'Off'}
			</StatusChip>
		{/if}
		<span class="min-w-0 flex-1 truncate text-sm" title={cell.full}>
			{@render responsive(cell.short, cell.text)}
		</span>
		<!-- On a phone or a touch screen the whole row is the link -->
		<a
			class="link link-primary inline-flex shrink-0 items-center gap-0.5 text-xs font-medium no-underline after:rounded-field after:outline-offset-2 hover:underline max-sm:after:absolute max-sm:after:inset-0 max-sm:focus-visible:outline-none max-sm:focus-visible:after:outline-2 max-sm:focus-visible:after:outline-focus pointer-coarse:after:absolute pointer-coarse:after:inset-0 pointer-coarse:focus-visible:outline-none pointer-coarse:focus-visible:after:outline-2 pointer-coarse:focus-visible:after:outline-focus"
			href={withBasePath(cell.href)}
			aria-label={cell.linkName}
		>
			<span class="max-sm:hidden">{cell.link}</span>
			<ChevronRight class="size-4" aria-hidden="true" />
		</a>
	</div>
{/snippet}

<div class="space-y-5">
	<Card variant="bordered" padding="md">
		<!-- The saved setup at a glance, each half a way into Rules -->
		{#if band}
			<div
				class="-mt-1.5 mb-4 grid border-b border-line pb-1.5 {band.kind === 'split'
					? 'sm:grid-cols-2'
					: ''}"
			>
				{#if band.kind === 'split'}
					{@render setupCell(band.cells[0])}
					{@render setupCell(band.cells[1])}
				{:else}
					{@render setupCell(band.cell)}
				{/if}
			</div>
		{:else if settingsQuery.isError}
			<div
				class="-mt-1.5 mb-4 flex min-h-11 items-center justify-between gap-3 border-b border-line pb-1.5 text-sm"
				role="alert"
			>
				<span class="text-muted">Could not load folder setup.</span>
				<Button
					variant="outline"
					size="xs"
					icon={RefreshCw}
					class="max-sm:min-h-11"
					onclick={() => void settingsQuery.refetch()}
				>
					Retry
				</Button>
			</div>
		{:else}
			<div class="-mt-1.5 mb-4 border-b border-line pb-1.5" aria-hidden="true">
				<div class="flex min-h-11 items-center py-1.5">
					<div class="skeleton h-6 w-full rounded-field"></div>
				</div>
				<div class="flex min-h-11 items-center border-t border-line py-1.5 sm:hidden">
					<div class="skeleton h-6 w-full rounded-field"></div>
				</div>
			</div>
		{/if}
		<QueryBoundary query={overviewQuery} what="your library organization status">
			{#snippet loading()}
				<div class="skeleton h-16 w-full rounded-box"></div>
			{/snippet}
			{#snippet children(_loadedOverview)}
				<div class="flex flex-col gap-4 lg:flex-row lg:items-center lg:justify-between">
					<StatRow
						label="Library organization"
						stats={[
							{ label: 'Up to date', value: organizedCount.toLocaleString() },
							{ label: 'To organize', value: waitingCount.toLocaleString(), accent: true },
							{
								label: 'Need your call',
								value: needsCallCount.toLocaleString(),
								href: needsCallCount > 0 && !activePreviewId ? '#organize-needs-call' : undefined
							}
						]}
					/>

					<div class="flex flex-col gap-2 sm:flex-row sm:flex-wrap sm:items-center">
						{#if waitingCount > 5 && !activeTryFive}
							<Button
								variant="outline"
								size="sm"
								class="w-full sm:w-auto"
								disabled={activeJobRunning || !hasScopeRoots}
								title={waitReason}
								loading={directOrganize.isPending && pendingDirectAction === 'try5'}
								onclick={() => (tryFiveConfirmOpen = true)}
							>
								Try it on 5 albums
							</Button>
						{/if}
						<AsyncButton
							variant="outline"
							size="sm"
							class="w-full sm:w-auto"
							disabled={!hasScopeRoots}
							title={hasScopeRoots ? undefined : waitReason}
							pending={createPreview.isPending}
							pendingLabel="Building preview..."
							onclick={() => runReviewFirst()}
						>
							{activePreviewId ? 'Rebuild review' : 'Review changes first'}
						</AsyncButton>
						<Button
							variant="warning"
							size="sm"
							icon={FolderCog}
							class="order-first w-full sm:order-none sm:w-auto"
							disabled={waitingCount === 0 || activeJobRunning || !hasScopeRoots}
							title={waitReason}
							loading={directOrganize.isPending && pendingDirectAction === 'all'}
							onclick={() => (organizeConfirmOpen = true)}
						>
							Organize {waitingCount.toLocaleString()}
							{waitingCount === 1 ? 'album' : 'albums'}
						</Button>
					</div>
				</div>

				<!-- One reserved line: why the run buttons wait -->
				<p class="mt-3 min-h-4 text-xs text-muted" role="status">{waitReason ?? ''}</p>

				{#if runBar}
					{@render statusBar(runBar)}
				{/if}
				{#if staleBar}
					{@render statusBar(staleBar)}
				{/if}
			{/snippet}
		</QueryBoundary>
	</Card>

	<div class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted">
		<div class="flex flex-wrap items-center gap-x-2 gap-y-1">
			<span>This run:</span>
			<strong class="font-medium text-base-content">{scopeLabel}</strong>
			<span>·</span>
			<span>{runRulesLabel}</span>
			{#if includeOrganized}
				<span>·</span>
				<span>Including already organized</span>
			{/if}
		</div>
		<div class="flex items-center gap-2">
			{#if activePreviewId}
				<Button variant="outline" size="xs" icon={X} onclick={() => void workspace?.close()}>
					{staleReviewShown ? 'Close review updates' : 'Close review'}
				</Button>
			{/if}
			<Popover
				label="Change"
				title="Choose scope"
				icon={SlidersHorizontal}
				size="xs"
				count={scopeCount}
				caret
			>
				{#snippet children(close)}
					<div class="space-y-3 p-1">
						<SelectField
							label="Folder"
							options={[
								{ value: '', label: 'Whole library' },
								...folders.map((folder) => ({
									value: folder.id,
									label: folder.enabled ? folder.name : `${folder.name} (left alone)`,
									disabled: !folder.enabled
								}))
							]}
							bind:value={
								() => effectiveRootId,
								(next) => {
									selectedRootId = next;
								}
							}
						/>
						{#if profiles.length > 1}
							<SelectField
								label="Rule set"
								options={[
									{ value: '', label: "Each folder's rules" },
									...profiles.map((profile) => ({ value: profile.id, label: profile.name }))
								]}
								bind:value={selectedProfileId}
							/>
						{/if}
						<ToggleRow
							leading
							label="Include already organized"
							description="Re-check albums already organized with these rules."
							bind:checked={includeOrganized}
						/>
						<div class="flex items-center justify-between pt-1">
							<Button
								variant="ghost"
								size="xs"
								onclick={() => {
									selectedRootId = '';
									selectedProfileId = '';
									includeOrganized = false;
								}}
							>
								Reset
							</Button>
							<Button variant="outline" size="xs" onclick={close}>Done</Button>
						</div>
					</div>
				{/snippet}
			</Popover>
			<Button
				variant="outline"
				size="xs"
				icon={RefreshCw}
				loading={overviewQuery.isFetching}
				onclick={() => void overviewQuery.refetch()}
			>
				Refresh
			</Button>
		</div>
	</div>

	{#if errorMessage}
		<div class="alert alert-error text-sm" role="alert">{errorMessage}</div>
	{/if}

	{#if activePreviewId}
		<PreviewReviewWorkspace
			bind:this={workspace}
			headerClose
			jobId={activePreviewId}
			initialBucket={previewBucket}
			ondiscard={() => setPreview(null)}
			onapplied={() => {
				setPreview(null);
				void overviewQuery.refetch();
			}}
			onrefresh={() => runReviewFirst({ staleRulesOnly: staleReviewShown })}
			scoped={staleReviewShown}
		/>
	{:else}
		<div id="organize-needs-call" class="scroll-mt-20">
			<NeedsCallQueue totalCount={needsCallCount} />
		</div>
	{/if}
</div>

<ConfirmDialog
	bind:open={tryFiveConfirmOpen}
	title="Try organizing 5 albums?"
	message="Organizes 5 ready albums so you can check them in your player first. {usesSentence}{changeKindsLine
		? ` ${changeKindsLine}`
		: ''} You can undo the run here or from Activity until {undoUntil}."
	confirmLabel="Organize 5 albums"
	tone="warning"
	paper
	focusTitle
	pending={directOrganize.isPending}
	onconfirm={runTryFive}
/>

<ConfirmDialog
	bind:open={tryFiveUndoConfirmOpen}
	title="Undo those {albumCount(tryFiveUndoCount)}?"
	message="Moves those files back to their previous paths and restores their earlier tags and artwork."
	confirmLabel="Undo changes"
	tone="warning"
	paper
	focusTitle
	pending={undoRun.isPending}
	onconfirm={undoTryFive}
/>

<ConfirmDialog
	bind:open={organizeConfirmOpen}
	title="Organize {waitingCount.toLocaleString()} {waitingCount === 1 ? 'album' : 'albums'}?"
	message="{usesSentence}{changeKindsLine
		? ` ${changeKindsLine}`
		: ''} Albums that need your call stay untouched. You can undo this from Activity until {undoUntil}."
	confirmLabel="Organize {waitingCount.toLocaleString()} {waitingCount === 1 ? 'album' : 'albums'}"
	tone="warning"
	paper
	focusTitle
	pending={directOrganize.isPending}
	onconfirm={runOrganizeAll}
/>

<MixedUndoSheet
	bind:open={mixedUndoOpen}
	blockedBundles={mixedBlocked}
	cleanBundles={mixedClean}
	pending={undoRun.isPending}
	onconfirm={confirmMixedUndo}
/>

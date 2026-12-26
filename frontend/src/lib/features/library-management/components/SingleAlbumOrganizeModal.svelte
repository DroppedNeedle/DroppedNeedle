<!--
	Compact single-album organize modal for admins: auto-picks the root's
	assigned profile (with a profile switcher when multiple exist), creates
	and polls a single-album preview, shows concise path/tag/artwork/sidecar
	diffs plus warnings and blockers, and applies after a paper confirm using
	the sealed preview token.
-->
<script lang="ts">
	import { onDestroy, untrack } from 'svelte';
	import { useQueryClient } from '@tanstack/svelte-query';
	import {
		AlertTriangle,
		ArrowRight,
		CheckCircle2,
		ChevronRight,
		ExternalLink,
		FileText,
		FolderCog,
		Image as ImageIcon,
		Layers,
		RefreshCw,
		ShieldAlert,
		Tags
	} from 'lucide-svelte';

	import { ApiError } from '$lib/api/errors';
	import { applyEffectsIn, catalogChanged } from '$lib/queries/effects';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';
	import {
		albumCoverRefreshToast,
		createRefreshAlbumCoverMutation,
		type RefreshCoverResult
	} from '$lib/features/library/queries/LibraryMutations.svelte';
	import {
		createApplyLibraryManagementPreviewMutation,
		createDiscardLibraryManagementPreviewMutation,
		createLibraryManagementPreviewMutation,
		createReissueLibraryManagementPreviewMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import {
		forgetLibraryManagementPreviewToken,
		rememberLibraryManagementPreviewToken
	} from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
	import {
		getLibraryManagementOperationQuery,
		getLibraryManagementOperationResultsQuery,
		getLibraryManagementPlanItemsQuery,
		getLibraryManagementPreviewQuery,
		getLibraryManagementSettingsQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import { getLibraryPolicyTreeQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import type {
		LibraryManagementRootOverrides,
		LibraryManagementSettingsResponse
	} from '$lib/features/library-management/queries/types';
	import {
		compactManagementValue,
		isTagLayoutOnlyChange,
		managementArtworkLine,
		managementAudioFormat,
		managementChangeCounts,
		managementDetailSummary,
		managementGeneratedFiles,
		managementPathChanged,
		managementPlanChanges,
		managementPlanTitle,
		managementPlanTrackLabel,
		managementQuantity,
		managementReasonLabel,
		managementScopeCounts,
		managementScrubbedRawTags,
		managementSidecarLine,
		managementSidecars,
		managementStaleBannerDetail,
		managementTagChanges,
		qualifiedManagementReasonLabel,
		TAG_LAYOUT_ONLY_NOTE,
		titleManagementValue,
		undoUntilDate
	} from './LibraryManagementDisplay';
	import { albumBlockers, albumWarningLines, type AlbumBlocker } from './singleAlbumBlockers';

	interface Props {
		open?: boolean;
		albumId: string;
		albumTitle?: string;
		hasMusicBrainzLink?: boolean;
		releaseGroupMbid?: string | null;
		onclose?: () => void;
	}

	interface InitialProfileSelection {
		profileId: string;
		overrides: LibraryManagementRootOverrides | null;
	}

	const TERMINAL_STATES = new Set(['succeeded', 'failed', 'cancelled', 'stopped', 'discarded']);
	const CHANGE_ICONS = {
		path: FolderCog,
		tag: Tags,
		artwork: ImageIcon,
		lyrics: FileText,
		sidecar: Layers
	};

	let {
		open = $bindable(false),
		albumId,
		albumTitle = '',
		hasMusicBrainzLink = true,
		releaseGroupMbid = null,
		onclose
	}: Props = $props();

	const queryClient = useQueryClient();

	const settingsQuery = getLibraryManagementSettingsQuery(
		() => authStore.user?.id,
		() => open
	);
	const policyTreeQuery = getLibraryPolicyTreeQuery(() => open);

	const createPreview = createLibraryManagementPreviewMutation({ silent: true });
	const discardPreview = createDiscardLibraryManagementPreviewMutation();
	const applyPreview = createApplyLibraryManagementPreviewMutation({ silent: true });
	const reissuePreview = createReissueLibraryManagementPreviewMutation();
	const refreshCover = createRefreshAlbumCoverMutation();

	let selectedProfileId = $state('');
	let initialSelection = $state<InitialProfileSelection | null>(null);
	let initializedFor = $state('');
	let lastRequestedProfileId = $state('');
	let previewJobId = $state<string | null>(null);
	let previewToken = $state<string | null>(null);
	let applyJobId = $state<string | null>(null);
	let createError = $state<string | null>(null);
	let confirmOpen = $state(false);
	// The files the apply writes; the run's own counts are albums.
	let appliedFileCount = $state<number | null>(null);
	let refreshError = $state<string | null>(null);
	let lastRefresh = $state<RefreshCoverResult | null>(null);
	let keepPreviewOnClose = $state(false);
	let appliedRefreshedFor = $state('');
	let requestGeneration = 0;

	const previewQuery = getLibraryManagementPreviewQuery(
		() => authStore.user?.id,
		() => (open ? previewJobId : null)
	);
	const preview = $derived(
		previewJobId && previewQuery.data?.job_id === previewJobId ? previewQuery.data : null
	);
	const previewReadyForItems = $derived(Boolean(preview && preview.state === 'ready'));
	const itemsQuery = getLibraryManagementPlanItemsQuery(
		() => authStore.user?.id,
		() => (open && previewReadyForItems ? previewJobId : null),
		() => ({ limit: 100 })
	);
	const operationQuery = getLibraryManagementOperationQuery(
		() => authStore.user?.id,
		() => (open ? applyJobId : null)
	);
	const operation = $derived(
		applyJobId && operationQuery.data?.job_id === applyJobId ? operationQuery.data : null
	);

	const settings = $derived(settingsQuery.data ?? null);
	const policyTree = $derived(policyTreeQuery.data ?? null);
	const items = $derived(itemsQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const profileOptions = $derived(
		(settings?.profiles ?? []).map((profile) => ({
			value: profile.id,
			label: profile.name
		}))
	);
	const selectedProfile = $derived(
		settings?.profiles.find((profile) => profile.id === selectedProfileId) ?? null
	);
	const effectiveOverrides = $derived(
		initialSelection && selectedProfileId === initialSelection.profileId
			? initialSelection.overrides
			: null
	);
	const artworkEnabled = $derived(
		Boolean(
			selectedProfile &&
			((effectiveOverrides?.embedded_artwork_enabled ?? selectedProfile.artwork.embedded_enabled) ||
				(effectiveOverrides?.external_artwork_enabled ?? selectedProfile.artwork.external_enabled))
		)
	);
	const activeProfileName = $derived(selectedProfile?.name ?? preview?.profile_name ?? '');

	const scopeCounts = $derived(managementScopeCounts(preview?.summary));
	const writableChangeCount = $derived(scopeCounts.changing);
	const changeCounts = $derived(managementChangeCounts(preview?.summary));
	const confirmFiles = $derived(managementQuantity(writableChangeCount, 'file'));
	const confirmMessage = $derived.by(() => {
		const kinds = changeCounts.map((change) => change.label).join(', ');
		const until = undoUntilDate(settings?.undo_retention_days ?? 90);
		return `${confirmFiles}${kinds ? `: ${kinds}` : ''}. You can undo this from Activity until ${until}.`;
	});
	const blockedCount = $derived(
		(preview?.summary.blocked_count ?? 0) + (preview?.summary.stale_count ?? 0)
	);
	const alreadyOrganized = $derived(
		Boolean(
			preview &&
			preview.state === 'ready' &&
			!preview.stale &&
			!preview.expired &&
			writableChangeCount === 0 &&
			blockedCount === 0
		)
	);
	const showRefreshCover = $derived(
		Boolean(
			artworkEnabled &&
			hasMusicBrainzLink &&
			preview &&
			preview.state === 'ready' &&
			!preview.stale &&
			!preview.expired &&
			!applyJobId
		)
	);
	const localArtKeptAfterRefresh = $derived(
		Boolean(
			lastRefresh?.outcome === 'found' &&
			preview &&
			preview.state === 'ready' &&
			!preview.stale &&
			!preview.expired &&
			!applyJobId &&
			preview.summary.artwork_change_count === 0 &&
			(alreadyOrganized || writableChangeCount > 0) &&
			lastRefresh.has_local_art &&
			lastRefresh.prefer_local_cover_art &&
			selectedProfile &&
			!selectedProfile.artwork.use_edition_cover
		)
	);
	const previewBusy = $derived(
		Boolean(
			createPreview.isPending ||
			(previewJobId && (!preview || ['queued', 'running', 'paused'].includes(preview.state)))
		)
	);
	const showApplyAction = $derived(
		Boolean(
			preview &&
			preview.ready_for_confirmation &&
			!preview.stale &&
			!preview.expired &&
			writableChangeCount > 0 &&
			previewToken &&
			!applyJobId
		)
	);
	const canApply = $derived(Boolean(showApplyAction && !refreshCover.isPending));
	const operationTerminal = $derived(Boolean(operation && TERMINAL_STATES.has(operation.state)));
	const applyingInFlight = $derived(Boolean(applyJobId && !operationTerminal));
	const effectiveAppliedFileCount = $derived(
		appliedFileCount ?? managementScopeCounts(operation?.summary).changing
	);
	// A run that failed files reads its first page of results for the files' own reasons.
	const failuresWanted = $derived(
		Boolean(
			open &&
			operationTerminal &&
			(operation?.state === 'failed' || (operation?.failed_count ?? 0) > 0)
		)
	);
	const resultsQuery = getLibraryManagementOperationResultsQuery(
		() => authStore.user?.id,
		() => (failuresWanted ? applyJobId : null),
		() => 100,
		() => operation?.state ?? null
	);
	// Nothing is said while the files' own reasons load, so the line never swaps.
	const failuresLoading = $derived(failuresWanted && resultsQuery.isPending);
	const failureMessages = $derived.by((): string[] => {
		if (failuresLoading) return [];
		const list: string[] = [];
		for (const result of resultsQuery.data?.pages[0]?.items ?? []) {
			const message = result.failure_reason?.message?.trim();
			if (message && !list.includes(message)) list.push(message);
		}
		if (list.length > 0) return list;
		const fallback =
			operation?.terminal_reason?.message ??
			(operation?.terminal_code ? managementReasonLabel(operation.terminal_code) : null);
		return fallback ? [fallback] : [];
	});

	function resolveInitialProfile(
		currentSettings: LibraryManagementSettingsResponse,
		roots: ReadonlyArray<{ id: string }>
	): InitialProfileSelection {
		const fallbackId = currentSettings.default_profile_id || currentSettings.profiles[0]?.id || '';
		const resolveId = (candidate: string | null | undefined): string =>
			candidate && currentSettings.profiles.some((profile) => profile.id === candidate)
				? candidate
				: fallbackId;

		if (roots.length === 1) {
			const assignment = currentSettings.root_assignments.find(
				(entry) => entry.root_id === roots[0].id
			);
			if (assignment) {
				return {
					profileId: resolveId(assignment.profile_id),
					overrides: assignment.overrides ?? null
				};
			}
			return { profileId: fallbackId, overrides: null };
		}

		if (roots.length > 1) {
			const assignments = roots.map((root) =>
				currentSettings.root_assignments.find((entry) => entry.root_id === root.id)
			);
			const first = assignments[0];
			if (first && assignments.every((entry) => Boolean(entry))) {
				const firstOverrides = JSON.stringify(first.overrides ?? null);
				const allUniform = assignments.every(
					(entry) =>
						entry?.profile_id === first.profile_id &&
						JSON.stringify(entry.overrides ?? null) === firstOverrides
				);
				if (allUniform) {
					return {
						profileId: resolveId(first.profile_id),
						overrides: first.overrides ?? null
					};
				}
			}
		}

		return { profileId: fallbackId, overrides: null };
	}

	function discardActivePreview(): void {
		const jobId = previewJobId;
		if (!jobId || applyJobId || keepPreviewOnClose) return;
		forgetLibraryManagementPreviewToken(jobId);
		const currentState = previewQuery.data?.job_id === jobId ? previewQuery.data.state : null;
		if (currentState && TERMINAL_STATES.has(currentState)) return;
		const rowRevision =
			previewQuery.data?.job_id === jobId ? previewQuery.data.operation_row_revision : 1;
		discardPreview.mutate({
			jobId,
			request: { expected_operation_row_revision: rowRevision },
			silent: true
		});
	}

	function resetState(): void {
		selectedProfileId = '';
		initialSelection = null;
		initializedFor = '';
		lastRequestedProfileId = '';
		previewJobId = null;
		previewToken = null;
		applyJobId = null;
		createError = null;
		confirmOpen = false;
		appliedFileCount = null;
		refreshError = null;
		lastRefresh = null;
		keepPreviewOnClose = false;
		appliedRefreshedFor = '';
		requestGeneration += 1;
	}

	async function startPreview(
		profileIdToUse: string,
		overrides: LibraryManagementRootOverrides | null
	): Promise<void> {
		const currentSettings = settingsQuery.data;
		const currentTree = policyTreeQuery.data;
		if (!currentSettings || !currentTree || !albumId || !profileIdToUse) return;
		const gen = ++requestGeneration;
		createError = null;
		confirmOpen = false;
		previewJobId = null;
		previewToken = null;
		applyJobId = null;
		try {
			const handle = await createPreview.mutateAsync({
				selection: { kind: 'albums', ids: [albumId] },
				profile_id: profileIdToUse,
				expected_settings_revision: currentSettings.settings_revision,
				expected_policy_revision: currentTree.policy_revision,
				idempotency_key: createUuid(),
				target_root_id: null,
				overrides,
				include_organized: false,
				// Apply writes this exact plan and looks nothing up itself.
				fetch_online: true
			});
			if (gen !== requestGeneration || !open) return;
			rememberLibraryManagementPreviewToken(handle.job_id, handle.preview_token);
			previewJobId = handle.job_id;
			previewToken = handle.preview_token;
		} catch (cause) {
			if (gen !== requestGeneration || !open) return;
			createError =
				cause instanceof Error && cause.message
					? cause.message
					: 'Could not create organization preview.';
		}
	}

	let wasOpen = false;
	$effect(() => {
		const isOpen = open;
		if (isOpen && !wasOpen) {
			untrack(resetState);
		} else if (!isOpen && wasOpen) {
			untrack(() => {
				requestGeneration += 1;
				confirmOpen = false;
				discardActivePreview();
			});
		}
		wasOpen = isOpen;
	});

	// Auto-select profile and queue the initial preview once settings and roots load.
	$effect(() => {
		if (!open || !albumId || !settings || !policyTree) return;
		if (initializedFor === albumId) return;
		untrack(() => {
			initializedFor = albumId;
			const resolved = resolveInitialProfile(settings, policyTree.roots);
			initialSelection = resolved;
			selectedProfileId = resolved.profileId;
			lastRequestedProfileId = resolved.profileId;
			if (resolved.profileId) {
				void startPreview(resolved.profileId, resolved.overrides);
			}
		});
	});

	// Switching profiles discards the previous unapplied preview and starts a fresh one.
	$effect(() => {
		const nextProfileId = selectedProfileId;
		if (
			!open ||
			!albumId ||
			initializedFor !== albumId ||
			!nextProfileId ||
			nextProfileId === lastRequestedProfileId ||
			applyJobId
		) {
			return;
		}
		untrack(() => {
			discardActivePreview();
			lastRefresh = null;
			refreshError = null;
			lastRequestedProfileId = nextProfileId;
			const overrides =
				initialSelection && nextProfileId === initialSelection.profileId
					? initialSelection.overrides
					: null;
			void startPreview(nextProfileId, overrides);
		});
	});

	// Refresh catalog queries once the apply operation completes so the album page updates.
	$effect(() => {
		const jobId = applyJobId;
		if (!jobId || operation?.state !== 'succeeded' || appliedRefreshedFor === jobId) return;
		appliedRefreshedFor = jobId;
		void applyEffectsIn(queryClient, [catalogChanged(authStore.user?.id)]);
	});

	onDestroy(() => {
		requestGeneration += 1;
		discardActivePreview();
	});

	async function replanPreview(preserveRefresh = false): Promise<void> {
		if (!selectedProfileId || Boolean(applyJobId)) return;
		if (!preserveRefresh) {
			lastRefresh = null;
			refreshError = null;
		}
		discardActivePreview();
		const overrides =
			initialSelection && selectedProfileId === initialSelection.profileId
				? initialSelection.overrides
				: null;
		await startPreview(selectedProfileId, overrides);
	}

	async function retryPreview(): Promise<void> {
		await replanPreview(false);
	}

	async function handleRefreshCover(): Promise<void> {
		if (
			!albumId ||
			!selectedProfileId ||
			refreshCover.isPending ||
			applyPreview.isPending ||
			Boolean(applyJobId)
		) {
			return;
		}
		const gen = ++requestGeneration;
		refreshError = null;
		lastRefresh = null;
		try {
			const result = await refreshCover.mutateAsync({
				localAlbumId: albumId,
				bustMbids: releaseGroupMbid ? [releaseGroupMbid] : undefined
			});
			if (gen !== requestGeneration || !open || Boolean(applyJobId)) return;
			lastRefresh = result;
			if (result.outcome !== 'found') {
				toastStore.show(albumCoverRefreshToast(result));
				return;
			}
			if (gen !== requestGeneration || !open || Boolean(applyJobId)) return;
			await replanPreview(true);
		} catch (cause) {
			if (gen !== requestGeneration || !open || Boolean(applyJobId)) return;
			refreshError =
				cause instanceof Error && cause.message
					? cause.message
					: 'Could not refresh cover from Cover Art Archive.';
		}
	}

	async function applyChanges(): Promise<void> {
		if (!preview || !previewJobId || !previewToken || !canApply) return;
		requestGeneration += 1;
		const jobId = previewJobId;
		const idempotencyKey = createUuid();
		const send = (token: string) =>
			applyPreview.mutateAsync({
				jobId,
				request: {
					preview_token: token,
					expected_operation_row_revision: preview.operation_row_revision,
					idempotency_key: idempotencyKey,
					confirmation: true
				}
			});
		try {
			let started: Awaited<ReturnType<typeof send>>;
			try {
				started = await send(previewToken);
			} catch (cause) {
				if (!(cause instanceof ApiError && cause.code === 'PREVIEW_TOKEN_INVALID')) throw cause;
				const reissued = await reissuePreview.mutateAsync({ jobId, silent: true });
				previewToken = reissued.preview_token;
				rememberLibraryManagementPreviewToken(jobId, reissued.preview_token);
				started = await send(reissued.preview_token);
			}
			keepPreviewOnClose = true;
			forgetLibraryManagementPreviewToken(jobId);
			appliedFileCount = writableChangeCount;
			applyJobId = started.id;
		} catch (cause) {
			// The confirm stays open and shows this.
			throw new Error(
				cause instanceof Error && cause.message
					? cause.message
					: 'Could not apply these organization changes.',
				{ cause }
			);
		}
	}

	function handleOpenFullPreview(): void {
		keepPreviewOnClose = true;
		open = false;
		onclose?.();
	}

	function closeModal(): void {
		open = false;
		onclose?.();
	}

	const changedItems = $derived(
		items.filter((item) => {
			if (item.eligibility !== 'eligible' && item.eligibility !== 'warning') return false;
			return (
				managementPlanChanges(item).length > 0 ||
				managementGeneratedFiles(item).length > 0 ||
				managementScrubbedRawTags(item).length > 0
			);
		})
	);

	const dedupedWarnings = $derived(albumWarningLines(items));

	const blockers = $derived(albumBlockers(items));
	// Before the files load, the summary's reason codes say what stops the album.
	const blockerGroups = $derived.by((): AlbumBlocker[] => {
		if (blockers.groups.length > 0 || blockedCount === 0 || !preview) return blockers.groups;
		return Object.keys(preview.summary.reasons).map((code) => ({
			key: `summary:${code}`,
			code,
			label: qualifiedManagementReasonLabel(code),
			message: null,
			action: null,
			paths: []
		}));
	});
	const stopCount = $derived(blockers.primaryCount || blockedCount);

	const fullPreviewHref = $derived(
		previewJobId
			? withBasePath(`/library/management/previews/${encodeURIComponent(previewJobId)}`)
			: null
	);
	const operationHref = $derived(
		applyJobId
			? withBasePath(`/library/management/operations/${encodeURIComponent(applyJobId)}`)
			: null
	);
	const historyHref = withBasePath('/library/management?tab=activity');
	const managementSettingsHref = withBasePath('/library/management?tab=rules');
</script>

{#snippet blockerPaths(paths: string[])}
	{#if paths.length > 0}
		<ul class="mt-1.5 min-w-0 font-mono text-xs break-words text-muted [overflow-wrap:anywhere]">
			{#each paths as path (path)}
				<li>{path}</li>
			{/each}
		</ul>
	{/if}
{/snippet}

<Modal
	bind:open
	title={albumTitle ? `Organize "${albumTitle}"` : 'Organize album'}
	description="Preview tag, artwork, sidecar, and path changes for this album before writing."
	size="lg"
	icon={FolderCog}
	closeButton
	focusTitle
	dismissible={!applyPreview.isPending}
	{onclose}
>
	<div class="space-y-4">
		{#if settingsQuery.isLoading || policyTreeQuery.isLoading}
			<div class="space-y-2" role="status" aria-label="Loading organization settings">
				<div class="skeleton h-10 w-full rounded-box"></div>
				<div class="skeleton h-24 w-full rounded-box"></div>
			</div>
		{:else if settingsQuery.isError || policyTreeQuery.isError}
			<div class="alert alert-error text-sm" role="alert">
				<span>Could not load Library Management settings.</span>
				<Button
					variant="ghost"
					size="xs"
					onclick={() => {
						void settingsQuery.refetch();
						void policyTreeQuery.refetch();
					}}
				>
					Retry
				</Button>
			</div>
		{:else if settings && settings.profiles.length === 0}
			<div class="alert alert-warning text-sm" role="status">
				<span>No rule set is set up yet.</span>
				<a class="link font-medium" href={managementSettingsHref} onclick={closeModal}>
					Library Management
				</a>
			</div>
		{:else}
			{#if profileOptions.length > 1}
				<SelectField
					label="Rule set"
					size="sm"
					options={profileOptions}
					disabled={createPreview.isPending || Boolean(applyJobId)}
					bind:value={selectedProfileId}
				/>
			{:else if activeProfileName}
				<p class="text-xs text-muted">
					Rule set: <span class="font-medium text-base-content">{activeProfileName}</span>
				</p>
			{/if}

			{#if applyJobId}
				{#if applyingInFlight}
					<div
						class="flex items-center gap-3 rounded-box border border-base-content/10 bg-base-200/60 p-4"
						role="status"
					>
						<span class="loading loading-spinner loading-sm shrink-0" aria-hidden="true"></span>
						<div class="min-w-0 flex-1 text-sm">
							<p class="font-semibold">Applying changes...</p>
							{#if operation && operation.expected_work_count > 1}
								<p class="text-xs text-muted">
									{operation.completed_count} of {operation.expected_work_count} albums processed
								</p>
							{:else if effectiveAppliedFileCount > 0}
								<p class="text-xs text-muted">
									Updating {managementQuantity(effectiveAppliedFileCount, 'file')}...
								</p>
							{/if}
						</div>
						{#if operationHref}
							<a class="link text-xs shrink-0" href={operationHref} onclick={closeModal}>
								View run
							</a>
						{/if}
					</div>
				{:else if operation?.state === 'succeeded'}
					<div class="rounded-box border border-success/30 bg-success/10 p-4" role="status">
						<div class="flex items-start gap-3">
							<CheckCircle2 class="mt-0.5 h-5 w-5 shrink-0 text-success" aria-hidden="true" />
							<div class="min-w-0 flex-1 space-y-2 text-sm">
								<p class="font-semibold">Organized</p>
								<p class="text-xs text-muted">
									{operation.failed_count > 0
										? 'Some files were not updated.'
										: effectiveAppliedFileCount > 0
											? `${managementQuantity(effectiveAppliedFileCount, 'file')} updated.`
											: 'Changes finished.'}
								</p>
								{#if operation.failed_count > 0 && failureMessages[0]}
									<p class="text-xs break-words [overflow-wrap:anywhere]">{failureMessages[0]}</p>
								{/if}
								<div class="flex flex-wrap items-center gap-3 text-xs">
									{#if operationHref}
										<a class="link font-medium" href={operationHref} onclick={closeModal}>
											View run
										</a>
									{/if}
									<a class="link font-medium" href={historyHref} onclick={closeModal}> Activity </a>
								</div>
							</div>
						</div>
					</div>
				{:else if operation}
					<div class="rounded-box border border-error bg-base-200 p-3 text-sm" role="alert">
						<div class="flex items-start gap-2.5">
							<ShieldAlert class="mt-0.5 size-4.5 shrink-0 text-error" aria-hidden="true" />
							<div class="min-w-0 flex-1 space-y-1">
								<p class="font-semibold">
									{operation.state === 'stopped'
										? 'Organizing stopped'
										: operation.state === 'failed'
											? 'Organizing failed'
											: 'Organizing was cancelled'}
								</p>
								{#if failuresLoading}
									<p class="text-xs text-muted">Reading which files failed...</p>
								{/if}
								{#each failureMessages as message (message)}
									<p class="break-words [overflow-wrap:anywhere]">{message}</p>
								{/each}
								<div class="flex flex-wrap items-center gap-3.5 pt-1 text-xs">
									{#if operationHref}
										<a class="link font-medium" href={operationHref} onclick={closeModal}>
											View run
										</a>
									{/if}
									<a class="link font-medium" href={historyHref} onclick={closeModal}> Activity </a>
								</div>
							</div>
						</div>
					</div>
				{/if}
			{:else if createError}
				<div class="alert alert-error items-start text-sm" role="alert">
					<ShieldAlert class="mt-0.5 h-5 w-5 shrink-0" aria-hidden="true" />
					<span class="flex-1">{createError}</span>
					<Button variant="ghost" size="xs" icon={RefreshCw} onclick={() => void retryPreview()}>
						Retry
					</Button>
				</div>
			{:else if previewBusy}
				<div
					class="flex items-center gap-3 rounded-box border border-base-content/10 bg-base-200/60 p-4 text-sm"
					role="status"
				>
					<span class="loading loading-spinner loading-sm shrink-0" aria-hidden="true"></span>
					<span>Planning changes for this album...</span>
				</div>
			{:else if previewQuery.isError}
				<div class="alert alert-error items-start text-sm" role="alert">
					<span class="flex-1">Could not load this preview.</span>
					<Button variant="ghost" size="xs" icon={RefreshCw} onclick={() => void retryPreview()}>
						Retry
					</Button>
				</div>
			{:else if preview}
				{#if preview.stale || preview.expired}
					<div class="alert alert-error items-start text-sm" role="alert">
						<ShieldAlert class="mt-0.5 h-5 w-5 shrink-0" aria-hidden="true" />
						<div class="min-w-0 flex-1 space-y-1">
							<p class="font-semibold">This preview can no longer be applied.</p>
							<p class="text-xs">
								{preview.expired
									? 'The preview expired. Refresh to plan again.'
									: managementStaleBannerDetail(preview)}
							</p>
						</div>
						<Button variant="ghost" size="xs" icon={RefreshCw} onclick={() => void retryPreview()}>
							Refresh
						</Button>
					</div>
				{:else if preview.state === 'failed'}
					<div class="alert alert-error items-start text-sm" role="alert">
						<ShieldAlert class="mt-0.5 h-5 w-5 shrink-0" aria-hidden="true" />
						<div class="min-w-0 flex-1">
							<p class="font-semibold">Preview planning failed.</p>
							{#if preview.terminal_code}
								<p class="text-xs">{managementReasonLabel(preview.terminal_code)}</p>
							{/if}
						</div>
						<Button variant="ghost" size="xs" icon={RefreshCw} onclick={() => void retryPreview()}>
							Retry
						</Button>
					</div>
				{:else if alreadyOrganized}
					<div
						class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-success/25 bg-success/10 p-4 text-sm sm:flex-nowrap"
						role="status"
					>
						<div class="flex min-w-0 items-center gap-3">
							<CheckCircle2 class="h-5 w-5 shrink-0 text-success" aria-hidden="true" />
							<div class="min-w-0">
								<p class="font-semibold">Already organized</p>
								<p class="text-xs text-muted">
									All {managementQuantity(preview.summary.item_count, 'file')} already match this rule
									set.
								</p>
							</div>
						</div>
						{#if showRefreshCover}
							<AsyncButton
								variant="outline"
								size="sm"
								icon={RefreshCw}
								pending={refreshCover.isPending}
								pendingLabel="Refreshing..."
								onclick={handleRefreshCover}
							>
								Refresh cover
							</AsyncButton>
						{/if}
					</div>
					{#if localArtKeptAfterRefresh}
						<div
							class="flex flex-wrap items-center justify-between gap-2 rounded-box border border-info/30 bg-info/10 px-4 py-2.5 text-xs"
							role="status"
						>
							<span>Archive cover fetched, but this rule set keeps existing local art.</span>
							<a
								class="link shrink-0 font-medium"
								href={managementSettingsHref}
								onclick={closeModal}
							>
								Rules
							</a>
						</div>
					{/if}
				{:else}
					<div
						class="flex flex-wrap items-center justify-between gap-2"
						aria-label="Change summary"
					>
						<div class="flex flex-wrap items-center gap-2">
							<StatusChip size="sm" tone={writableChangeCount > 0 ? 'action' : 'neutral'}>
								{managementQuantity(writableChangeCount, 'file')} to update
							</StatusChip>
							{#each changeCounts as change (change.kind)}
								<StatusChip size="sm" icon={CHANGE_ICONS[change.kind]}>{change.label}</StatusChip>
							{/each}
						</div>
						{#if showRefreshCover && writableChangeCount > 0 && preview.summary.artwork_change_count === 0}
							<AsyncButton
								variant="outline"
								size="sm"
								icon={RefreshCw}
								pending={refreshCover.isPending}
								pendingLabel="Refreshing..."
								onclick={handleRefreshCover}
							>
								Refresh cover
							</AsyncButton>
						{/if}
					</div>
					{#if localArtKeptAfterRefresh}
						<div
							class="flex flex-wrap items-center justify-between gap-2 rounded-box border border-info/30 bg-info/10 px-4 py-2.5 text-xs"
							role="status"
						>
							<span>Archive cover fetched, but this rule set keeps existing local art.</span>
							<a
								class="link shrink-0 font-medium"
								href={managementSettingsHref}
								onclick={closeModal}
							>
								Rules
							</a>
						</div>
					{/if}

					{#if dedupedWarnings.length > 0}
						<div class="alert alert-warning items-start text-sm" role="status">
							<AlertTriangle class="mt-0.5 h-5 w-5 shrink-0" aria-hidden="true" />
							<ul class="min-w-0 flex-1 space-y-1">
								{#each dedupedWarnings as warning (warning)}
									<li>{warning}</li>
								{/each}
							</ul>
						</div>
					{/if}

					{#if blockerGroups.length > 0}
						<div class="rounded-box border border-warning bg-base-200 p-3 text-sm" role="status">
							<div class="flex items-start gap-2.5">
								<ShieldAlert class="mt-0.5 size-4.5 shrink-0 text-warning" aria-hidden="true" />
								<div class="min-w-0">
									<p class="font-semibold">
										{managementQuantity(stopCount, 'file')}
										{stopCount === 1 ? 'stops' : 'stop'} this album
									</p>
									{#if blockers.waitingCount > 0}
										<p class="text-xs text-muted">
											{blockers.waitingCount === 1
												? 'The other file waits with it.'
												: `The other ${blockers.waitingCount.toLocaleString()} files wait with it.`}
										</p>
									{/if}
								</div>
							</div>
							<ul>
								{#each blockerGroups as blocker (blocker.key)}
									<li class="mt-2.5 border-t border-line pt-2.5 sm:pl-7">
										<p class="font-semibold">{blocker.label}</p>
										{#if blocker.message}
											<p class="mt-0.5 text-xs break-words [overflow-wrap:anywhere]">
												{blocker.message}
											</p>
										{/if}
										{@render blockerPaths(blocker.paths.slice(0, 3))}
										{#if blocker.paths.length > 3}
											<details class="mt-1 text-xs text-muted">
												<summary class="cursor-pointer font-semibold text-base-content">
													and {managementQuantity(
														blocker.paths.length - 3,
														'more file',
														'more files'
													)}
												</summary>
												{@render blockerPaths(blocker.paths.slice(3))}
											</details>
										{/if}
										{#if blocker.action}
											<p class="mt-1 text-xs text-muted">{blocker.action}</p>
										{/if}
									</li>
								{/each}
							</ul>
							<div class="mt-2.5 flex flex-wrap items-center gap-3.5 text-xs sm:pl-7">
								{#if fullPreviewHref}
									<a
										class="link inline-flex items-center gap-0.5 font-medium"
										href={fullPreviewHref}
										onclick={handleOpenFullPreview}
									>
										Full preview <ChevronRight class="size-3.5" aria-hidden="true" />
									</a>
								{/if}
								<a
									class="link inline-flex items-center gap-0.5 font-medium"
									href={managementSettingsHref}
									onclick={closeModal}
								>
									Rules <ChevronRight class="size-3.5" aria-hidden="true" />
								</a>
							</div>
						</div>
					{/if}

					{#if itemsQuery.isLoading}
						<div class="space-y-2" role="status" aria-label="Loading file changes">
							<div class="skeleton h-14 w-full rounded-box"></div>
							<div class="skeleton h-14 w-full rounded-box"></div>
						</div>
					{:else if itemsQuery.isError}
						<div class="alert alert-error text-sm" role="alert">
							Could not load the planned file diffs.
						</div>
					{:else if changedItems.length > 0}
						<ul class="max-h-80 space-y-2 overflow-y-auto pr-1" aria-label="Planned file changes">
							{#each changedItems as item (item.ordinal)}
								{@const pathChanges = managementPathChanged(item)}
								{@const tagDiffs = managementTagChanges(item)}
								{@const scrubbed = managementScrubbedRawTags(item)}
								{@const sidecars = managementSidecars(item)}
								{@const generated = managementGeneratedFiles(item)}
								{@const hasDetails =
									tagDiffs.length > 0 ||
									scrubbed.length > 0 ||
									item.artwork_choices.length > 0 ||
									sidecars.length > 0 ||
									generated.length > 0}
								<li class="rounded-box border border-base-content/10 bg-base-200/40 p-3 text-sm">
									<div class="flex items-center justify-between gap-2">
										<div class="flex min-w-0 items-center gap-2">
											<span class="font-mono text-xs text-muted">
												{managementPlanTrackLabel(item)}
											</span>
											<strong class="truncate">{managementPlanTitle(item)}</strong>
										</div>
										<span class="badge badge-ghost badge-xs shrink-0 font-mono">
											{managementAudioFormat(item).toUpperCase()}
										</span>
									</div>

									{#if pathChanges}
										<div class="mt-1.5 space-y-0.5 font-mono text-xs break-all">
											<div class="text-muted">{item.source_relative_path ?? 'No path'}</div>
											<div class="flex items-start gap-1.5 font-medium text-base-content">
												<ArrowRight class="mt-0.5 h-3 w-3 shrink-0 text-muted" aria-hidden="true" />
												<span>{item.destination_relative_path}</span>
											</div>
										</div>
									{:else}
										<p class="mt-1 text-xs text-muted">Path unchanged</p>
									{/if}

									{#if isTagLayoutOnlyChange(item)}
										<p class="mt-1 text-xs text-muted">{TAG_LAYOUT_ONLY_NOTE}</p>
									{/if}

									{#if hasDetails}
										<details class="mt-2">
											<summary
												class="cursor-pointer text-xs font-medium text-muted hover:text-base-content"
											>
												{managementDetailSummary(item)}
											</summary>
											<div class="mt-2 space-y-2 border-t border-base-content/10 pt-2 text-xs">
												{#if tagDiffs.length > 0}
													<dl class="grid grid-cols-[minmax(0,8rem)_minmax(0,1fr)] gap-x-2 gap-y-1">
														{#each tagDiffs as diff (`${diff.name}:${diff.operation}`)}
															{@const beforeValue = compactManagementValue(diff.before)}
															{@const afterValue = compactManagementValue(diff.after)}
															<dt class="truncate text-muted">
																{titleManagementValue(diff.name)}
															</dt>
															<dd class="min-w-0 break-words">
																<span
																	class="text-muted line-through"
																	title={beforeValue.full !== beforeValue.display
																		? beforeValue.full
																		: undefined}
																>
																	{beforeValue.display}
																</span>
																<span aria-hidden="true"> -&gt; </span>
																<span
																	class="font-medium"
																	title={afterValue.full !== afterValue.display
																		? afterValue.full
																		: undefined}
																>
																	{afterValue.display}
																</span>
															</dd>
														{/each}
													</dl>
												{/if}
												{#if scrubbed.length > 0}
													<ul class="space-y-0.5 text-muted">
														{#each scrubbed as tag (`${tag.key}:${tag.sha256 ?? ''}`)}
															<li>Remove tag: <code class="font-mono">{tag.key}</code></li>
														{/each}
													</ul>
												{/if}
												{#if item.artwork_choices.length > 0}
													<ul class="space-y-0.5">
														{#each item.artwork_choices as choice, index (index)}
															<li class="text-muted">{managementArtworkLine(choice)}</li>
														{/each}
													</ul>
												{/if}
												{#if sidecars.length > 0 || generated.length > 0}
													<ul class="space-y-0.5 font-mono text-muted">
														{#each sidecars as sidecar, index (index)}
															<li class="break-all">{managementSidecarLine(sidecar)}</li>
														{/each}
														{#each generated as file, index (index)}
															<li class="break-all">
																Write {titleManagementValue(file.kind)}: {file.path}
															</li>
														{/each}
													</ul>
												{/if}
											</div>
										</details>
									{/if}
								</li>
							{/each}
						</ul>
						{#if itemsQuery.hasNextPage}
							<Button
								variant="ghost"
								size="xs"
								class="w-full"
								loading={itemsQuery.isFetchingNextPage}
								onclick={() => void itemsQuery.fetchNextPage()}
							>
								Load more files
							</Button>
						{/if}
					{/if}
				{/if}
			{/if}

			{#if refreshError}
				<div class="alert alert-error text-sm" role="alert">
					<span>{refreshError}</span>
				</div>
			{/if}
		{/if}
	</div>

	{#snippet actions()}
		<div class="flex w-full flex-wrap items-center justify-between gap-2">
			<div>
				{#if fullPreviewHref && !applyJobId}
					<a
						class="link inline-flex items-center gap-1 text-xs text-muted hover:text-base-content"
						href={fullPreviewHref}
						onclick={handleOpenFullPreview}
					>
						Full preview
						<ExternalLink class="h-3.5 w-3.5" aria-hidden="true" />
					</a>
				{/if}
			</div>
			<div class="flex items-center gap-2">
				<Button variant="ghost" disabled={applyPreview.isPending} onclick={closeModal}>
					{applyJobId && operationTerminal ? 'Done' : 'Close'}
				</Button>
				{#if showApplyAction}
					<Button variant="warning" disabled={!canApply} onclick={() => (confirmOpen = true)}>
						Apply changes
					</Button>
				{/if}
			</div>
		</div>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={confirmOpen}
	title={albumTitle ? `Organize "${albumTitle}"?` : 'Organize this album?'}
	message={confirmMessage}
	confirmLabel={`Organize ${confirmFiles}`}
	cancelLabel="Cancel"
	tone="warning"
	paper
	focusTitle
	pending={applyPreview.isPending}
	onconfirm={applyChanges}
/>

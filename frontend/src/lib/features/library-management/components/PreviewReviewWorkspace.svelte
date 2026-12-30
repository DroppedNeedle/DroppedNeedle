<script lang="ts">
	import type { Component } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { ChevronDown, Filter, Search, TriangleAlert } from 'lucide-svelte';

	import type { AlbumView } from '$lib/features/library/queries/types';
	import { ApiError } from '$lib/api/errors';
	import { getLibraryActivityQuery } from '$lib/features/library-management/queries/LibraryActivityQueries.svelte';
	import {
		createApplyLibraryManagementPreviewMutation,
		createControlLibraryManagementOperationMutation,
		createDiscardLibraryManagementPreviewMutation,
		createReissueLibraryManagementPreviewMutation,
		createReplanLibraryManagementAlbumMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import {
		readLibraryManagementPreviewToken,
		rememberLibraryManagementPreviewToken
	} from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
	import {
		getLibraryManagementPreviewAlbumsQuery,
		getLibraryManagementPreviewQuery,
		getLibraryManagementSettingsQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import type {
		AlbumBucket,
		ApplySelection,
		LibraryManagementPlanAlbum,
		LibraryManagementPlanItem,
		ManagementChangeKind,
		ReplanAction
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import {
		hasOpenModal,
		hasShortcutModifier,
		isSpaceInteractiveTarget,
		isTypingOrScopedTarget,
		resolveEventTarget
	} from '$lib/utils/keyboard';
	import { createUuid } from '$lib/utils/uuid';
	import {
		albumWarnings,
		changeKindsSentence,
		lookedUpOnApplySentence,
		managementScopeCounts,
		profileChangeKinds,
		sharedWarnings,
		undoUntilDate
	} from './LibraryManagementDisplay';
	import PreviewAlbumRow from './PreviewAlbumRow.svelte';
	import PreviewDiffSlip from './PreviewDiffSlip.svelte';
	import PreviewTrackDrawer from './PreviewTrackDrawer.svelte';
	import { firstChangedTrack } from './previewRowHelpers';

	interface Props {
		jobId: string;
		initialBucket?: AlbumBucket;
		ondiscard?: () => void;
		onapplied?: (operationJobId: string) => void;
		onrefresh?: () => Promise<void> | void;
		/** A plan over part of the library, counted against its own albums. */
		scoped?: boolean;
		/** The page draws the one close control in its own bar and calls `close()`. */
		headerClose?: boolean;
	}

	let {
		jobId,
		initialBucket = 'ready',
		ondiscard,
		onapplied,
		onrefresh,
		scoped = false,
		headerClose = false
	}: Props = $props();

	let bucket = $derived<AlbumBucket>(initialBucket);
	let searchText = $state('');
	let debouncedSearchText = $state('');
	let rootFilter = $state('');
	let changeKindFilter = $state<ManagementChangeKind | ''>('');
	let worthOpen = $state(true);
	let routineOpen = $state(false);
	let expandedBundle = $state<number | null>(null);
	let activeOrdinal = $state<number | null>(null);
	let triageAnnouncement = $state('');
	let listContainerEl = $state<HTMLElement | null>(null);
	let diffSlipAsideEl = $state<HTMLElement | null>(null);
	let excludedOrdinals = $state.raw<number[]>([]);
	let masterUnchecked = $state(false);
	let explicitlyIncluded = $state.raw<number[]>([]);
	let replanningAlbumId = $state<string | null>(null);

	const splitViewport = new MediaQuery('min-width: 80rem');
	const isSplit = $derived(splitViewport.current);

	let selectedTrack = $state<{ albumTitle: string; item: LibraryManagementPlanItem } | null>(null);
	let trackDrawerOpen = $state(false);

	let applyConfirmOpen = $state(false);

	type EditionSheetComponent = Component<{
		open: boolean;
		copies: AlbumView[];
		groupMbid: string;
		backLabel?: string | null;
		onsettled?: () => void;
		onUseLocalTags?: () => Promise<void>;
	}>;
	let EditionSheetComp = $state.raw<EditionSheetComponent | null>(null);
	let editionSheetOpen = $state(false);
	let resolveAlbum = $state<LibraryManagementPlanAlbum | null>(null);
	let resolveCopies = $state.raw<AlbumView[]>([]);

	$effect(() => {
		if (!editionSheetOpen || EditionSheetComp) return;
		let cancelled = false;
		void import('$lib/features/library/components/edition/EditionSheet.svelte')
			.then((mod) => {
				if (!cancelled) EditionSheetComp = mod.default as EditionSheetComponent;
			})
			.catch((error: unknown) => {
				if (cancelled) return;
				editionSheetOpen = false;
				toastStore.fromError(error, 'Could not load the edition sheet. Try again.');
			});
		return () => {
			cancelled = true;
		};
	});

	$effect(() => {
		void jobId;
		excludedOrdinals = [];
		explicitlyIncluded = [];
		masterUnchecked = false;
		expandedBundle = null;
		activeOrdinal = null;
		triageAnnouncement = '';
	});

	$effect(() => {
		void bucket;
		void debouncedSearchText;
		void rootFilter;
		void changeKindFilter;
		activeOrdinal = null;
	});

	const previewQuery = getLibraryManagementPreviewQuery(
		() => authStore.user?.id,
		() => jobId
	);
	const settingsQuery = getLibraryManagementSettingsQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);
	const policyQuery = getTargetLibrarySettingsQuery(() => authStore.isAdmin);

	// Debounce filter typing so each keystroke does not fire a preview albums request.
	$effect(() => {
		const next = searchText;
		const handle = setTimeout(() => {
			debouncedSearchText = next.trim();
		}, 250);
		return () => clearTimeout(handle);
	});

	const albumsQuery = getLibraryManagementPreviewAlbumsQuery(
		() => authStore.user?.id,
		() => jobId,
		() => ({
			bucket,
			rootId: rootFilter || undefined,
			changeKind: changeKindFilter || undefined,
			search: debouncedSearchText || undefined,
			limit: 60
		})
	);

	// The build's live progress, from the same activity feed the header reads.
	const activityQuery = getLibraryActivityQuery(() => authStore.user?.id);
	const buildWork = $derived(
		activityQuery.data?.work_items.find((item) => item.id === jobId) ?? null
	);
	const buildPct = $derived.by(() => {
		if (!buildWork || !buildWork.total || buildWork.indeterminate) return null;
		return Math.min(100, Math.round((buildWork.processed / buildWork.total) * 100));
	});
	const buildProgress = $derived.by(() => {
		if (!buildWork || buildPct === null) return null;
		return `${buildWork.processed.toLocaleString()} / ${(buildWork.total ?? 0).toLocaleString()} · ${buildPct}%`;
	});
	const buildTransitioning = $derived(
		buildWork?.state === 'pausing' || buildWork?.state === 'stopping'
	);
	const pauseBuild = createControlLibraryManagementOperationMutation('pause');
	const resumeBuild = createControlLibraryManagementOperationMutation('resume');
	const stopBuild = createControlLibraryManagementOperationMutation('stop');

	async function controlBuild(action: 'pause' | 'resume' | 'stop'): Promise<void> {
		const current = previewQuery.data;
		if (!current) return;
		const mutation =
			action === 'pause' ? pauseBuild : action === 'resume' ? resumeBuild : stopBuild;
		try {
			await mutation.mutateAsync({
				jobId,
				expectedRevision: current.operation_row_revision
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not update the review build.');
		}
	}

	const applyMutation = createApplyLibraryManagementPreviewMutation();
	const reissueMutation = createReissueLibraryManagementPreviewMutation();
	const discardMutation = createDiscardLibraryManagementPreviewMutation();
	const replanMutation = createReplanLibraryManagementAlbumMutation();

	const preview = $derived(previewQuery.data ?? null);
	const roots = $derived(policyQuery.data?.library_roots ?? []);
	const albums = $derived(albumsQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const worthAlbums = $derived(albums.filter((album) => album.risk === 'worth_a_look'));
	const routineAlbums = $derived(albums.filter((album) => album.risk === 'routine'));
	const visibleAlbums = $derived.by((): LibraryManagementPlanAlbum[] => {
		if (bucket !== 'ready') return albums;
		return [...(worthOpen ? worthAlbums : []), ...(routineOpen ? routineAlbums : [])];
	});
	const activeAlbum = $derived.by((): LibraryManagementPlanAlbum | null => {
		if (visibleAlbums.length === 0) return null;
		if (activeOrdinal !== null) {
			const found = visibleAlbums.find((album) => album.bundle_ordinal === activeOrdinal);
			if (found) return found;
		}
		return visibleAlbums[0] ?? null;
	});
	const effectiveActiveOrdinal = $derived(activeAlbum?.bundle_ordinal ?? null);

	const isPlanning = $derived(
		Boolean(
			preview &&
			!preview.ready_for_confirmation &&
			!preview.stale &&
			!preview.expired &&
			!['failed', 'cancelled', 'discarded', 'stopped', 'succeeded'].includes(preview.state)
		)
	);

	// A run that already wrote its files is only looked at: nothing to select, re-plan or refresh.
	const settledRun = $derived(preview?.mode === 'apply' || preview?.mode === 'automatic_apply');

	const readyTotalCount = $derived(Math.max(0, preview?.summary?.ready_bundle_count ?? 0));
	const planAlbumCount = $derived(Math.max(0, preview?.summary?.bundle_count ?? 0));
	const needsCallCount = $derived(Math.max(0, preview?.summary?.needs_call_bundle_count ?? 0));
	const organizedCount = $derived(Math.max(0, preview?.summary?.organized_bundle_count ?? 0));

	const bucketTabs = $derived<TabItem<AlbumBucket>[]>([
		{ id: 'ready', label: 'Ready', count: readyTotalCount },
		{ id: 'needs_call', label: 'Needs a check', count: needsCallCount },
		{ id: 'organized', label: 'No changes', count: organizedCount }
	]);

	const readyBreakdownNote = $derived.by(() => {
		const parts: string[] = [];
		if (needsCallCount > 0) {
			parts.push(
				`${needsCallCount} ${needsCallCount === 1 ? 'needs' : 'need'} a check after checking files`
			);
		}
		if (organizedCount > 0) {
			parts.push(`${organizedCount} ${organizedCount === 1 ? 'needs' : 'need'} no changes`);
		}
		return parts.join(' · ');
	});

	// A finished plan opens on its first tab that holds albums.
	let openedOn: string | null = null;
	$effect(() => {
		if (!preview?.ready_for_confirmation || openedOn === jobId) return;
		openedOn = jobId;
		if (initialBucket !== 'ready' || readyTotalCount > 0) return;
		if (needsCallCount > 0) bucket = 'needs_call';
		else if (organizedCount > 0) bucket = 'organized';
	});

	// A cache-only review defers what its caches lack; applying it looks that up.
	const lookedUpLine = $derived(
		preview?.fills_in_on_apply ? lookedUpOnApplySentence(preview.summary?.deferred_sources) : null
	);

	// A warning every listed album carries is said once above the list.
	const warningsByAlbum = $derived(albums.map((album) => albumWarnings(album.items)));
	const listWarnings = $derived(sharedWarnings(warningsByAlbum));

	const activeFilterCount = $derived(
		Number(Boolean(rootFilter)) + Number(Boolean(changeKindFilter))
	);
	const hasActiveFilter = $derived(Boolean(searchText.trim() || activeFilterCount > 0));
	const filteredBucketTotal = $derived(albumsQuery.data?.pages[0]?.total ?? albums.length);

	function isAlbumSelected(ordinal: number): boolean {
		return masterUnchecked
			? explicitlyIncluded.includes(ordinal)
			: !excludedOrdinals.includes(ordinal);
	}

	function toggleAlbumSelection(ordinal: number): void {
		if (masterUnchecked) {
			explicitlyIncluded = explicitlyIncluded.includes(ordinal)
				? explicitlyIncluded.filter((id) => id !== ordinal)
				: [...explicitlyIncluded, ordinal];
		} else {
			excludedOrdinals = excludedOrdinals.includes(ordinal)
				? excludedOrdinals.filter((id) => id !== ordinal)
				: [...excludedOrdinals, ordinal];
		}
	}

	const selectedAlbumCount = $derived(
		masterUnchecked
			? Math.min(readyTotalCount, explicitlyIncluded.length)
			: Math.max(0, readyTotalCount - excludedOrdinals.length)
	);

	function toggleMasterSelection(): void {
		if (selectedAlbumCount < readyTotalCount) {
			masterUnchecked = false;
			excludedOrdinals = [];
			explicitlyIncluded = [];
		} else {
			masterUnchecked = true;
			excludedOrdinals = [];
			explicitlyIncluded = [];
		}
	}

	const selectedFileCount = $derived.by((): number | null => {
		if (selectedAlbumCount === 0) return 0;
		if (bucket === 'ready' && !hasActiveFilter && albums.length === readyTotalCount) {
			return albums
				.filter((album) => isAlbumSelected(album.bundle_ordinal))
				.reduce((sum, album) => sum + album.items.length, 0);
		}
		if (selectedAlbumCount === readyTotalCount && preview?.summary) {
			const total = managementScopeCounts(preview.summary).changing;
			if (total > 0) return total;
		}
		return null;
	});

	const undoUntilLabel = $derived(undoUntilDate(settingsQuery.data?.undo_retention_days ?? 90));

	// Only the kinds of change the plan holds and its rule set has switched on.
	const changeKindsLine = $derived(
		changeKindsSentence(
			profileChangeKinds(
				settingsQuery.data?.profiles.find((profile) => profile.id === preview?.profile_id),
				preview?.summary
			)
		)
	);

	const albumWord = $derived(selectedAlbumCount === 1 ? 'album' : 'albums');

	const modeCopy = $derived.by(() => {
		const mode = preview?.mode;
		const selectionSummary =
			selectedFileCount !== null
				? `${selectedAlbumCount.toLocaleString()} ${albumWord} · ${selectedFileCount.toLocaleString()} ${selectedFileCount === 1 ? 'file' : 'files'}`
				: `${selectedAlbumCount.toLocaleString()} of ${readyTotalCount.toLocaleString()} ${readyTotalCount === 1 ? 'album' : 'albums'} selected`;
		if (mode === 'baseline_restore') {
			return {
				readyNoun: 'ready to restore',
				saveLabel: `Restore ${selectedAlbumCount} ${albumWord}`,
				confirmTitle: `Restore ${selectedAlbumCount} ${albumWord}?`,
				confirmMessage:
					'Restores original file paths, tags, and cover art for the selected albums.',
				statusMessage: `${selectionSummary}. Original backups will be restored.`
			};
		}
		if (mode === 'undo') {
			return {
				readyNoun: 'ready to undo',
				saveLabel: `Undo ${selectedAlbumCount} ${albumWord}`,
				confirmTitle: `Undo ${selectedAlbumCount} ${albumWord}?`,
				confirmMessage:
					'Moves files back to their previous paths and restores their earlier tags and artwork.',
				statusMessage: `${selectionSummary}. Files will return to their previous state.`
			};
		}
		const confirmCounts =
			selectedFileCount !== null
				? `${selectedAlbumCount.toLocaleString()} ${albumWord}, ${selectedFileCount.toLocaleString()} ${selectedFileCount === 1 ? 'file' : 'files'}.`
				: `${selectedAlbumCount.toLocaleString()} ${albumWord}.`;
		return {
			readyNoun: 'ready to organize',
			saveLabel: `Organize ${selectedAlbumCount} ${albumWord}`,
			confirmTitle: `Organize ${selectedAlbumCount} ${albumWord}?`,
			confirmMessage: `${confirmCounts}${changeKindsLine ? ` ${changeKindsLine}` : ''} You can undo this from Activity until ${undoUntilLabel}.`,
			statusMessage: `${selectionSummary}. You can undo this until ${undoUntilLabel}.`
		};
	});

	const selectionPayload = $derived.by((): ApplySelection | null => {
		if (masterUnchecked) {
			return { mode: 'selected_bundles', bundle_ordinals: [...explicitlyIncluded] };
		}
		if (excludedOrdinals.length > 0) {
			return { mode: 'all_writable', exclude_bundle_ordinals: [...excludedOrdinals] };
		}
		return { mode: 'all_writable', exclude_bundle_ordinals: [] };
	});

	async function runApply(): Promise<void> {
		if (!preview) return;
		let token = readLibraryManagementPreviewToken(jobId);
		if (!token) {
			const reissued = await reissueMutation.mutateAsync({ jobId, silent: true });
			token = reissued.preview_token;
			rememberLibraryManagementPreviewToken(jobId, token);
		}
		const requestBody = {
			preview_token: token,
			expected_operation_row_revision: preview.operation_row_revision,
			idempotency_key: createUuid(),
			confirmation: true,
			selection: selectionPayload
		};
		try {
			const operation = await applyMutation.mutateAsync({ jobId, request: requestBody });
			onapplied?.(operation.id);
		} catch (error) {
			if (error instanceof ApiError && error.code === 'PREVIEW_TOKEN_INVALID') {
				const reissued = await reissueMutation.mutateAsync({ jobId, silent: true });
				rememberLibraryManagementPreviewToken(jobId, reissued.preview_token);
				const operation = await applyMutation.mutateAsync({
					jobId,
					request: { ...requestBody, preview_token: reissued.preview_token }
				});
				onapplied?.(operation.id);
				return;
			}
			throw error;
		}
	}

	/** Closes the review, discarding a finished plan. */
	export function close(): Promise<void> {
		return handleDiscard();
	}

	async function handleDiscard(): Promise<void> {
		try {
			if (preview?.ready_for_confirmation) {
				await discardMutation.mutateAsync({
					jobId,
					request: { expected_operation_row_revision: preview.operation_row_revision },
					silent: true
				});
			}
			ondiscard?.();
		} catch (error) {
			toastStore.fromError(error, 'Could not close this preview.');
		}
	}

	async function handleRefresh(): Promise<void> {
		if (!onrefresh) return;
		try {
			await onrefresh();
		} catch (error) {
			toastStore.fromError(error, 'Could not refresh this preview.');
		}
	}

	async function handleReplan(
		album: LibraryManagementPlanAlbum,
		action: ReplanAction
	): Promise<void> {
		if (!preview || !album.local_album_id) return;
		replanningAlbumId = album.local_album_id;
		try {
			await replanMutation.mutateAsync({
				jobId,
				albumId: album.local_album_id,
				request: {
					expected_operation_row_revision: preview.operation_row_revision,
					action
				}
			});
			await Promise.all([previewQuery.refetch(), albumsQuery.refetch()]);
			toastStore.show({ message: `Updated plan for ${album.title}`, type: 'success' });
		} catch (error) {
			toastStore.fromError(error, `Could not update plan for ${album.title}.`);
		} finally {
			replanningAlbumId = null;
		}
	}

	function openResolveEdition(album: LibraryManagementPlanAlbum): void {
		if (!album.local_album_id) return;
		resolveAlbum = album;
		resolveCopies = [
			{
				id: album.local_album_id,
				title: album.title,
				artist_id: '',
				artist_name: album.album_artist_name ?? '',
				release_group_mbid: null,
				release_mbid: null,
				year: album.year ?? null,
				track_count: album.items.length,
				total_duration_seconds: 0,
				total_size_bytes: 0,
				identity_state: 'local_only',
				guess_contradicted: false,
				is_compilation: false,
				favorite: false,
				place: 'on_server',
				cover_available: album.has_cover,
				art_missing: !album.has_cover,
				format: null,
				date_added: null,
				contribution_id: null,
				contribution_state: null
			}
		];
		editionSheetOpen = true;
	}

	async function handleEditionSettled(): Promise<void> {
		const target = resolveAlbum;
		if (!target) return;
		await handleReplan(target, { kind: 'replan_current_identity' });
	}

	async function handleUseLocalTagsFromSheet(): Promise<void> {
		const target = resolveAlbum;
		editionSheetOpen = false;
		if (!target) return;
		await handleReplan(target, { kind: 'use_local_tags' });
	}

	function openTrackDrawer(
		album: LibraryManagementPlanAlbum,
		item: LibraryManagementPlanItem
	): void {
		selectedTrack = { albumTitle: album.title, item };
		trackDrawerOpen = true;
	}

	function activateAlbum(album: LibraryManagementPlanAlbum): void {
		activeOrdinal = album.bundle_ordinal;
		triageAnnouncement = `Inspecting ${album.title}${album.album_artist_name ? ` by ${album.album_artist_name}` : ''}`;
	}

	function handleTriageKeydown(e: KeyboardEvent): void {
		if (!isSplit || isPlanning || visibleAlbums.length === 0) return;
		if (e.defaultPrevented || hasShortcutModifier(e)) return;
		if (trackDrawerOpen || applyConfirmOpen || editionSheetOpen || hasOpenModal()) return;
		const target = resolveEventTarget(e);
		if (isTypingOrScopedTarget(target)) return;
		if (document.querySelector('[role="dialog"]')) return;

		const rowTriggerEl =
			target instanceof Element ? target.closest<HTMLElement>('[data-preview-row-trigger]') : null;
		const focusedOrdinalRaw =
			rowTriggerEl?.closest<HTMLElement>('[data-album-ordinal]')?.dataset.albumOrdinal;
		const onActiveRowTrigger =
			focusedOrdinalRaw !== undefined && Number(focusedOrdinalRaw) === effectiveActiveOrdinal;
		const key = e.key;

		if (key === 'j' || key === 'ArrowDown' || key === 'k' || key === 'ArrowUp') {
			const delta = key === 'j' || key === 'ArrowDown' ? 1 : -1;
			const currentIndex = visibleAlbums.findIndex(
				(album) => album.bundle_ordinal === effectiveActiveOrdinal
			);
			const startIndex = currentIndex >= 0 ? currentIndex : 0;
			const nextIndex = Math.max(0, Math.min(visibleAlbums.length - 1, startIndex + delta));
			const nextAlbum = visibleAlbums[nextIndex];
			if (!nextAlbum) return;
			e.preventDefault();
			activateAlbum(nextAlbum);
			const shouldMoveFocus = rowTriggerEl !== null;
			requestAnimationFrame(() => {
				const rowEl = listContainerEl?.querySelector<HTMLElement>(
					`[data-album-ordinal="${nextAlbum.bundle_ordinal}"]`
				);
				rowEl?.scrollIntoView?.({ block: 'nearest' });
				if (shouldMoveFocus) {
					rowEl?.querySelector<HTMLElement>('[data-preview-row-trigger]')?.focus({
						preventScroll: true
					});
				}
			});
			return;
		}

		if (key === ' ') {
			if (bucket !== 'ready' || settledRun || !activeAlbum || e.repeat) return;
			if (isSpaceInteractiveTarget(target) && !onActiveRowTrigger) return;
			e.preventDefault();
			const wasSelected = isAlbumSelected(activeAlbum.bundle_ordinal);
			toggleAlbumSelection(activeAlbum.bundle_ordinal);
			triageAnnouncement = `${activeAlbum.title} ${wasSelected ? 'skipped' : 'included'}`;
			return;
		}

		if (key === 'Enter') {
			if (!activeAlbum || e.repeat) return;
			if (isSpaceInteractiveTarget(target) && !onActiveRowTrigger) return;
			e.preventDefault();
			const trackItem = firstChangedTrack(activeAlbum);
			if (trackItem) {
				openTrackDrawer(activeAlbum, trackItem);
			} else {
				diffSlipAsideEl?.querySelector<HTMLElement>('[data-diff-slip-body]')?.focus();
			}
		}
	}

	const claimedKeys = $derived(
		isSplit && !isPlanning && visibleAlbums.length > 0
			? bucket === 'ready' && !settledRun
				? 'ArrowDown ArrowUp Space'
				: 'ArrowDown ArrowUp'
			: undefined
	);
</script>

<svelte:window onkeydown={handleTriageKeydown} />

{#snippet albumRow(album: LibraryManagementPlanAlbum, withSelection: boolean)}
	<PreviewAlbumRow
		{album}
		{bucket}
		checked={withSelection ? isAlbumSelected(album.bundle_ordinal) : true}
		splitMode={isSplit}
		active={isSplit && effectiveActiveOrdinal === album.bundle_ordinal}
		hiddenWarnings={listWarnings}
		expanded={!isSplit && expandedBundle === album.bundle_ordinal}
		replanning={Boolean(album.local_album_id && replanningAlbumId === album.local_album_id)}
		ontogglecheck={withSelection && !settledRun
			? () => toggleAlbumSelection(album.bundle_ordinal)
			: undefined}
		ontoggleexpand={() =>
			(expandedBundle = expandedBundle === album.bundle_ordinal ? null : album.bundle_ordinal)}
		onactivate={() => activateAlbum(album)}
		onselecttrack={(item) => openTrackDrawer(album, item)}
		onresolveedition={!withSelection && bucket === 'needs_call' && !settledRun
			? openResolveEdition
			: undefined}
		onreplan={!withSelection && bucket === 'needs_call' && !settledRun ? handleReplan : undefined}
	/>
{/snippet}

{#snippet planningCard(controls: boolean)}
	<Card variant="bordered" padding="md">
		<div class="space-y-2.5 text-sm">
			<div class="flex flex-wrap items-center justify-between gap-x-3 gap-y-2">
				<div class="flex min-w-0 items-center gap-3">
					<div class="min-w-0">
						<p class="font-medium text-base-content" role="status">
							{buildWork?.state === 'paused'
								? 'Review plan paused'
								: buildWork?.state === 'pausing'
									? 'Pausing review plan...'
									: buildWork?.state === 'stopping'
										? 'Stopping review plan...'
										: 'Building your review plan...'}
						</p>
						<p class="text-xs text-muted">
							{#if buildProgress}
								<span class="font-mono tabular-nums">{buildProgress}</span>
								{#if buildWork?.phase}
									· {buildWork.phase}
								{/if}
							{:else}
								Reading local metadata and checking planned file paths. Nothing is written yet.
							{/if}
						</p>
					</div>
				</div>
				{#if controls && buildWork}
					<div class="flex shrink-0 items-center gap-1.5">
						{#if buildWork.state === 'paused'}
							<AsyncButton variant="outline" size="xs" onclick={() => controlBuild('resume')}>
								Resume
							</AsyncButton>
						{:else if buildWork.state === 'running' || buildWork.state === 'pausing'}
							<AsyncButton
								variant="outline"
								size="xs"
								disabled={buildTransitioning}
								onclick={() => controlBuild('pause')}
							>
								Pause
							</AsyncButton>
						{/if}
						<AsyncButton
							variant="danger-outline"
							size="xs"
							disabled={buildTransitioning}
							onclick={() => controlBuild('stop')}
						>
							Stop
						</AsyncButton>
					</div>
				{/if}
			</div>
			{#if buildPct !== null}
				<progress
					class="progress progress-primary block h-1.5 w-full"
					value={buildPct}
					max="100"
					aria-label="Review plan progress"
				></progress>
			{:else if !buildWork || buildWork.state === 'running'}
				<progress
					class="progress progress-primary block h-1.5 w-full"
					aria-label="Review plan progress"
				></progress>
			{:else}
				<progress
					class="progress progress-primary block h-1.5 w-full"
					value="0"
					max="100"
					aria-label="Review plan progress"
				></progress>
			{/if}
		</div>
	</Card>
{/snippet}

<section
	class="space-y-4 pb-24"
	aria-label="Album review workspace"
	data-keyboard-keys={claimedKeys}
>
	<p class="sr-only" role="status" aria-live="polite">{triageAnnouncement}</p>
	<QueryBoundary query={previewQuery} what="this preview">
		{#snippet loading()}
			{@render planningCard(false)}
		{/snippet}
		{#snippet children(loadedPreview)}
			{#if isPlanning}
				{@render planningCard(true)}
			{:else}
				{#if !settledRun && (loadedPreview.stale || loadedPreview.expired)}
					{@const canRebuild = loadedPreview.mode === 'preview' && Boolean(onrefresh)}
					{@const staleMessage =
						loadedPreview.mode === 'undo'
							? loadedPreview.expired
								? 'This undo preview has expired. Start the undo again from Activity.'
								: 'Files changed since this undo preview was built. Start the undo again from Activity.'
							: loadedPreview.mode === 'baseline_restore'
								? loadedPreview.expired
									? 'This restore preview has expired. Run Restore originals again.'
									: 'Files changed since this restore preview was built. Run Restore originals again.'
								: canRebuild
									? loadedPreview.expired
										? 'This preview has expired. Refresh to build a fresh preview.'
										: 'Library files or rules changed since this preview was built. Refresh before continuing.'
									: loadedPreview.expired
										? 'This preview has expired. Start a new review from Organize.'
										: 'Library files or rules changed since this preview was built. Start a new review from Organize.'}
					<div
						class="alert alert-warning flex flex-wrap items-center justify-between gap-3 text-sm"
						role="status"
					>
						<div class="flex items-center gap-2">
							<TriangleAlert class="size-4 shrink-0" aria-hidden="true" />
							<span>{staleMessage}</span>
						</div>
						{#if canRebuild}
							<Button variant="outline" size="xs" onclick={() => void handleRefresh()}>
								Refresh
							</Button>
						{:else if !headerClose}
							<Button variant="outline" size="xs" onclick={() => void handleDiscard()}>
								Close preview
							</Button>
						{/if}
					</div>
				{/if}

				{#if lookedUpLine}
					<p class="text-sm text-muted" role="note">{lookedUpLine}</p>
				{/if}

				<Tabs
					tabs={bucketTabs}
					selected={bucket}
					onselect={(next) => {
						bucket = next;
						expandedBundle = null;
					}}
					label="Album review buckets"
					idPrefix="organize-review"
					look="border"
					scroll
				>
					{#snippet aside()}
						<div class="flex flex-wrap items-center gap-2">
							<div class="relative w-48 sm:w-56">
								<Input
									type="search"
									size="sm"
									label="Filter albums"
									placeholder="Filter albums..."
									bind:value={searchText}
								/>
							</div>
							<Popover
								label="Filter"
								title="Filter albums"
								size="sm"
								icon={Filter}
								count={activeFilterCount}
								caret
							>
								{#snippet children(close)}
									<div class="space-y-3 p-1">
										{#if roots.length > 1}
											<SelectField
												label="Library folder"
												options={[
													{ value: '', label: 'All folders' },
													...roots.map((root) => ({
														value: root.id,
														label: root.label || root.path
													}))
												]}
												bind:value={rootFilter}
											/>
										{/if}
										<SelectField
											label="Change type"
											options={[
												{ value: '', label: 'Any change' },
												{ value: 'path', label: 'Paths & filenames' },
												{ value: 'tags', label: 'Tags' },
												{ value: 'artwork', label: 'Cover art' },
												{ value: 'sidecars', label: 'Sidecar files' }
											]}
											bind:value={changeKindFilter}
										/>
										<div class="flex items-center justify-between pt-1">
											<Button
												variant="ghost"
												size="xs"
												onclick={() => {
													rootFilter = '';
													changeKindFilter = '';
												}}
											>
												Clear
											</Button>
											<Button variant="outline" size="xs" onclick={close}>Done</Button>
										</div>
									</div>
								{/snippet}
							</Popover>
						</div>
					{/snippet}

					<div
						class={isSplit
							? 'grid items-start gap-6 xl:grid-cols-[minmax(0,1.35fr)_minmax(24rem,1fr)]'
							: ''}
					>
						<div class="min-w-0" bind:this={listContainerEl}>
							<Card variant="bordered" padding="none">
								{#if bucket === 'ready'}
									<div
										class="flex flex-wrap items-center justify-between gap-3 border-b border-line px-4 py-3 text-sm"
									>
										<div class="min-w-0">
											<p class="text-muted">
												<strong class="text-base-content">
													{#if scoped}
														{readyTotalCount} of {planAlbumCount}
														{planAlbumCount === 1 ? 'album' : 'albums'}
													{:else}
														{readyTotalCount}
														{readyTotalCount === 1 ? 'album' : 'albums'}
													{/if}
												</strong>
												{modeCopy.readyNoun}{#if hasActiveFilter}
													<span>
														<span aria-hidden="true">&nbsp;·&nbsp;</span>showing {filteredBucketTotal}
													</span>
												{/if}
											</p>
											{#if readyBreakdownNote}
												<p class="mt-0.5 text-xs text-muted">{readyBreakdownNote}</p>
											{/if}
										</div>
										{#if readyTotalCount > 0 && !settledRun}
											<label
												class="flex cursor-pointer items-center gap-2 text-xs font-medium text-base-content"
											>
												<input
													type="checkbox"
													class="checkbox checkbox-sm"
													checked={readyTotalCount > 0 && selectedAlbumCount === readyTotalCount}
													indeterminate={selectedAlbumCount > 0 &&
														selectedAlbumCount < readyTotalCount}
													onchange={toggleMasterSelection}
												/>
												<span>{selectedAlbumCount} of {readyTotalCount} selected</span>
											</label>
										{/if}
									</div>
								{/if}

								<QueryBoundary query={albumsQuery} what="planned albums">
									{#snippet loading()}
										<div class="space-y-2 p-4">
											<div class="skeleton h-16 w-full rounded-box"></div>
											<div class="skeleton h-16 w-full rounded-box"></div>
										</div>
									{/snippet}
									{#if listWarnings.length > 0}
										<div
											class="flex items-start gap-2 border-b border-line px-4 py-2.5 text-xs"
											role="note"
											aria-label="Warnings on every album"
										>
											<TriangleAlert
												class="mt-0.5 size-3.5 shrink-0 text-warning"
												aria-hidden="true"
											/>
											<div class="min-w-0 space-y-0.5">
												{#each listWarnings as warning (warning)}
													<p class="break-words">
														<span class="font-medium">Every album here:</span>
														<span class="text-muted">{warning}</span>
													</p>
												{/each}
											</div>
										</div>
									{/if}
									{#if albums.length === 0}
										<div class="p-8 text-center text-sm text-muted">
											<Search class="mx-auto mb-2 size-5 text-muted" aria-hidden="true" />
											{#if hasActiveFilter}
												No albums match your current filter.
											{:else if bucket === 'ready' && needsCallCount > 0}
												<p>
													Nothing is ready yet. {needsCallCount}
													{needsCallCount === 1 ? 'album needs' : 'albums need'} a check.
												</p>
												<Button
													variant="outline"
													size="xs"
													class="mt-3"
													onclick={() => {
														bucket = 'needs_call';
														expandedBundle = null;
													}}
												>
													Needs a check ({needsCallCount})
												</Button>
											{:else if bucket === 'ready'}
												No albums are waiting to be organized in this preview.
											{:else if bucket === 'needs_call'}
												Nothing needs a check in this preview.
											{:else}
												No unchanged albums are listed in this preview.
											{/if}
										</div>
									{:else if bucket === 'ready'}
										{#if worthAlbums.length > 0}
											<button
												type="button"
												class="flex w-full items-center justify-between gap-3 border-b border-line bg-base-200/40 px-4 py-2.5 text-left"
												aria-expanded={worthOpen}
												onclick={() => (worthOpen = !worthOpen)}
											>
												<div>
													<span class="text-xs font-semibold tracking-wider text-title uppercase">
														Worth a look ({worthAlbums.length})
													</span>
													<span class="ml-2 text-xs text-muted">
														Artist folder moves, cover replacements, or wide tag edits
													</span>
												</div>
												<ChevronDown
													class="size-4 shrink-0 text-muted transition-transform {worthOpen
														? 'rotate-180'
														: ''}"
													aria-hidden="true"
												/>
											</button>
											{#if worthOpen}
												{#each worthAlbums as album (album.bundle_ordinal)}
													{@render albumRow(album, true)}
												{/each}
											{/if}
										{/if}

										{#if routineAlbums.length > 0}
											<button
												type="button"
												class="flex w-full items-center justify-between gap-3 border-b border-line bg-base-200/40 px-4 py-2.5 text-left"
												aria-expanded={routineOpen}
												onclick={() => (routineOpen = !routineOpen)}
											>
												<div>
													<span class="text-xs font-semibold tracking-wider text-title uppercase">
														Routine ({routineAlbums.length})
													</span>
													<span class="ml-2 text-xs text-muted">
														Standard filename and tag tidy-ups
													</span>
												</div>
												<ChevronDown
													class="size-4 shrink-0 text-muted transition-transform {routineOpen
														? 'rotate-180'
														: ''}"
													aria-hidden="true"
												/>
											</button>
											{#if routineOpen}
												{#each routineAlbums as album (album.bundle_ordinal)}
													{@render albumRow(album, true)}
												{/each}
											{/if}
										{/if}
									{:else}
										{#each albums as album (album.bundle_ordinal)}
											{@render albumRow(album, false)}
										{/each}
									{/if}
								</QueryBoundary>
							</Card>

							{#if albumsQuery.hasNextPage}
								<div class="mt-3 flex justify-center">
									<Button
										variant="ghost"
										size="sm"
										loading={albumsQuery.isFetchingNextPage}
										onclick={() => albumsQuery.fetchNextPage()}
									>
										Load more albums
									</Button>
								</div>
							{/if}
						</div>

						{#if isSplit}
							<aside
								class="sticky top-20 self-start"
								aria-label="Selected album diff slip"
								bind:this={diffSlipAsideEl}
							>
								<PreviewDiffSlip
									album={activeAlbum}
									{bucket}
									checked={activeAlbum ? isAlbumSelected(activeAlbum.bundle_ordinal) : false}
									{settledRun}
									replanning={Boolean(
										activeAlbum?.local_album_id && replanningAlbumId === activeAlbum.local_album_id
									)}
									hiddenWarnings={listWarnings}
									pinnedMaxHeight="max-h-[calc(100dvh-10rem-var(--ms-player-clearance,0px))]"
									onselecttrack={(item) => {
										if (activeAlbum) openTrackDrawer(activeAlbum, item);
									}}
									onresolveedition={bucket === 'needs_call' && !settledRun
										? openResolveEdition
										: undefined}
									onreplan={bucket === 'needs_call' && !settledRun ? handleReplan : undefined}
								/>
							</aside>
						{/if}
					</div>
				</Tabs>

				{#if loadedPreview.ready_for_confirmation && !loadedPreview.stale && !loadedPreview.expired && readyTotalCount === 0}
					{#if !headerClose}
						<div class="flex justify-end">
							<Button variant="outline" size="sm" onclick={() => void handleDiscard()}>
								Close preview
							</Button>
						</div>
					{/if}
				{:else if loadedPreview.ready_for_confirmation && !loadedPreview.stale && !loadedPreview.expired}
					<SaveBar
						tone="warning"
						sticky
						dirty={selectedAlbumCount > 0}
						disabled={selectedAlbumCount === 0}
						saving={applyMutation.isPending}
						saveLabel={modeCopy.saveLabel}
						discardLabel="Close preview"
						ondiscard={headerClose ? undefined : () => void handleDiscard()}
						onsave={() => (applyConfirmOpen = true)}
						status={{
							tone: 'info',
							message: modeCopy.statusMessage
						}}
					/>
				{/if}
			{/if}
		{/snippet}
	</QueryBoundary>
</section>

<PreviewTrackDrawer
	bind:open={trackDrawerOpen}
	albumTitle={selectedTrack?.albumTitle ?? ''}
	item={selectedTrack?.item ?? null}
	onclose={() => (trackDrawerOpen = false)}
/>

<ConfirmDialog
	bind:open={applyConfirmOpen}
	title={modeCopy.confirmTitle}
	message={modeCopy.confirmMessage}
	confirmLabel={modeCopy.saveLabel}
	tone="warning"
	paper
	focusTitle
	pending={applyMutation.isPending}
	onconfirm={runApply}
/>

{#if EditionSheetComp}
	<EditionSheetComp
		bind:open={editionSheetOpen}
		copies={resolveCopies}
		groupMbid=""
		backLabel="Back to preview"
		onsettled={() => void handleEditionSettled()}
		onUseLocalTags={handleUseLocalTagsFromSheet}
	/>
{/if}

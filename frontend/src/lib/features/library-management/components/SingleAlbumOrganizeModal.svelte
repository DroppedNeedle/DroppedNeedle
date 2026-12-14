<!--
	Compact single-album organize modal for admins: auto-picks the root's
	assigned profile (with a profile switcher when multiple exist), creates
	and polls a single-album preview, shows concise path/tag/artwork/sidecar
	diffs plus warnings and blockers, and applies in one click using the
	sealed preview token without requiring typed CONFIRM.
-->
<script lang="ts">
	import { onDestroy, untrack } from 'svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import { useQueryClient } from '@tanstack/svelte-query';
	import {
		AlertTriangle,
		ArrowRight,
		CheckCircle2,
		ExternalLink,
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
		getLibraryManagementPlanItemsQuery,
		getLibraryManagementPreviewQuery,
		getLibraryManagementSettingsQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import { getLibraryPolicyTreeQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import type {
		LibraryManagementPlanItem,
		LibraryManagementRootOverrides,
		LibraryManagementSettingsResponse
	} from '$lib/features/library-management/queries/types';
	import {
		firstDeferredSource,
		formatManagementValue,
		isRecord,
		isTagLayoutOnlyChange,
		managementAudioFormat,
		managementCustomTagDiffs,
		managementFieldDiffs,
		managementPlanChanges,
		managementPlanTitle,
		managementPlanTrackLabel,
		managementQuantity,
		managementReasonLabel,
		managementScopeCounts,
		managementScrubbedRawTags,
		managementSidecars,
		managementStaleBannerDetail,
		managementStringList,
		qualifiedManagementReasonLabel,
		TAG_LAYOUT_ONLY_NOTE,
		titleManagementValue
	} from './LibraryManagementDisplay';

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

	interface GeneratedFileEntry {
		kind: string;
		path: string;
	}

	interface BlockerSummary {
		key: string;
		label: string;
		message: string | null;
		action: string | null;
	}

	const TERMINAL_STATES = new Set(['succeeded', 'failed', 'cancelled', 'stopped', 'discarded']);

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
	let applyError = $state<string | null>(null);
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
		applyError = null;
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
		applyError = null;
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
				include_organized: false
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
		applyError = null;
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
			applyJobId = started.id;
		} catch (cause) {
			applyError =
				cause instanceof Error && cause.message
					? cause.message
					: 'Could not apply these organization changes.';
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

	function formatWarningText(value: string): string {
		if (/^[A-Z0-9_]+$/.test(value)) return managementReasonLabel(value);
		if (/^[a-z0-9_]+$/.test(value)) return titleManagementValue(value);
		return value;
	}

	function generatedFiles(item: LibraryManagementPlanItem): GeneratedFileEntry[] {
		const raw = item.diff.generated;
		if (!Array.isArray(raw)) return [];
		return raw.flatMap((entry) => {
			if (!isRecord(entry) || typeof entry.destination_relative_path !== 'string') return [];
			const kind = typeof entry.kind === 'string' ? entry.kind : 'file';
			return [{ kind, path: entry.destination_relative_path }];
		});
	}

	function sidecarLine(sidecar: Record<string, unknown>): string {
		const src = sidecar.source_relative_path;
		const dst = sidecar.destination_relative_path;
		if (typeof src === 'string' && typeof dst === 'string') {
			return `${src} -> ${dst}`;
		}
		return formatManagementValue(sidecar);
	}

	function artworkLine(choice: Record<string, unknown>): string {
		const kind =
			typeof choice.output_kind === 'string' ? titleManagementValue(choice.output_kind) : 'Artwork';
		const imageType =
			typeof choice.image_type === 'string' ? titleManagementValue(choice.image_type) : null;
		const dims =
			typeof choice.width === 'number' && typeof choice.height === 'number'
				? `${choice.width.toLocaleString()} x ${choice.height.toLocaleString()} px`
				: null;
		const destination =
			typeof choice.destination_relative_path === 'string'
				? choice.destination_relative_path
				: null;
		return [[kind, imageType].filter(Boolean).join(' · '), dims, destination]
			.filter(Boolean)
			.join(' · ');
	}

	function formatCompactTagValue(value: unknown): { display: string; full: string } {
		const full = formatManagementValue(value);
		if (full.length <= 72) return { display: full, full };
		return {
			display: `${full.slice(0, 44)}... (${full.length.toLocaleString()} chars)`,
			full
		};
	}

	function itemHasPathChange(item: LibraryManagementPlanItem): boolean {
		return Boolean(
			item.destination_relative_path &&
			(item.destination_relative_path !== item.source_relative_path ||
				item.destination_root_id !== item.source_root_id)
		);
	}

	function itemTagDiffs(item: LibraryManagementPlanItem) {
		return [...managementFieldDiffs(item), ...managementCustomTagDiffs(item)].filter(
			(diff) => diff.operation !== 'unchanged' && diff.operation !== 'preserve'
		);
	}

	function itemDetailSummary(item: LibraryManagementPlanItem): string {
		const parts: string[] = [];
		const tagCount = itemTagDiffs(item).length + managementScrubbedRawTags(item).length;
		if (tagCount > 0) parts.push(managementQuantity(tagCount, 'tag'));
		if (item.artwork_choices.length > 0) parts.push('artwork');
		const sidecarCount = managementSidecars(item).length + generatedFiles(item).length;
		if (sidecarCount > 0) parts.push(managementQuantity(sidecarCount, 'sidecar'));
		return parts.length ? `Details (${parts.join(', ')})` : 'Details';
	}

	const changedItems = $derived(
		items.filter((item) => {
			if (item.eligibility !== 'eligible' && item.eligibility !== 'warning') return false;
			return (
				managementPlanChanges(item).length > 0 ||
				generatedFiles(item).length > 0 ||
				managementScrubbedRawTags(item).length > 0
			);
		})
	);

	const dedupedWarnings = $derived.by(() => {
		const seen = new SvelteSet<string>();
		const list: string[] = [];
		const add = (text: string) => {
			const trimmed = text.trim();
			if (!trimmed || seen.has(trimmed)) return;
			seen.add(trimmed);
			list.push(trimmed);
		};
		for (const item of items) {
			for (const warning of managementStringList(item.capability.warnings)) {
				add(formatWarningText(warning));
			}
			for (const loss of managementStringList(item.capability.representation_losses)) {
				add(formatWarningText(loss));
			}
			if (item.eligibility === 'warning' && item.reason_code) {
				add(
					item.reason?.message ||
						qualifiedManagementReasonLabel(item.reason_code, firstDeferredSource(item))
				);
			}
		}
		return list;
	});

	const dedupedBlockers = $derived.by((): BlockerSummary[] => {
		const seen = new SvelteSet<string>();
		const list: BlockerSummary[] = [];
		for (const item of items) {
			if (item.eligibility !== 'blocked' && item.eligibility !== 'stale') continue;
			if (item.reason_code) {
				const key = `code:${item.reason_code}`;
				if (!seen.has(key)) {
					seen.add(key);
					list.push({
						key,
						label: qualifiedManagementReasonLabel(item.reason_code, firstDeferredSource(item)),
						message: item.reason?.message ?? null,
						action: item.reason?.action ?? null
					});
				}
			}
			for (const blocker of managementStringList(item.capability.blockers)) {
				const text = formatWarningText(blocker);
				const key = `text:${text}`;
				if (!seen.has(key)) {
					seen.add(key);
					list.push({ key, label: text, message: null, action: null });
				}
			}
		}
		if (list.length === 0 && blockedCount > 0 && preview) {
			for (const [code] of Object.entries(preview.summary.reasons)) {
				const key = `summary:${code}`;
				if (!seen.has(key)) {
					seen.add(key);
					list.push({
						key,
						label: qualifiedManagementReasonLabel(code),
						message: null,
						action: null
					});
				}
			}
		}
		return list;
	});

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
							{#if operation && operation.expected_work_count > 0}
								<p class="text-xs text-muted">
									{operation.completed_count} of {operation.expected_work_count} files processed
								</p>
							{/if}
						</div>
						{#if operationHref}
							<a class="link text-xs shrink-0" href={operationHref} onclick={closeModal}>
								View operation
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
									{operation.completed_count > 0
										? `${managementQuantity(operation.completed_count, 'file')} updated.`
										: 'Changes finished.'}
									{#if operation.failed_count > 0}
										{` ${managementQuantity(operation.failed_count, 'file')} failed.`}
									{/if}
								</p>
								<div class="flex flex-wrap items-center gap-3 text-xs">
									{#if operationHref}
										<a class="link font-medium" href={operationHref} onclick={closeModal}>
											View operation
										</a>
									{/if}
									<a class="link font-medium" href={historyHref} onclick={closeModal}>
										Organization history
									</a>
								</div>
							</div>
						</div>
					</div>
				{:else if operation}
					<div class="alert alert-error items-start text-sm" role="alert">
						<ShieldAlert class="mt-0.5 h-5 w-5 shrink-0" aria-hidden="true" />
						<div class="min-w-0 flex-1 space-y-1">
							<p class="font-semibold">Organization {operation.state}</p>
							{#if operation.terminal_code}
								<p class="text-xs">{managementReasonLabel(operation.terminal_code)}</p>
							{/if}
							<div class="flex flex-wrap items-center gap-3 pt-1 text-xs">
								{#if operationHref}
									<a class="link font-medium" href={operationHref} onclick={closeModal}>
										View operation
									</a>
								{/if}
								<a class="link font-medium" href={historyHref} onclick={closeModal}>
									Organization history
								</a>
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
							{#if preview.summary.path_change_count > 0}
								<StatusChip size="sm" icon={FolderCog}>
									{managementQuantity(preview.summary.path_change_count, 'path')}
								</StatusChip>
							{/if}
							{#if preview.summary.tag_change_count > 0}
								<StatusChip size="sm" icon={Tags}>
									{managementQuantity(preview.summary.tag_change_count, 'tag update')}
								</StatusChip>
							{/if}
							{#if preview.summary.artwork_change_count > 0}
								<StatusChip size="sm" icon={ImageIcon}>
									{managementQuantity(preview.summary.artwork_change_count, 'artwork update')}
								</StatusChip>
							{/if}
							{#if preview.summary.sidecar_change_count > 0}
								<StatusChip size="sm" icon={Layers}>
									{managementQuantity(preview.summary.sidecar_change_count, 'sidecar')}
								</StatusChip>
							{/if}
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

					{#if dedupedBlockers.length > 0}
						<div class="alert alert-error items-start text-sm" role="alert">
							<ShieldAlert class="mt-0.5 h-5 w-5 shrink-0" aria-hidden="true" />
							<div class="min-w-0 flex-1 space-y-1.5">
								<p class="font-semibold">
									{managementQuantity(blockedCount, 'file')} blocked
								</p>
								<ul class="space-y-1 text-xs">
									{#each dedupedBlockers as blocker (blocker.key)}
										<li>
											<span class="font-medium">{blocker.label}</span>
											{#if blocker.message}
												<span> - {blocker.message}</span>
											{/if}
											{#if blocker.action}
												<span class="block opacity-80">{blocker.action}</span>
											{/if}
										</li>
									{/each}
								</ul>
								<div class="flex flex-wrap items-center gap-3 pt-1 text-xs">
									{#if fullPreviewHref}
										<a
											class="link font-medium"
											href={fullPreviewHref}
											onclick={handleOpenFullPreview}
										>
											Full preview
										</a>
									{/if}
									<a class="link font-medium" href={managementSettingsHref} onclick={closeModal}>
										Library Management settings
									</a>
								</div>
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
								{@const pathChanges = itemHasPathChange(item)}
								{@const tagDiffs = itemTagDiffs(item)}
								{@const scrubbed = managementScrubbedRawTags(item)}
								{@const sidecars = managementSidecars(item)}
								{@const generated = generatedFiles(item)}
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
												{itemDetailSummary(item)}
											</summary>
											<div class="mt-2 space-y-2 border-t border-base-content/10 pt-2 text-xs">
												{#if tagDiffs.length > 0}
													<dl class="grid grid-cols-[minmax(0,8rem)_minmax(0,1fr)] gap-x-2 gap-y-1">
														{#each tagDiffs as diff (`${diff.name}:${diff.operation}`)}
															{@const beforeValue = formatCompactTagValue(diff.before)}
															{@const afterValue = formatCompactTagValue(diff.after)}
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
															<li class="text-muted">{artworkLine(choice)}</li>
														{/each}
													</ul>
												{/if}
												{#if sidecars.length > 0 || generated.length > 0}
													<ul class="space-y-0.5 font-mono text-muted">
														{#each sidecars as sidecar, index (index)}
															<li class="break-all">{sidecarLine(sidecar)}</li>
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

			{#if applyError}
				<div class="alert alert-error text-sm" role="alert">
					<span>{applyError}</span>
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
					<AsyncButton
						variant="primary"
						disabled={!canApply}
						pending={applyPreview.isPending}
						pendingLabel="Applying..."
						onclick={applyChanges}
					>
						Apply changes
					</AsyncButton>
				{/if}
			</div>
		</div>
	{/snippet}
</Modal>

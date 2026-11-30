<script lang="ts">
	import { v3 } from '$lib/api/v3/endpoint';
	import '$lib/features/library-management/components/library-management.css';
	import { goto } from '$app/navigation';
	import {
		ArrowRight,
		BookOpenCheck,
		CheckCheck,
		Clock3,
		FolderCog,
		HardDrive,
		Layers,
		ShieldAlert,
		Sparkles,
		Tags
	} from 'lucide-svelte';

	import BackButton from '$lib/ui/BackButton.svelte';
	import LibraryManagementDiscardPreview from './LibraryManagementDiscardPreview.svelte';
	import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import {
		getLibraryManagementPlanItemsQuery,
		getLibraryManagementPreviewQuery,
		getLibraryManagementSettingsQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		LibraryManagementPlanItem,
		ManagementEligibility
	} from '$lib/features/library-management/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import {
		firstDeferredSource,
		formatManagementBytes,
		formatManagementDate,
		managementApplyCopy,
		managementAudioFormat,
		managementAlbumArtworkVersion,
		managementArtworkPreviewHash,
		managementDesiredField,
		managementPlanAlbum,
		managementPlanAlbumArtist,
		managementPlanArtist,
		managementPlanChanges,
		managementPlanIsExceptional,
		managementPlanTitle,
		managementPlanTrackLabel,
		managementPreviewHeading,
		managementProviderStatus,
		managementQuantity,
		managementRootLabel,
		managementScopeCounts,
		managementStaleBannerDetail,
		qualifiedManagementReasonLabel,
		titleManagementValue
	} from './LibraryManagementDisplay';
	import LibraryManagementApplyDialog from './LibraryManagementApplyDialog.svelte';
	import LibraryManagementAuditDossiers from './LibraryManagementAuditDossiers.svelte';
	import LibraryManagementCollisionDialog from './LibraryManagementCollisionDialog.svelte';
	import LibraryManagementPlanFilterBar from './LibraryManagementPlanFilterBar.svelte';
	import LibraryManagementPlanInspector from './LibraryManagementPlanInspector.svelte';
	import {
		groupManagementAuditEntries,
		managementPlanArtistId,
		type ManagementAuditEntry,
		type ManagementAuditTone
	} from './LibraryManagementAuditTypes';
	import { PreviewFilters } from './previewFilters.svelte';
	import { createPreviewToken } from './previewToken.svelte';

	interface Props {
		jobId: string;
	}

	let { jobId }: Props = $props();
	let applyDialog = $state<ReturnType<typeof LibraryManagementApplyDialog> | null>(null);
	let collisionDialog = $state<ReturnType<typeof LibraryManagementCollisionDialog> | null>(null);
	let stickyFooterElement: HTMLElement | null = $state(null);
	let stickyFooterHeight = $state(0);
	const filters = new PreviewFilters();

	const previewQuery = getLibraryManagementPreviewQuery(
		() => authStore.user?.id,
		() => jobId
	);
	const settingsQuery = getLibraryManagementSettingsQuery(
		() => authStore.user?.id,
		() => authStore.isAdmin
	);
	const policyQuery = getTargetLibrarySettingsQuery(() => authStore.isAdmin);
	const itemsQuery = getLibraryManagementPlanItemsQuery(
		() => authStore.user?.id,
		() => jobId,
		() => filters.params(50)
	);

	const preview = $derived(previewQuery.data ?? null);
	const items = $derived(itemsQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const roots = $derived(policyQuery.data?.library_roots ?? []);
	const auditDossiers = $derived(
		groupManagementAuditEntries(items.map((item) => planAuditEntry(item)))
	);
	const scopeCounts = $derived(managementScopeCounts(preview?.summary));
	const applyCount = $derived(
		(preview?.summary.eligible_count ?? 0) + (preview?.summary.warning_count ?? 0)
	);
	const activationPreview = $derived(
		Boolean(preview && preview.proposed_settings_revision !== null)
	);
	const token = createPreviewToken(
		() => jobId,
		() => previewQuery.data ?? null,
		() => activationPreview
	);
	const zeroAppliable = $derived(
		Boolean(
			preview &&
			preview.state === 'ready' &&
			!preview.stale &&
			!preview.expired &&
			!activationPreview &&
			applyCount === 0
		)
	);
	const topBlockers = $derived(
		Object.entries(preview?.summary.reasons ?? {})
			.sort((left, right) => right[1] - left[1])
			.slice(0, 3)
	);
	const deferredSources = $derived(
		Object.entries(preview?.summary.deferred_sources ?? {})
			.sort((left, right) => right[1] - left[1])
			.slice(0, 3)
	);
	const culpritRelease = $derived.by(() => {
		const top = topBlockers[0]?.[0];
		if (!top) return null;
		const item = items.find((candidate) => candidate.reason_code === top);
		return item ? item.bundle_ordinal + 1 : null;
	});
	const applyCopy = $derived(managementApplyCopy(preview));
	const canApply = $derived(
		Boolean(
			preview?.ready_for_confirmation &&
			!activationPreview &&
			!preview.stale &&
			!preview.expired &&
			preview.summary.eligible_count + preview.summary.warning_count > 0 &&
			token.value
		)
	);
	const identityBlockerCount = $derived(
		(preview?.summary.reasons.TRACK_NOT_MAPPED ?? 0) +
			(preview?.summary.reasons.RELEASE_NOT_SELECTED ?? 0)
	);
	const applyDisabledReason = $derived.by((): string | null => {
		if (canApply || activationPreview || preview?.state !== 'ready') return null;
		if (preview.stale)
			return `Apply is disabled: this preview is stale (${preview.stale_reasons.map((code) => qualifiedManagementReasonLabel(code)).join(' · ') || 'inputs changed'}). Generate a fresh preview.`;
		if (preview.expired)
			return 'Apply is disabled: this preview expired. Generate a fresh preview.';
		if (!preview.ready_for_confirmation)
			return 'Apply is disabled: this preview is not awaiting confirmation.';
		if (applyCount === 0) return 'Apply is disabled: no eligible files and no files with warnings.';
		if (!token.value)
			return token.failed
				? 'Apply is disabled: the private apply token is missing and resuming it failed.'
				: 'Apply is disabled: resuming your private apply token.';
		return 'Apply is disabled for this preview.';
	});

	$effect(() => {
		const element = stickyFooterElement;
		if (!element) {
			stickyFooterHeight = 0;
			return;
		}
		const updateHeight = () => {
			stickyFooterHeight = Math.ceil(element.getBoundingClientRect().height);
		};
		updateHeight();
		const observer = new ResizeObserver(updateHeight);
		observer.observe(element);
		return () => observer.disconnect();
	});

	function eligibilityTone(value: ManagementEligibility): ManagementAuditTone {
		return value === 'eligible' ? 'success' : value === 'warning' ? 'warning' : 'error';
	}

	function planAuditEntry(item: LibraryManagementPlanItem): ManagementAuditEntry {
		const artworkHash = item.artwork_choices
			.map(managementArtworkPreviewHash)
			.find((value): value is string => Boolean(value));
		return {
			ordinal: item.ordinal,
			bundleOrdinal: item.bundle_ordinal,
			trackLabel: managementPlanTrackLabel(item),
			title: managementPlanTitle(item),
			artist: managementPlanArtist(item),
			albumTitle: managementPlanAlbum(item),
			albumArtist: managementPlanAlbumArtist(item),
			albumId: item.local_album_id ?? null,
			artistId: managementPlanArtistId(item),
			albumMbid: managementDesiredField(item, 'musicbrainz_release_group_id'),
			albumArtworkVersion: managementAlbumArtworkVersion(item),
			format: managementAudioFormat(item),
			status: titleManagementValue(item.eligibility),
			statusTone: eligibilityTone(item.eligibility),
			reason: item.reason_code
				? qualifiedManagementReasonLabel(item.reason_code, firstDeferredSource(item))
				: null,
			reasonCode: item.reason_code ?? null,
			changes: managementPlanChanges(item),
			exceptional: managementPlanIsExceptional(item),
			sourceRoot: managementRootLabel(roots, item.source_root_id),
			sourcePath: item.source_relative_path ?? null,
			destinationRoot: managementRootLabel(roots, item.destination_root_id),
			destinationPath: item.destination_relative_path ?? null,
			artworkUrl: artworkHash
				? v3('/api/v3/library/management/previews/{job_id}/items/{ordinal}/artwork/{sha256}', {
						path: { job_id: jobId, ordinal: item.ordinal, sha256: artworkHash }
					})
				: null
		};
	}
</script>

<svelte:head><title>Organization preview - DroppedNeedle</title></svelte:head>

{#snippet previewInspector(ordinal: number)}
	{@const item = items.find((candidate) => candidate.ordinal === ordinal)}
	{#if item}
		<LibraryManagementPlanInspector
			{item}
			{jobId}
			{roots}
			reasonLabel={(code) => qualifiedManagementReasonLabel(code)}
			onresolve={(item, collision) => collisionDialog?.open(item, collision)}
		/>
	{/if}
{/snippet}

<div class="management-preview-shell px-4 py-8 sm:px-6 lg:px-8">
	<main class="mx-auto max-w-7xl space-y-5">
		<BackButton fallback={withBasePath('/library/management?tab=organize')} />

		{#if previewQuery.isLoading || settingsQuery.isLoading || policyQuery.isLoading}
			<div class="space-y-4" role="status" aria-label="Loading organization preview">
				<div class="skeleton h-40 rounded-2xl"></div>
				<div class="skeleton h-72 rounded-2xl"></div>
			</div>
		{:else if previewQuery.isError || settingsQuery.isError || policyQuery.isError}
			<div class="alert alert-error" role="alert">Could not load this Organization preview.</div>
		{:else if preview}
			<header class="pv-head">
				<div class="flex flex-wrap items-start gap-4">
					<div class="min-w-0 flex-1">
						<p class="management-kicker">
							<ShieldAlert class="h-3.5 w-3.5" /> Applying is the first write action · no files changed
						</p>
						<h1 class="lm-page-title mt-2">
							{managementPreviewHeading(preview.mode)}
						</h1>
						<p class="mt-3 text-muted">
							{preview.profile_name} · {titleManagementValue(preview.origin)} · created {formatManagementDate(
								preview.created_at
							)}
						</p>
					</div>
					<span class="pv-phase" data-ready={preview.ready_for_confirmation}>
						{preview.terminal_code === 'PREVIEW_DISCARDED'
							? 'Discarded'
							: titleManagementValue(preview.phase)}
					</span>
				</div>
				<div class="mt-6 grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
					<div class="management-summary-card">
						<span class="text-xs text-muted">Eligible to write</span><strong>
							{preview.summary.eligible_count + preview.summary.warning_count}
						</strong><small>{preview.summary.warning_count} with warnings</small>
					</div>
					<div class="management-summary-card">
						<span class="text-xs text-muted">Blocked / unchanged</span><strong>
							{preview.summary.blocked_count} / {preview.summary.no_change_count}
						</strong><small>Never implicitly included</small>
					</div>
					<div class="management-summary-card">
						<span class="text-xs text-muted">Bundles / files</span><strong>
							{preview.summary.bundle_count} / {preview.summary.item_count}
						</strong><small>{preview.summary.expanded_track_count} tracks added by expansion</small>
					</div>
					<div class="management-summary-card">
						<span class="text-xs text-muted">Temporary disk</span><strong>
							{formatManagementBytes(preview.summary.estimated_temporary_bytes)}
						</strong><small>Required for staging and recovery</small>
					</div>
				</div>
				<div class="mt-3 flex flex-wrap gap-2 text-xs">
					<span class="pv-pill">
						<Tags class="h-3 w-3" />
						{managementQuantity(preview.summary.tag_change_count, 'tag change')}
					</span>
					<span class="pv-pill">
						<Sparkles class="h-3 w-3" />
						{managementQuantity(preview.summary.artwork_change_count, 'artwork change')}
					</span>
					<span class="pv-pill">
						<FolderCog class="h-3 w-3" />
						{managementQuantity(preview.summary.path_change_count, 'path change')}
					</span>
					<span class="pv-pill">
						<Layers class="h-3 w-3" />
						{managementQuantity(preview.summary.sidecar_change_count, 'sidecar change')}
					</span>
					<span class="pv-pill">
						<Clock3 class="h-3 w-3" /> Expires {formatManagementDate(preview.expires_at)}
					</span>
					<span class="pv-pill">
						<HardDrive class="h-3 w-3" />
						{managementProviderStatus(preview)}
					</span>
				</div>
				{#if preview.summary.organized_album_count > 0}<p
						class="mt-4 flex items-center gap-2 text-sm"
					>
						<CheckCheck class="h-4 w-4 shrink-0 text-success" /><span>
							<strong>{managementQuantity(preview.summary.organized_album_count, 'album')}</strong>
							<span class="text-muted">
								({managementQuantity(preview.summary.organized_file_count, 'file')})
							</span> already organized left out
						</span>
					</p>{/if}
			</header>

			{#if preview.stale || preview.expired}
				<div class="alert alert-error items-start" role="alert">
					<ShieldAlert class="mt-0.5 h-5 w-5" /><span>
						<strong>This preview cannot be applied.</strong><br />{preview.expired
							? 'It expired. Generate a fresh preview.'
							: managementStaleBannerDetail(preview)}
					</span>
				</div>
			{:else if preview.state === 'failed'}
				<div class="alert alert-error items-start" role="alert">
					<ShieldAlert class="mt-0.5 h-5 w-5" /><span>
						<strong>Preview planning failed.</strong><br />{preview.terminal_code
							? titleManagementValue(preview.terminal_code)
							: 'Generate a fresh preview and try again.'} No files were changed.
					</span>
				</div>
			{:else if ['queued', 'running', 'paused'].includes(preview.state)}
				<div class="alert alert-info">
					<span class="loading loading-spinner loading-sm"></span><span>
						Planning is still read-only. {preview.summary.item_count > 0
							? `${preview.summary.item_count.toLocaleString()} files are planned so far; the total is discovered as DroppedNeedle works.`
							: 'DroppedNeedle is discovering the files in this scope.'}
					</span>
				</div>
			{:else if preview.state !== 'ready'}
				<div class="alert alert-info items-start">
					<ShieldAlert class="mt-0.5 h-5 w-5" /><span>
						<strong>This preview is no longer awaiting confirmation.</strong><br
						/>{preview.terminal_code
							? titleManagementValue(preview.terminal_code)
							: titleManagementValue(preview.state)}. No further write can start from this page.
					</span>
				</div>
			{/if}

			{#if zeroAppliable}
				<div class="alert alert-warning items-start" role="status">
					<ShieldAlert class="mt-0.5 h-5 w-5" />
					<div class="min-w-0 flex-1">
						<strong>Nothing in this preview can be applied.</strong>
						{#if topBlockers.length}
							<p class="mt-1 text-sm">
								Top blockers: {topBlockers
									.map(
										([code, count]) =>
											`${qualifiedManagementReasonLabel(code)} (${count.toLocaleString()})`
									)
									.join(' · ')}
							</p>
						{/if}
						{#if topBlockers[0]}
							<p class="mt-1 text-sm">
								{#if culpritRelease !== null}Start with Release {culpritRelease}: its blocked rows
									name the exact cause.{/if}
								<button
									type="button"
									class="link link-hover"
									onclick={() => {
										filters.reasonCode = topBlockers[0][0];
										filters.scope = 'all';
									}}
								>
									Filter to {qualifiedManagementReasonLabel(topBlockers[0][0])}
								</button>
							</p>
						{/if}
						{#if identityBlockerCount > 0}
							<p class="mt-1 text-sm">
								Selecting a root chooses files; it does not choose each release's exact MusicBrainz
								edition. Prepare identities first, then generate a fresh management preview.
							</p>
							<Button
								variant="outline"
								size="sm"
								class="mt-3"
								icon={ArrowRight}
								iconPosition="end"
								href={withBasePath('/library/management?tab=organize#identity-readiness')}
							>
								Open identity readiness
							</Button>
						{/if}
					</div>
				</div>
			{:else if preview.state === 'ready' && identityBlockerCount > 0}
				<div class="alert alert-warning items-start">
					<BookOpenCheck class="mt-0.5 h-5 w-5" />
					<div class="min-w-0 flex-1">
						<strong>
							{identityBlockerCount.toLocaleString()} files need identity preparation.
						</strong>
						<p class="mt-1 text-sm">
							Selecting a root chooses files; it does not choose each release's exact MusicBrainz
							edition. Prepare identities first, then generate a fresh management preview.
						</p>
						<Button
							variant="outline"
							size="sm"
							class="mt-3"
							icon={ArrowRight}
							iconPosition="end"
							href={withBasePath('/library/management?tab=organize#identity-readiness')}
						>
							Open identity readiness
						</Button>
					</div>
				</div>
			{/if}

			{#if deferredSources.length}
				<div class="alert alert-info items-start" role="status">
					<Sparkles class="mt-0.5 h-5 w-5" />
					<div class="min-w-0 flex-1">
						<strong>Optional enrichment deferred · files planned without it.</strong>
						<p class="mt-1 text-sm">
							Deferred warnings: {deferredSources
								.map(([source, count]) => `${source} (${count.toLocaleString()})`)
								.join(' · ')}
						</p>
					</div>
				</div>
			{/if}

			<LibraryManagementPlanFilterBar {filters} {preview} {roots} />

			{#snippet itemsState()}
				{#if itemsQuery.isLoading}
					<div class="space-y-3" role="status" aria-label="Loading preview files">
						<div class="skeleton h-28 rounded-xl"></div>
						<div class="skeleton h-28 rounded-xl"></div>
					</div>
				{:else if itemsQuery.isError}
					<div class="alert alert-error" role="alert">Could not load preview items.</div>
				{:else if preview.plan_cleared}
					<div
						class="rounded-2xl border border-dashed border-base-content/15 p-8 text-center text-muted"
					>
						This preview's file list was cleared a day after it expired.
					</div>
				{:else if filters.scope === 'changing' && !filters.narrowed()}
					<div
						class="rounded-2xl border border-dashed border-base-content/15 p-8 text-center text-muted"
					>
						Nothing in this preview changes a file.
						<div class="mt-3">
							<Button variant="ghost" size="sm" onclick={() => (filters.scope = 'all')}>
								Show all files
							</Button>
						</div>
					</div>
				{:else}
					<div
						class="rounded-2xl border border-dashed border-base-content/15 p-8 text-center text-muted"
					>
						No files match these filters.
						<div class="mt-3">
							<Button variant="ghost" size="sm" onclick={() => filters.clear()}>
								Clear filters
							</Button>
						</div>
					</div>
				{/if}
			{/snippet}
			<LibraryManagementAuditDossiers
				dossiers={auditDossiers}
				inspector={previewInspector}
				bind:scope={filters.scope}
				{scopeCounts}
				placeholder={itemsQuery.isLoading || itemsQuery.isError || items.length === 0
					? itemsState
					: undefined}
				detailLabel="Inspect exact diff"
				reserveStickyFooter={preview.state === 'ready'}
				{stickyFooterHeight}
				incomplete={Boolean(itemsQuery.hasNextPage)}
			/>
			{#if items.length > 0 && itemsQuery.hasNextPage}<Button
					variant="outline"
					class="w-full"
					loading={itemsQuery.isFetchingNextPage}
					onclick={() => void itemsQuery.fetchNextPage()}
				>
					Load more files
				</Button>{/if}

			{#if preview.state === 'ready'}
				{#if activationPreview}<div
						bind:this={stickyFooterElement}
						class="management-apply-bar"
						data-testid="management-preview-sticky-footer"
					>
						<div class="flex items-start gap-2">
							<ShieldAlert class="mt-0.5 h-5 w-5 text-library-manage" />
							<div>
								<strong>Activation dry run</strong>
								<p class="text-xs text-muted">
									This page is read-only. Return to the Automation tab to use this dry run when
									enabling file organization.
								</p>
							</div>
						</div>
						<div class="flex flex-wrap items-center gap-1">
							<LibraryManagementDiscardPreview
								{jobId}
								expectedRevision={preview.operation_row_revision}
								profileName={preview.profile_name}
								ondiscard={() => goto(withBasePath('/library/management?tab=organize'))}
							/>
							<Button variant="ghost" size="sm" href={withBasePath('/settings?tab=library')}>
								Library settings
							</Button>
						</div>
					</div>{:else}<div
						bind:this={stickyFooterElement}
						class="management-apply-bar"
						data-testid="management-preview-sticky-footer"
					>
						<div class="flex items-start gap-2">
							<ShieldAlert class="mt-0.5 h-5 w-5 text-library-manage" />
							<div>
								<strong>{applyCopy.barTitle}</strong>
								<p class="text-xs text-muted">{applyCopy.barDetail}</p>
								{#if applyDisabledReason}
									<p class="mt-1 text-xs text-warning">{applyDisabledReason}</p>
								{/if}
								{#if !token.value && preview.ready_for_confirmation}
									{#if token.failed}
										<Button variant="ghost" size="xs" class="mt-1" onclick={() => token.retry()}>
											Retry token resume
										</Button>
									{:else if token.resuming}
										<p class="mt-1 text-xs text-muted">Resuming your private apply token…</p>
									{/if}
								{/if}
							</div>
						</div>
						<div class="flex flex-wrap items-center gap-1">
							<LibraryManagementDiscardPreview
								{jobId}
								expectedRevision={preview.operation_row_revision}
								profileName={preview.profile_name}
								ondiscard={() => goto(withBasePath('/library/management?tab=organize'))}
							/>
							<Button
								variant="warning"
								size="display-sm"
								disabled={!canApply}
								onclick={() => applyDialog?.open()}
							>
								{applyCopy.button}
							</Button>
						</div>
					</div>{/if}
			{/if}
		{/if}
	</main>
</div>

{#if preview}
	<LibraryManagementApplyDialog
		bind:this={applyDialog}
		{jobId}
		{preview}
		token={token.value}
		replaceToken={() => token.replace()}
		{canApply}
		copy={applyCopy}
	/>
	<LibraryManagementCollisionDialog
		bind:this={collisionDialog}
		{jobId}
		{preview}
		{roots}
		settingsRevision={settingsQuery.data?.settings_revision ?? null}
		policyRevision={policyQuery.data?.policy_revision ?? null}
	/>
{/if}

<style>
	.management-apply-bar {
		position: sticky;
		bottom: 0.75rem;
		z-index: 10;
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.75rem;
		padding: 0.875rem 1.125rem;
		border: 1.5px solid var(--color-warning);
		border-radius: 0.625rem;
		background: var(--color-base-200);
		box-shadow: 0 1rem 2.5rem -0.5rem rgb(0 0 0 / 0.45);
	}

	.pv-head {
		padding-bottom: 0.5rem;
	}
	.pv-phase {
		padding: 0.375rem 0.875rem;
		border: 1.5px solid var(--dn-edge);
		border-radius: 9999px;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
		letter-spacing: 0.16em;
		text-transform: uppercase;
	}
	.pv-phase[data-ready='true'] {
		border-color: var(--dn-action-edge);
		background-color: var(--dn-action);
		color: var(--dn-action-content);
	}
	.pv-pill {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		padding: 0.3125rem 0.75rem;
		border: 1.5px solid var(--dn-line);
		border-radius: 9999px;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.06em;
	}

	@media (max-width: 639px) {
		.management-apply-bar {
			align-items: stretch;
			flex-direction: column;
		}
	}
</style>

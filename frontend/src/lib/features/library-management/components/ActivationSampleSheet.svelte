<!--
	5-album Sample Check sheet for widening automatic management rules.
	Runs stateless preflight checks across every widened library folder,
	asks first whether to organize waiting albums now or only new music
	(only new music unless the person picks otherwise), shows up to 5
	stratified real albums per folder (with an optional "Preview entire
	folder instead" preview), and confirms without typed CONFIRM.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { ChevronRight, Info, RefreshCw, TriangleAlert } from 'lucide-svelte';

	import {
		createConfirmLibraryManagementActivationMutation,
		createLibraryManagementActivationPreviewMutation,
		createPreflightManagementActivationMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import { getLibraryManagementActivationPreviewQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import type {
		ActivationPreflightAlbumView,
		LibraryManagementActivationPreflightResponse,
		LibraryManagementActivationProof,
		LibraryManagementSettings,
		LibraryManagementSettingsResponse,
		ManagementActivationPreflightProofBody,
		PreflightStratum
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';
	import { sharedWarnings } from './LibraryManagementDisplay';

	interface Props {
		open: boolean;
		proposedSettings: LibraryManagementSettings | null;
		widenedRootIds: string[];
		roots: LibraryRootSettings[];
		expectedSettingsRevision: string;
		expectedPolicyRevision: string;
		/** Returns `false` when a secondary save (like best-guess preference) failed. */
		onconfirmed: (
			saved: LibraryManagementSettingsResponse
		) => Promise<boolean | void> | boolean | void;
	}

	type RootPreflightState =
		| { status: 'loading' }
		| { status: 'ready'; data: LibraryManagementActivationPreflightResponse }
		| { status: 'error'; error: string };

	let {
		open = $bindable(false),
		proposedSettings,
		widenedRootIds,
		roots,
		expectedSettingsRevision,
		expectedPolicyRevision,
		onconfirmed
	}: Props = $props();

	const preflightMutation = createPreflightManagementActivationMutation({ silent: true });
	const fullPreviewMutation = createLibraryManagementActivationPreviewMutation({ silent: true });
	const confirmMutation = createConfirmLibraryManagementActivationMutation({ silent: true });

	let confirmError = $state('');
	let activeRootId = $state('');
	let preflightStateByRoot = $state<Record<string, RootPreflightState>>({});
	let organizeExisting = $state<'now' | 'new_only'>('new_only');

	// Optional exhaustive full-folder preview per root.
	let fullPreviewJobByRoot = $state<Record<string, { jobId: string; token: string }>>({});
	let fullPreviewReadyByRoot = $state<Record<string, boolean>>({});
	let fullPreviewTerminalErrorByRoot = $state<Record<string, boolean>>({});

	const activeFullPreviewJob = $derived(
		activeRootId ? (fullPreviewJobByRoot[activeRootId] ?? null) : null
	);
	// Poll the active folder's preview if running, or any other folder's still-running preview
	// so switching tabs never loses track of a background full-folder preview completing.
	const trackedFullPreviewEntry = $derived.by((): { rootId: string; jobId: string } | null => {
		if (activeRootId && fullPreviewJobByRoot[activeRootId]) {
			const job = fullPreviewJobByRoot[activeRootId];
			if (!fullPreviewReadyByRoot[activeRootId] && !fullPreviewTerminalErrorByRoot[activeRootId]) {
				return { rootId: activeRootId, jobId: job.jobId };
			}
		}
		for (const [rootId, job] of Object.entries(fullPreviewJobByRoot)) {
			if (!fullPreviewReadyByRoot[rootId] && !fullPreviewTerminalErrorByRoot[rootId]) {
				return { rootId, jobId: job.jobId };
			}
		}
		if (activeRootId && fullPreviewJobByRoot[activeRootId]) {
			return { rootId: activeRootId, jobId: fullPreviewJobByRoot[activeRootId].jobId };
		}
		return null;
	});
	const fullPreviewQuery = getLibraryManagementActivationPreviewQuery(
		() => authStore.user?.id,
		() => trackedFullPreviewEntry?.jobId ?? null
	);

	$effect(() => {
		const tracked = trackedFullPreviewEntry;
		const detail = fullPreviewQuery.data;
		if (!tracked || !detail || detail.job_id !== tracked.jobId) return;
		const rootId = tracked.rootId;
		if (detail.ready_for_confirmation && !detail.expired && !fullPreviewReadyByRoot[rootId]) {
			fullPreviewReadyByRoot = { ...fullPreviewReadyByRoot, [rootId]: true };
			if (fullPreviewTerminalErrorByRoot[rootId]) {
				fullPreviewTerminalErrorByRoot = { ...fullPreviewTerminalErrorByRoot, [rootId]: false };
			}
		} else if (
			(detail.expired || ['failed', 'cancelled', 'stopped'].includes(detail.state)) &&
			!fullPreviewTerminalErrorByRoot[rootId]
		) {
			fullPreviewTerminalErrorByRoot = { ...fullPreviewTerminalErrorByRoot, [rootId]: true };
			if (fullPreviewReadyByRoot[rootId]) {
				fullPreviewReadyByRoot = { ...fullPreviewReadyByRoot, [rootId]: false };
			}
		}
	});

	const STRATUM_LABELS: Record<PreflightStratum, string> = {
		multi_disc: 'Multi-disc',
		compilation: 'Compilation',
		with_artwork: 'With artwork',
		unmatched: 'Unmatched',
		unconfirmed: 'Best guess',
		standard: 'Standard',
		fill: 'Additional sample'
	};

	function rootLabel(rootId: string): string {
		return roots.find((root) => root.id === rootId)?.label || 'Library folder';
	}

	function plainPreviewState(
		state: string,
		readyForConfirmation: boolean
	): { label: string; tone: 'info' | 'success' | 'error' | 'neutral' } {
		if (readyForConfirmation || state === 'ready' || state === 'succeeded') {
			return { label: 'Ready', tone: 'success' };
		}
		if (state === 'failed') return { label: 'Failed', tone: 'error' };
		if (state === 'cancelled' || state === 'stopped') {
			return { label: 'Cancelled', tone: 'neutral' };
		}
		return { label: 'Checking', tone: 'info' };
	}

	let wasOpen = false;
	let runSequence = 0;

	$effect(() => {
		if (open && !wasOpen) {
			wasOpen = true;
			organizeExisting = 'new_only';
			void runPreflights();
		} else if (!open && wasOpen) {
			wasOpen = false;
			runSequence += 1;
		}
	});

	async function runSingleRootPreflight(rootId: string, seq: number): Promise<void> {
		if (!proposedSettings) return;
		preflightStateByRoot = { ...preflightStateByRoot, [rootId]: { status: 'loading' } };
		try {
			const response = await preflightMutation.mutateAsync({
				settings: proposedSettings,
				root_id: rootId,
				expected_settings_revision: expectedSettingsRevision,
				expected_policy_revision: expectedPolicyRevision,
				sample_size: 5
			});
			if (seq !== runSequence) return;
			preflightStateByRoot = {
				...preflightStateByRoot,
				[rootId]: { status: 'ready', data: response }
			};
		} catch (error) {
			if (seq !== runSequence) return;
			preflightStateByRoot = {
				...preflightStateByRoot,
				[rootId]: {
					status: 'error',
					error:
						error instanceof Error && error.message
							? error.message
							: `Could not check sample albums in ${rootLabel(rootId)}.`
				}
			};
		}
	}

	async function runPreflights(): Promise<void> {
		const seq = ++runSequence;
		if (!proposedSettings || widenedRootIds.length === 0) return;
		confirmError = '';
		fullPreviewJobByRoot = {};
		fullPreviewReadyByRoot = {};
		fullPreviewTerminalErrorByRoot = {};
		activeRootId = widenedRootIds[0] ?? '';

		const initial: Record<string, RootPreflightState> = {};
		for (const rootId of widenedRootIds) {
			initial[rootId] = { status: 'loading' };
		}
		preflightStateByRoot = initial;

		for (const rootId of widenedRootIds) {
			await runSingleRootPreflight(rootId, seq);
			if (seq !== runSequence) return;
		}
	}

	async function retryRootPreflight(rootId: string): Promise<void> {
		const seq = runSequence;
		confirmError = '';
		await runSingleRootPreflight(rootId, seq);
	}

	const canStartFullPreview = $derived(
		!activeFullPreviewJob || Boolean(activeRootId && fullPreviewTerminalErrorByRoot[activeRootId])
	);

	async function startFullFolderPreview(): Promise<void> {
		if (!proposedSettings || !activeRootId || !canStartFullPreview) return;
		const rootId = activeRootId;
		const seq = runSequence;
		confirmError = '';
		try {
			const created = await fullPreviewMutation.mutateAsync({
				settings: proposedSettings,
				root_id: rootId,
				expected_settings_revision: expectedSettingsRevision,
				expected_policy_revision: expectedPolicyRevision,
				idempotency_key: createUuid()
			});
			if (seq !== runSequence) return;
			fullPreviewReadyByRoot = { ...fullPreviewReadyByRoot, [rootId]: false };
			fullPreviewTerminalErrorByRoot = {
				...fullPreviewTerminalErrorByRoot,
				[rootId]: false
			};
			fullPreviewJobByRoot = {
				...fullPreviewJobByRoot,
				[rootId]: { jobId: created.job_id, token: created.preview_token }
			};
		} catch (error) {
			if (seq !== runSequence) return;
			confirmError =
				error instanceof Error && error.message
					? error.message
					: 'Could not start a full folder preview.';
		}
	}

	const activeRootState = $derived<RootPreflightState | null>(
		activeRootId ? (preflightStateByRoot[activeRootId] ?? null) : null
	);
	const activePreflight = $derived(
		activeRootState?.status === 'ready' ? activeRootState.data : null
	);

	// A warning every sampled album carries is said once above the list.
	const sampleSharedWarnings = $derived(
		sharedWarnings(
			(activePreflight?.sampled_albums ?? []).map((album) => [...new Set(album.warnings)])
		)
	);

	const anyLoading = $derived(
		widenedRootIds.some((rootId) => preflightStateByRoot[rootId]?.status === 'loading')
	);
	const failedRootIds = $derived(
		widenedRootIds.filter((rootId) => preflightStateByRoot[rootId]?.status === 'error')
	);
	const allRootsReady = $derived(
		widenedRootIds.length > 0 &&
			widenedRootIds.every(
				(rootId) =>
					preflightStateByRoot[rootId]?.status === 'ready' ||
					Boolean(fullPreviewReadyByRoot[rootId])
			)
	);

	const totalWaitingAlbums = $derived(
		widenedRootIds.reduce((sum, rootId) => {
			const entry = preflightStateByRoot[rootId];
			return sum + (entry?.status === 'ready' ? entry.data.waiting_unorganized_albums : 0);
		}, 0)
	);

	const rootOptions = $derived(
		widenedRootIds.map((rootId) => {
			const state = preflightStateByRoot[rootId];
			const suffix = state?.status === 'error' ? ' (failed)' : '';
			return { value: rootId, label: `${rootLabel(rootId)}${suffix}` };
		})
	);

	// The choice stays on show until every folder is checked and none has
	// albums waiting, so samples landing below it never move under the pointer.
	const showWaitingChoice = $derived(totalWaitingAlbums > 0 || !allRootsReady);

	const waitingHeading = $derived.by(() => {
		const count = allRootsReady ? ` (${totalWaitingAlbums.toLocaleString()})` : '';
		if (widenedRootIds.length === 1) {
			return `Albums already in ${rootLabel(widenedRootIds[0])}${count}`;
		}
		return `Albums already in these folders${count}`;
	});

	const existingAlbumsOptions = $derived<
		Array<{ value: 'now' | 'new_only'; label: string; description: string }>
	>([
		{
			value: 'now',
			label: 'Organize them now',
			description: allRootsReady
				? `Queues the ${totalWaitingAlbums.toLocaleString()} waiting ${
						totalWaitingAlbums === 1 ? 'album' : 'albums'
					} once right after turning this on.`
				: 'Queues the waiting albums once right after turning this on.'
		},
		{
			value: 'new_only',
			label: 'Only new music',
			description: 'Leaves existing waiting albums untouched until you organize them yourself.'
		}
	]);

	const confirmButtonLabel = $derived.by(() => {
		if (totalWaitingAlbums > 0 && organizeExisting === 'now') {
			return `Turn on and organize ${totalWaitingAlbums.toLocaleString()} ${
				totalWaitingAlbums === 1 ? 'album' : 'albums'
			}`;
		}
		return 'Turn on automatic management';
	});

	const TAG_FIELD_LABELS: Record<string, string> = {
		acoustid_fingerprint: 'AcoustID fingerprint',
		acoustid_id: 'AcoustID',
		album_artist: 'Album artist',
		track_number: 'Track number',
		disc_number: 'Disc number',
		total_tracks: 'Total tracks',
		total_discs: 'Total discs',
		original_date: 'Original date',
		catalog_number: 'Catalog number'
	};

	function formatTagFieldLabel(field: string): string {
		const mapped = TAG_FIELD_LABELS[field];
		if (mapped) return mapped;
		const cleaned = field.replaceAll('_', ' ').trim();
		if (!cleaned) return 'Tag';
		return (cleaned.charAt(0).toUpperCase() + cleaned.slice(1))
			.replace(/\bMusicbrainz\b/gi, 'MusicBrainz')
			.replace(/\bAcoustid\b/gi, 'AcoustID')
			.replace(/\bIsrc\b/gi, 'ISRC')
			.replace(/\bId\b/g, 'ID');
	}

	function isOpaqueTagChange(field: string, before: string[], after: string[]): boolean {
		if (
			field === 'acoustid_fingerprint' ||
			field === 'acoustid_id' ||
			field.startsWith('musicbrainz_')
		) {
			return true;
		}
		return [...before, ...after].some((value) => value.length > 48 && !value.includes(' '));
	}

	function opaqueTagAction(before: string[], after: string[]): string {
		if (before.length === 0) return 'added';
		if (after.length === 0) return 'removed';
		return 'updated';
	}

	function summarizeAlbum(album: ActivationPreflightAlbumView): string {
		const parts: string[] = [];
		if (album.path_change_count > 0) parts.push(`${album.path_change_count} moved/renamed`);
		if (album.tag_change_count > 0) {
			parts.push(`${album.tag_change_count} ${album.tag_change_count === 1 ? 'tag' : 'tags'}`);
		}
		if (album.artwork_change_count > 0) parts.push(`${album.artwork_change_count} artwork`);
		if (album.sidecar_change_count > 0) {
			parts.push(
				`${album.sidecar_change_count} ${album.sidecar_change_count === 1 ? 'sidecar' : 'sidecars'}`
			);
		}
		if (parts.length > 0) return parts.join(' · ');
		if (album.blocked_count > 0) return 'Needs attention before organizing';
		return 'No file changes needed';
	}

	async function handleConfirm(): Promise<void> {
		if (!proposedSettings || !allRootsReady) return;
		confirmError = '';
		const preflightProofs: ManagementActivationPreflightProofBody[] = [];
		const fullProofs: LibraryManagementActivationProof[] = [];

		for (const rootId of widenedRootIds) {
			const fullJob = fullPreviewJobByRoot[rootId];
			if (fullJob && fullPreviewReadyByRoot[rootId]) {
				fullProofs.push({
					root_id: rootId,
					job_id: fullJob.jobId,
					preview_token: fullJob.token
				});
				continue;
			}
			const entry = preflightStateByRoot[rootId];
			if (entry?.status !== 'ready') continue;
			const pf = entry.data;
			preflightProofs.push({
				root_id: pf.root_id,
				preflight_token: pf.preflight_token,
				proposed_settings_revision: pf.proposed_settings_revision,
				profile_revision: pf.profile_revision,
				naming_revision: pf.naming_revision,
				root_policy_revision: pf.root_policy_revision,
				expires_at: pf.expires_at
			});
		}

		try {
			const saved = await confirmMutation.mutateAsync({
				settings: proposedSettings,
				expected_settings_revision: expectedSettingsRevision,
				preflight_proofs: preflightProofs,
				proofs: fullProofs,
				confirmation: true,
				organize_existing: totalWaitingAlbums > 0 && organizeExisting === 'now'
			});
			const secondaryOk = (await onconfirmed(saved)) !== false;
			open = false;
			if (!secondaryOk) {
				toastStore.show({
					message:
						'Automatic management turned on, but saving the best-guess setting failed. Try saving again.',
					type: 'warning',
					duration: 6000
				});
			} else if (saved.organize_job_id) {
				toastStore.show({
					message: 'Automatic management is on and waiting albums are queued.',
					type: 'success',
					duration: 6000,
					action: {
						label: 'View in Organize',
						run: () => void goto(withBasePath('/library/management?tab=organize'))
					}
				});
			} else {
				toastStore.show({
					message: 'Automatic management is on.',
					type: 'success'
				});
			}
		} catch (error) {
			confirmError =
				error instanceof Error && error.message
					? error.message
					: 'Could not turn on automatic management.';
		}
	}
</script>

<Modal
	bind:open
	size="sheet"
	title="Review and turn on"
	description={widenedRootIds.length === 1
		? `5 real albums from ${rootLabel(widenedRootIds[0])} with your new rules. Nothing has been written.`
		: `5 real albums per folder across ${widenedRootIds.length} folders with your new rules. Nothing has been written.`}
	icon={TriangleAlert}
	iconTone="warning"
	paper
	focusTitle
	dismissible={!confirmMutation.isPending}
>
	<div class="h-full space-y-4 overflow-y-auto p-4 sm:p-6">
		{#if showWaitingChoice && widenedRootIds.length > 0}
			<div class="space-y-2">
				<p class="text-xs font-semibold text-base-content">{waitingHeading}</p>
				<RadioCards
					label={waitingHeading}
					options={existingAlbumsOptions}
					bind:value={organizeExisting}
					class="sm:grid-cols-2"
				/>
			</div>
		{/if}

		{#if widenedRootIds.length > 1}
			<div class="flex flex-wrap items-center justify-between gap-2">
				{#if widenedRootIds.length > 3}
					<div class="w-full max-w-xs">
						<SelectField label="Library folder" options={rootOptions} bind:value={activeRootId} />
					</div>
				{:else}
					<SegmentedChoice
						label="Select folder sample"
						options={rootOptions}
						bind:value={activeRootId}
					/>
				{/if}
			</div>
		{/if}

		{#if failedRootIds.length > 0 && widenedRootIds.length > 1}
			<div
				class="flex flex-wrap items-center justify-between gap-2 rounded-box border border-error/40 bg-error/10 px-3 py-2 text-xs"
				role="status"
			>
				<span class="text-base-content">
					Sample check failed for:
					<strong>{failedRootIds.map((id) => rootLabel(id)).join(', ')}</strong>.
				</span>
				<Button
					variant="outline"
					size="xs"
					icon={RefreshCw}
					onclick={() => {
						for (const id of failedRootIds) void retryRootPreflight(id);
					}}
				>
					Retry failed
				</Button>
			</div>
		{/if}

		{#if activeRootState?.status === 'loading'}
			<div class="space-y-3" role="status" aria-live="polite">
				<div class="flex items-center gap-2 text-sm text-muted">
					<span class="loading loading-spinner loading-sm" aria-hidden="true"></span>
					<span>
						Checking 5 sample albums in {rootLabel(activeRootId)} against your new rules...
					</span>
				</div>
				<div class="skeleton h-16 w-full rounded-box"></div>
				<div class="skeleton h-16 w-full rounded-box"></div>
				<div class="skeleton h-16 w-full rounded-box"></div>
			</div>
		{:else if activeRootState?.status === 'error'}
			<Card variant="bordered" padding="md">
				<div class="space-y-3">
					<div class="alert alert-error text-sm" role="alert">
						<div>
							<p class="font-medium">{rootLabel(activeRootId)}</p>
							<p>{activeRootState.error}</p>
						</div>
					</div>
					<Button
						variant="outline"
						size="sm"
						icon={RefreshCw}
						onclick={() => void retryRootPreflight(activeRootId)}
					>
						Retry {rootLabel(activeRootId)}
					</Button>
				</div>
			</Card>
		{:else if activePreflight}
			<div class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted">
				<span>
					Sampled {activePreflight.sampled_albums.length} of
					{activePreflight.total_root_albums.toLocaleString()}
					{activePreflight.total_root_albums === 1 ? 'album' : 'albums'} in
					<strong class="text-base-content">{rootLabel(activePreflight.root_id)}</strong>.
				</span>
				<Button
					variant="ghost"
					size="xs"
					class="max-sm:-ml-2 sm:-mr-2"
					loading={fullPreviewMutation.isPending}
					disabled={!canStartFullPreview}
					onclick={() => void startFullFolderPreview()}
				>
					Preview entire folder instead
					<ChevronRight class="size-3.5" aria-hidden="true" />
				</Button>
			</div>

			{#if activeFullPreviewJob}
				{@const detail =
					fullPreviewQuery.data?.job_id === activeFullPreviewJob.jobId
						? fullPreviewQuery.data
						: undefined}
				{@const isReady = Boolean(
					fullPreviewReadyByRoot[activeRootId] || detail?.ready_for_confirmation
				)}
				{@const isFailed = Boolean(fullPreviewTerminalErrorByRoot[activeRootId])}
				{@const badge = detail
					? detail.expired
						? { label: 'Expired', tone: 'neutral' as const }
						: plainPreviewState(detail.state, detail.ready_for_confirmation)
					: isReady
						? { label: 'Ready', tone: 'success' as const }
						: isFailed
							? { label: 'Failed', tone: 'error' as const }
							: { label: 'Checking', tone: 'info' as const }}
				<Card variant="bordered" padding="sm">
					<div class="flex flex-wrap items-center justify-between gap-2 text-xs">
						<div>
							<strong class="text-base-content">Full folder preview</strong>
							{#if !isReady && !isFailed && (!detail || !['failed', 'cancelled', 'stopped'].includes(detail.state))}
								<p class="mt-0.5 text-muted">
									Inspecting all albums in {rootLabel(activeRootId)}...
								</p>
							{:else if detail?.summary}
								<p class="mt-0.5 text-muted">
									{detail.summary.ready_bundle_count.toLocaleString()} ready ·
									{detail.summary.needs_call_bundle_count.toLocaleString()} need attention ·
									{detail.summary.organized_bundle_count.toLocaleString()} already organized
								</p>
							{:else if isReady}
								<p class="mt-0.5 text-muted">Full folder preview is ready to confirm.</p>
							{/if}
						</div>
						<div class="flex items-center gap-2">
							{#if isReady}
								<a
									class="link link-primary"
									href={withBasePath(`/library/management/previews/${activeFullPreviewJob.jobId}`)}
								>
									Inspect full preview
								</a>
							{/if}
							<StatusChip size="xs" tone={badge.tone}>{badge.label}</StatusChip>
						</div>
					</div>
				</Card>
			{/if}

			{#if activePreflight.sampled_albums.length === 0}
				<Card variant="bordered" padding="md">
					<p class="text-sm text-muted">
						No albums are currently in {rootLabel(activePreflight.root_id)}. Automatic rules will
						apply as new music arrives.
					</p>
				</Card>
			{:else}
				{#if sampleSharedWarnings.length > 0}
					<div
						class="flex items-start gap-2 rounded-box border border-line px-3 py-2 text-xs"
						role="note"
						aria-label="Warnings on every sampled album"
					>
						<TriangleAlert class="mt-0.5 size-3.5 shrink-0 text-warning" aria-hidden="true" />
						<div class="min-w-0 space-y-0.5">
							{#each sampleSharedWarnings as warning (warning)}
								<p class="break-words">
									<span class="font-medium">Every album:</span>
									<span class="text-muted">{warning}</span>
								</p>
							{/each}
						</div>
					</div>
				{/if}
				<Card variant="bordered" padding="none">
					<ul class="divide-y divide-line" aria-label="Sampled albums">
						{#each activePreflight.sampled_albums as album (album.local_album_id)}
							{@const firstPath =
								album.sample_paths.find((item) => item.changed) ?? album.sample_paths[0]}
							{@const firstTag = album.sample_tag_changes[0]}
							{@const metaParts = [
								album.artist_name ?? 'Unknown artist',
								album.year ? String(album.year) : null,
								`${album.track_count} ${album.track_count === 1 ? 'track' : 'tracks'}`
							].filter(Boolean)}
							{@const albumWarning = album.warnings.find(
								(warning) => !sampleSharedWarnings.includes(warning)
							)}
							<li class="space-y-1.5 px-4 py-3 text-sm">
								<div class="flex flex-wrap items-start justify-between gap-2">
									<div class="min-w-0 flex-1">
										<p class="break-words font-medium text-base-content">{album.album_title}</p>
										<p class="break-words text-xs text-muted">{metaParts.join(' · ')}</p>
									</div>
									<div class="flex shrink-0 items-center gap-1.5">
										{#if album.stratum !== 'standard'}
											<StatusChip size="xs">{STRATUM_LABELS[album.stratum]}</StatusChip>
										{/if}
										{#if album.blocked_count > 0}
											<StatusChip size="xs" tone="warning">Skipped</StatusChip>
										{/if}
									</div>
								</div>

								<p class="text-xs text-muted">{summarizeAlbum(album)}</p>

								{#if firstPath && firstPath.changed}
									<div class="space-y-0.5 font-mono text-xs text-muted">
										<p class="break-all">was {firstPath.before_relative_path}</p>
										<p class="break-all text-base-content">now {firstPath.after_relative_path}</p>
									</div>
								{/if}

								{#if firstTag}
									{@const fieldLabel = formatTagFieldLabel(firstTag.field)}
									{#if isOpaqueTagChange(firstTag.field, firstTag.before, firstTag.after)}
										<p class="text-xs text-muted">
											<span class="text-base-content">{fieldLabel}</span> · {opaqueTagAction(
												firstTag.before,
												firstTag.after
											)}
										</p>
									{:else}
										<div class="space-y-0.5 font-mono text-xs text-muted">
											<p class="break-words">
												{fieldLabel} was {firstTag.before.join('; ') || '(empty)'}
											</p>
											<p class="break-words text-base-content">
												{fieldLabel} now {firstTag.after.join('; ') || '(empty)'}
											</p>
										</div>
									{/if}
								{/if}

								{#if album.blockers.length > 0}
									<p class="flex items-start gap-1.5 text-xs text-muted">
										<Info class="mt-px size-3.5 shrink-0" aria-hidden="true" />
										<span class="min-w-0 break-words">{album.blockers[0]}</span>
									</p>
								{:else if albumWarning}
									<p class="break-words text-xs text-muted">{albumWarning}</p>
								{/if}
							</li>
						{/each}
					</ul>
				</Card>
			{/if}
		{/if}

		{#if confirmError}
			<div
				class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-error/45 bg-error/10 p-3 text-sm"
				role="alert"
			>
				<span class="min-w-0 flex-1 text-base-content">{confirmError}</span>
				<Button variant="outline" size="xs" icon={RefreshCw} onclick={() => void runPreflights()}>
					Run sample check again
				</Button>
			</div>
		{/if}
	</div>

	{#snippet actions()}
		<div class="flex flex-wrap items-center justify-between gap-3">
			<p class="text-xs text-muted">You can undo any automatic run from Activity.</p>
			<div class="flex flex-wrap items-center gap-2">
				<Button
					variant="ghost"
					size="sm"
					disabled={confirmMutation.isPending}
					onclick={() => (open = false)}
				>
					Cancel
				</Button>
				<AsyncButton
					variant="warning"
					size="sm"
					disabled={anyLoading || !allRootsReady}
					pending={confirmMutation.isPending}
					pendingLabel="Turning on..."
					onclick={handleConfirm}
				>
					{confirmButtonLabel}
				</AsyncButton>
			</div>
		</div>
	{/snippet}
</Modal>

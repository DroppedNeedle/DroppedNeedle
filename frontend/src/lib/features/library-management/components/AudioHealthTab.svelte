<!--
	Library Management > Audio health tab (Working family: calm solid stock,
	zero background texture). Shows background audio analysis progress, a quiet
	ReceiptStrip folding zero-count checks, track vs album grouping, 1-click and
	bulk grouped replacement searches with live status and surgical cancel,
	Known lo-fi dismissal with undo, Clear failure, and Spectrogram inspection.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import type { Component } from 'svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import {
		Activity,
		CheckCircle2,
		EyeOff,
		HeartPulse,
		RotateCcw,
		Search,
		Undo2
	} from 'lucide-svelte';

	import type { SpectrogramSource } from '$lib/features/mastering/SpectrogramDrawer.svelte';
	import { settingsPageHref } from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { createUserChoice } from '$lib/stores/userChoice.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ReceiptStrip from '$lib/ui/ReceiptStrip.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectionBar from '$lib/ui/SelectionBar.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { localAlbumHref } from '$lib/utils/entityRoutes';

	import AudioHealthReplaceDialog from './AudioHealthReplaceDialog.svelte';
	import {
		GROUP_OPTIONS,
		MAX_BULK_REPLACE,
		MAX_STORED_DISMISSALS,
		NO_SOURCE_TITLE,
		albumGroupFact,
		buildAlbumBreakdown,
		buildCategoryFilters,
		buildReceiptCells,
		countWord,
		dedupeTracks,
		isDismissableCategory,
		issueBadge,
		issueFact,
		parseDismissedRecords,
		replaceToastMessage,
		selectionStatusText,
		skippedForGroup,
		stageLabel,
		stageTone,
		type CategoryFilter,
		type DismissedRecord,
		type ReplaceDialogAlbumRow,
		type ReplaceDialogSkipped
	} from './audioHealthPresentation';
	import {
		createCancelAudioHealthAlbumReplacementMutation,
		createCancelAudioHealthReplacementMutation,
		createDismissAudioHealthMutation,
		createRemeasureAudioHealthMutation,
		createReplaceAudioHealthTracksMutation,
		createRestoreAudioHealthMutation,
		getAudioHealthQuery,
		getAudioHealthReplacementsQuery,
		type ActiveAlbumReplacement,
		type ActiveHealthReplacement,
		type AudioHealthAlbumGroup,
		type AudioHealthCategory,
		type AudioHealthGroupBy,
		type AudioHealthItem,
		type AudioHealthReplaceResponse
	} from '../queries/AudioHealthQueries.svelte';

	const dismissedChoice = createUserChoice<DismissedRecord[]>({
		keyPrefix: 'droppedneedle_audio_health_dismissed',
		fallback: [],
		parse: parseDismissedRecords
	});

	let selectedCategory = $state<AudioHealthCategory>('all');
	let groupBy = $state<AudioHealthGroupBy>('track');
	let remeasuringId = $state<string | null>(null);
	let remeasuringAll = $state(false);
	let remeasuringBulk = $state(false);
	let dismissingKey = $state<string | null>(null);
	let restoringKey = $state<string | null>(null);
	let showDismissed = $state(false);
	let replacingTrackId = $state<string | null>(null);
	let cancellingTrackId = $state<string | null>(null);
	let replacingAlbumId = $state<string | null>(null);
	let cancellingAlbumTaskId = $state<string | null>(null);
	let replaceDialogOpen = $state(false);
	let pendingBulkIds = $state.raw<string[]>([]);
	let pendingAlbumBreakdown = $state.raw<ReplaceDialogAlbumRow[]>([]);
	let pendingSkippedSummary = $state.raw<ReplaceDialogSkipped | null>(null);
	const selectedTrackIds = new SvelteSet<string>();
	const recentlyDismissed = $derived(dismissedChoice.value);

	function setRecentlyDismissed(next: DismissedRecord[]): void {
		dismissedChoice.set(next.slice(0, MAX_STORED_DISMISSALS));
	}

	const healthQuery = getAudioHealthQuery(
		() => selectedCategory,
		() => authStore.isAdmin,
		() => groupBy
	);
	const replacementsQuery = getAudioHealthReplacementsQuery(() => authStore.isAdmin);
	const remeasure = createRemeasureAudioHealthMutation();
	const dismissMut = createDismissAudioHealthMutation();
	const restoreMut = createRestoreAudioHealthMutation();
	const replaceMut = createReplaceAudioHealthTracksMutation();
	const cancelTrackMut = createCancelAudioHealthReplacementMutation();
	const cancelAlbumMut = createCancelAudioHealthAlbumReplacementMutation();

	const firstPage = $derived(healthQuery.data?.pages[0] ?? null);
	const progress = $derived(firstPage?.progress ?? null);
	const counts = $derived(firstPage?.counts ?? null);
	const items = $derived<AudioHealthItem[]>(
		healthQuery.data?.pages.flatMap((page) => page.items) ?? []
	);
	const albumGroups = $derived<AudioHealthAlbumGroup[]>(
		healthQuery.data?.pages.flatMap((page) => page.albums ?? []) ?? []
	);
	const replacements = $derived(replacementsQuery.data ?? null);
	const noSource = $derived(replacementsQuery.data?.download_source_available === false);
	const activeQueuedCount = $derived(Object.keys(replacements?.by_track ?? {}).length);

	function trackActiveFor(item: AudioHealthItem): ActiveHealthReplacement | null {
		return replacements?.by_track[item.track_id] ?? null;
	}

	function albumActiveFor(albumId: string): ActiveAlbumReplacement | null {
		return replacements?.by_album[albumId] ?? null;
	}

	/**
	 * Any active task on the track's album covers the row for display and
	 * disables replacement; per-track surgical Cancel only renders when the
	 * track itself is targeted by a health-replace task.
	 */
	function activeForTrack(
		item: AudioHealthItem
	): ActiveHealthReplacement | ActiveAlbumReplacement | null {
		return trackActiveFor(item) ?? albumActiveFor(item.album_id);
	}

	const loadedTracks = $derived(
		dedupeTracks(groupBy === 'album' ? albumGroups.flatMap((group) => group.tracks) : items)
	);

	const replaceableIdleItems = $derived(
		loadedTracks.filter((item) => item.replaceable && activeForTrack(item) == null)
	);
	const selectedEligible = $derived(
		loadedTracks.filter(
			(item) =>
				selectedTrackIds.has(item.track_id) && item.replaceable && activeForTrack(item) == null
		)
	);
	const selectedIds = $derived(selectedEligible.map((item) => item.track_id));
	const selectedAlbumCount = $derived(new Set(selectedEligible.map((item) => item.album_id)).size);
	const selectableTotal = $derived(Math.min(replaceableIdleItems.length, MAX_BULK_REPLACE));
	const allReplaceableSelected = $derived(
		selectableTotal > 0 && selectedIds.length >= selectableTotal
	);
	const selectionStatus = $derived(selectionStatusText(selectedIds.length, selectedAlbumCount));

	const totalFindings = $derived(
		counts?.total_findings ??
			(counts
				? counts.corrupt_md5 +
					counts.unmeasurable +
					counts.playback_failed +
					counts.suspect_transcode +
					counts.padded_bit_depth
				: 0)
	);
	const attentionCount = $derived(counts?.attention_count ?? 0);
	const upsampledCount = $derived(counts?.upsampled_hires ?? 0);

	const progressPct = $derived.by(() => {
		if (!progress || progress.total_indexed <= 0) return 100;
		return Math.min(100, Math.round((progress.measured_v3 / progress.total_indexed) * 100));
	});

	const allCategoryFilters = $derived<CategoryFilter[]>(
		counts ? buildCategoryFilters(counts, totalFindings, upsampledCount) : []
	);

	// Fold zero-count non-selected categories into a quiet "N checks clean" summary.
	const visibleFilters = $derived(
		allCategoryFilters.filter((f) => f.id === 'all' || f.count > 0 || f.id === selectedCategory)
	);
	const cleanChecksCount = $derived(
		allCategoryFilters.filter((f) => f.id !== 'all' && !f.informational && f.count === 0).length
	);

	const receiptCells = $derived(
		counts
			? buildReceiptCells(
					attentionCount,
					totalFindings,
					cleanChecksCount,
					upsampledCount,
					activeQueuedCount
				)
			: []
	);

	function idleGroupTracks(group: AudioHealthAlbumGroup): AudioHealthItem[] {
		return group.tracks.filter((track) => track.replaceable && activeForTrack(track) == null);
	}

	function toggleTrackSelection(trackId: string, input: HTMLInputElement): void {
		if (!input.checked) {
			selectedTrackIds.delete(trackId);
			return;
		}
		if (selectedTrackIds.has(trackId)) return;
		if (selectedIds.length >= MAX_BULK_REPLACE) {
			input.checked = false;
			return;
		}
		selectedTrackIds.add(trackId);
	}

	function toggleAlbumSelection(group: AudioHealthAlbumGroup, input: HTMLInputElement): void {
		if (!input.checked) {
			for (const track of group.tracks) selectedTrackIds.delete(track.track_id);
			return;
		}
		const idle = group.tracks.filter((track) => track.replaceable && activeForTrack(track) == null);
		let count = selectedIds.length;
		let already = 0;
		let added = 0;
		for (const track of idle) {
			if (selectedTrackIds.has(track.track_id)) {
				already += 1;
				continue;
			}
			if (count >= MAX_BULK_REPLACE) break;
			selectedTrackIds.add(track.track_id);
			count += 1;
			added += 1;
		}
		input.checked = idle.length > 0 && already + added === idle.length;
	}

	function selectAllReplaceable(): void {
		let count = selectedIds.length;
		for (const item of replaceableIdleItems) {
			if (selectedTrackIds.has(item.track_id)) continue;
			if (count >= MAX_BULK_REPLACE) break;
			selectedTrackIds.add(item.track_id);
			count += 1;
		}
	}

	function openBulkConfirm(): void {
		const ids = selectedIds.slice(0, MAX_BULK_REPLACE);
		if (ids.length === 0 || noSource) return;
		pendingBulkIds = ids;
		pendingAlbumBreakdown = buildAlbumBreakdown(ids, loadedTracks);
		pendingSkippedSummary = null;
		replaceDialogOpen = true;
	}

	function openGroupReplaceDialog(group: AudioHealthAlbumGroup, ids: readonly string[]): void {
		const capped = ids.slice(0, MAX_BULK_REPLACE);
		if (capped.length === 0) return;
		pendingBulkIds = capped;
		pendingAlbumBreakdown = buildAlbumBreakdown(capped, loadedTracks);
		pendingSkippedSummary = skippedForGroup(group, capped, (item) => activeForTrack(item) != null);
		replaceDialogOpen = true;
	}

	function showReplaceToast(res: AudioHealthReplaceResponse, singleTitle?: string): void {
		const toast = replaceToastMessage(res, singleTitle);
		if (res.started.length === 0 && res.skipped.already_active === 0) {
			toastStore.show(toast);
			return;
		}
		const activeTaskId = Object.values(res.active_task_ids_by_track)[0];
		const downloadsHref =
			res.started.length === 0 && activeTaskId
				? `/downloads?task=${encodeURIComponent(activeTaskId)}`
				: '/downloads';
		toastStore.show({
			...toast,
			action: { label: 'View Downloads', run: () => void goto(withBasePath(downloadsHref)) }
		});
	}

	async function handleRemeasureTrack(trackId: string): Promise<void> {
		remeasuringId = trackId;
		try {
			const res = await remeasure.mutateAsync({ track_ids: [trackId] });
			toastStore.show({
				message:
					res.cleared > 0
						? 'Queued track for re-analysis.'
						: 'Track is already queued for analysis.',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not queue track for re-analysis.');
		} finally {
			remeasuringId = null;
		}
	}

	async function handleBulkRemeasure(): Promise<void> {
		const ids = [...selectedIds];
		if (ids.length === 0) return;
		remeasuringBulk = true;
		try {
			const res = await remeasure.mutateAsync({ track_ids: ids });
			selectedTrackIds.clear();
			toastStore.show({
				message:
					res.cleared > 0
						? `Queued ${countWord(res.cleared, 'track', 'tracks')} for re-analysis.`
						: 'Tracks are already queued for analysis.',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not queue tracks for re-analysis.');
		} finally {
			remeasuringBulk = false;
		}
	}

	async function handleRecheckUnmeasurable(): Promise<void> {
		remeasuringAll = true;
		try {
			const res = await remeasure.mutateAsync({ all_unmeasurable: true });
			toastStore.show({
				message:
					res.cleared > 0
						? `Queued ${res.cleared.toLocaleString()} unmeasurable ${res.cleared === 1 ? 'track' : 'tracks'} for re-analysis.`
						: 'No unmeasurable tracks needed clearing.',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not queue unmeasurable tracks.');
		} finally {
			remeasuringAll = false;
		}
	}

	async function handleReplaceTrack(item: AudioHealthItem): Promise<void> {
		if (noSource) return;
		replacingTrackId = item.track_id;
		try {
			const res = await replaceMut.mutateAsync({ track_ids: [item.track_id] });
			selectedTrackIds.delete(item.track_id);
			showReplaceToast(res, item.track_title);
		} catch (error) {
			toastStore.fromError(error, 'Could not start replacement search.');
		} finally {
			replacingTrackId = null;
		}
	}

	async function handleReplaceAlbum(
		group: AudioHealthAlbumGroup,
		tracks: readonly AudioHealthItem[]
	): Promise<void> {
		if (noSource) return;
		const ids = tracks.slice(0, MAX_BULK_REPLACE).map((track) => track.track_id);
		if (ids.length === 0) return;
		if (ids.length === 1) {
			replacingAlbumId = group.album_id;
			try {
				const res = await replaceMut.mutateAsync({ track_ids: ids });
				selectedTrackIds.delete(ids[0]);
				showReplaceToast(res, tracks[0]?.track_title);
			} catch (error) {
				toastStore.fromError(error, 'Could not start replacement search.');
			} finally {
				replacingAlbumId = null;
			}
			return;
		}
		openGroupReplaceDialog(group, ids);
	}

	async function confirmBulkReplace(): Promise<void> {
		const ids = pendingBulkIds;
		if (ids.length === 0) return;
		const res = await replaceMut.mutateAsync({ track_ids: ids });
		selectedTrackIds.clear();
		showReplaceToast(res);
	}

	async function handleCancelTrack(item: AudioHealthItem): Promise<void> {
		cancellingTrackId = item.track_id;
		try {
			const res = await cancelTrackMut.mutateAsync(item.track_id);
			toastStore.show({
				message:
					res.action === 'cancelled'
						? `Cancelled replacement for "${item.track_title}".`
						: `Removed "${item.track_title}" from its replacement search.`,
				type: 'info'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not cancel replacement.');
		} finally {
			cancellingTrackId = null;
		}
	}

	async function handleCancelAlbum(group: AudioHealthAlbumGroup, taskId: string): Promise<void> {
		cancellingAlbumTaskId = taskId;
		try {
			await cancelAlbumMut.mutateAsync(taskId);
			toastStore.show({
				message: `Cancelled replacement search for "${group.album_title}".`,
				type: 'info'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not cancel replacement search.');
		} finally {
			cancellingAlbumTaskId = null;
		}
	}

	async function handleDismissTrack(item: AudioHealthItem): Promise<void> {
		if (!isDismissableCategory(item.category)) return;
		const key = `track:${item.category}:${item.track_id}`;
		dismissingKey = key;
		try {
			await dismissMut.mutateAsync({
				track_id: item.track_id,
				category: item.category
			});
			const record: DismissedRecord = {
				key,
				label: `${item.artist_name} - ${item.track_title}`,
				track_id: item.track_id,
				category: item.category
			};
			setRecentlyDismissed([record, ...recentlyDismissed.filter((r) => r.key !== key)]);
			toastStore.show({
				message:
					item.category === 'playback_failed'
						? 'Cleared playback failure.'
						: 'Dismissed as known lo-fi / accepted master.',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not update audio health status.');
		} finally {
			dismissingKey = null;
		}
	}

	async function handleDismissAlbum(group: AudioHealthAlbumGroup): Promise<void> {
		if (!isDismissableCategory(group.category)) return;
		const key = `album:${group.category}:${group.album_id}`;
		dismissingKey = key;
		try {
			await dismissMut.mutateAsync({
				album_id: group.album_id,
				category: group.category
			});
			const record: DismissedRecord = {
				key,
				label: `${group.artist_name} - ${group.album_title} (album)`,
				album_id: group.album_id,
				category: group.category
			};
			setRecentlyDismissed([record, ...recentlyDismissed.filter((r) => r.key !== key)]);
			toastStore.show({
				message:
					group.category === 'playback_failed'
						? 'Cleared playback failures for album.'
						: 'Dismissed album finding as known lo-fi.',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not dismiss album finding.');
		} finally {
			dismissingKey = null;
		}
	}

	async function handleRestore(record: DismissedRecord): Promise<void> {
		restoringKey = record.key;
		try {
			await restoreMut.mutateAsync({
				track_id: record.track_id,
				album_id: record.album_id,
				category: record.category
			});
			setRecentlyDismissed(recentlyDismissed.filter((r) => r.key !== record.key));
			toastStore.show({ message: 'Restored finding to Audio Health.', type: 'info' });
		} catch (error) {
			toastStore.fromError(error, 'Could not restore finding.');
		} finally {
			restoringKey = null;
		}
	}

	// Lazy-loaded Spectrogram Inspector Drawer
	type SpectrogramDrawerComponent = Component<{
		open: boolean;
		source: SpectrogramSource | null;
		title: string;
		subtitle?: string | null;
		codec?: string | null;
		bitDepth?: number | null;
		sampleRate?: number | null;
		onclose: () => void;
	}>;
	let spekOpen = $state(false);
	let spekLoadingId = $state<string | null>(null);
	let SpekDrawer = $state.raw<SpectrogramDrawerComponent | null>(null);
	let spekTarget = $state.raw<{
		source: SpectrogramSource;
		title: string;
		subtitle: string;
		codec?: string | null;
		bitDepth?: number | null;
		sampleRate?: number | null;
	} | null>(null);

	async function inspectTrackSpectrogram(item: AudioHealthItem): Promise<void> {
		spekTarget = {
			source: { kind: 'track', trackId: item.track_id },
			title: item.track_title,
			subtitle: `${item.artist_name} · ${item.album_title}`,
			codec: item.file_format,
			bitDepth: item.bit_depth,
			sampleRate: item.sample_rate
		};
		if (SpekDrawer) {
			spekOpen = true;
			return;
		}
		spekLoadingId = item.track_id;
		try {
			const mod = await import('$lib/features/mastering/SpectrogramDrawer.svelte');
			SpekDrawer = mod.default;
			spekOpen = true;
		} catch (error) {
			toastStore.fromError(error, 'Could not load the spectrogram inspector.');
		} finally {
			spekLoadingId = null;
		}
	}

	const isEmpty = $derived(groupBy === 'album' ? albumGroups.length === 0 : items.length === 0);
</script>

<QueryBoundary query={healthQuery} what="audio health diagnostics">
	{#snippet loading()}
		<div class="space-y-4">
			<div class="skeleton h-20 rounded-box"></div>
			<div class="skeleton h-14 rounded-field"></div>
			<div class="skeleton h-64 rounded-box"></div>
		</div>
	{/snippet}

	<div class="space-y-4" data-testid="audio-health-tab">
		{#if noSource}
			<Card variant="note" tone="warning" padding="sm" role="status">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div class="min-w-0">
						<p class="text-sm font-semibold">No download source is configured</p>
						<p class="font-mono text-xs text-muted">
							Turn on Soulseek, Usenet, Deemix, or a plugin source to replace tracks.
						</p>
					</div>
					<Button
						variant="outline"
						size="xs"
						href={settingsPageHref('sources')}
						class="max-sm:min-h-11 pointer-coarse:min-h-11"
					>
						Open Sources settings
					</Button>
				</div>
			</Card>
		{/if}

		{#if progress}
			<Card variant="bordered" padding="sm" class="gap-2">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div class="min-w-0">
						<p class="text-sm font-semibold">Background audio analysis</p>
						<p class="font-mono text-xs text-muted tabular-nums">
							{progress.measured_v3.toLocaleString()} / {progress.total_indexed.toLocaleString()}
							indexed tracks analysed ({progressPct}%)
						</p>
					</div>
					{#if progress.unmeasurable_count > 0}
						<AsyncButton
							variant="outline"
							size="xs"
							icon={RotateCcw}
							pending={remeasuringAll}
							onclick={handleRecheckUnmeasurable}
						>
							Re-check unmeasurable ({progress.unmeasurable_count.toLocaleString()})
						</AsyncButton>
					{/if}
				</div>
				<progress
					class="progress progress-primary block h-1.5 w-full"
					value={progressPct}
					max="100"
					aria-label="Background audio analysis progress"
				></progress>
			</Card>
		{/if}

		{#if receiptCells.length > 0}
			<ReceiptStrip cells={receiptCells} label="Audio health summary" />
		{/if}

		{#if visibleFilters.length > 0}
			<div
				class="flex flex-col gap-2.5 sm:flex-row sm:flex-wrap sm:items-center sm:justify-between"
			>
				<div
					class="flex flex-wrap items-center gap-1.5"
					role="group"
					aria-label="Filter audio health findings"
				>
					{#each visibleFilters as filter (filter.id)}
						{@const active = selectedCategory === filter.id}
						<button
							type="button"
							aria-pressed={active}
							onclick={() => (selectedCategory = filter.id)}
							class={[
								'inline-flex min-h-9 cursor-pointer items-center gap-1.5 rounded-field border px-2.5 py-1.5 font-mono text-xs transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus max-sm:min-h-11',
								active
									? 'border-primary bg-selected font-semibold text-base-content'
									: 'border-edge bg-base-200 text-muted hover:bg-base-300 hover:text-base-content'
							]}
						>
							<span>{filter.label}</span>
							<span
								class={[
									'tabular-nums font-semibold',
									filter.count > 0 && filter.tone === 'error' && 'text-error',
									filter.count > 0 && filter.tone === 'warning' && 'text-warning',
									filter.count > 0 && filter.tone === 'info' && 'text-info',
									filter.tone === 'default' && active && 'text-primary'
								]}
							>
								{filter.count.toLocaleString()}
							</span>
						</button>
					{/each}
					{#if cleanChecksCount > 0 && totalFindings > 0}
						<StatusChip size="xs" tone="success">{cleanChecksCount} checks clean</StatusChip>
					{/if}
				</div>

				<div class="flex flex-wrap items-center gap-2">
					{#if recentlyDismissed.length > 0}
						<Button
							variant="ghost"
							size="xs"
							icon={Undo2}
							aria-pressed={showDismissed}
							onclick={() => (showDismissed = !showDismissed)}
						>
							{showDismissed ? 'Hide dismissed' : `Show dismissed (${recentlyDismissed.length})`}
						</Button>
					{/if}
					<SegmentedChoice
						label="View grouping"
						size="xs"
						options={GROUP_OPTIONS}
						bind:value={groupBy}
					/>
				</div>
			</div>
		{/if}

		{#if showDismissed && recentlyDismissed.length > 0}
			<Card variant="bordered" padding="sm" class="gap-2">
				<p class="font-mono text-xs font-semibold tracking-wider text-muted uppercase">
					Dismissed findings
				</p>
				<ul class="divide-y divide-line">
					{#each recentlyDismissed as rec (rec.key)}
						<li class="flex flex-wrap items-center justify-between gap-2 py-2 first:pt-0 last:pb-0">
							<div class="min-w-0">
								<p class="truncate text-xs font-semibold">{rec.label}</p>
								<p class="font-mono text-[0.6875rem] text-muted">
									{issueBadge(rec.category).label}
								</p>
							</div>
							<AsyncButton
								variant="outline"
								size="xs"
								icon={Undo2}
								pending={restoringKey === rec.key}
								onclick={() => handleRestore(rec)}
							>
								Restore
							</AsyncButton>
						</li>
					{/each}
				</ul>
			</Card>
		{/if}

		<div aria-busy={healthQuery.isPlaceholderData} class="space-y-4">
			{#if isEmpty}
				<Card variant="bordered" padding="md">
					<EmptyState
						icon={HeartPulse}
						title={selectedCategory === 'all'
							? 'Library audio healthy'
							: 'No findings in this category'}
						description={selectedCategory === 'all'
							? progress
								? `No corrupt, unreadable, playback-failed, or suspect files found across ${progress.measured_v3.toLocaleString()} analysed tracks.`
								: 'No corrupt, unreadable, playback-failed, or suspect files found.'
							: 'Switch to All findings to inspect other categories.'}
					/>
				</Card>
			{:else}
				<SelectionBar
					alwaysShow={true}
					count={selectedIds.length}
					statusText={selectionStatus}
					label="Bulk audio health actions"
					onclear={() => selectedTrackIds.clear()}
				>
					{#snippet meta()}
						<Button
							variant="ghost"
							size="sm"
							disabled={selectableTotal === 0 || allReplaceableSelected || noSource}
							onclick={selectAllReplaceable}
						>
							Select all <span class="max-sm:hidden">replaceable</span> ({selectableTotal})
						</Button>
					{/snippet}
					{#snippet actions()}
						<Button
							variant="outline"
							size="sm"
							loading={remeasuringBulk}
							disabled={selectedIds.length === 0 || remeasure.isPending}
							onclick={() => void handleBulkRemeasure()}
						>
							Re-measure
						</Button>
						<Button
							variant="primary"
							size="sm"
							disabled={selectedIds.length === 0 || noSource || replaceMut.isPending}
							title={noSource ? NO_SOURCE_TITLE : undefined}
							onclick={openBulkConfirm}
						>
							{selectedIds.length > 0 ? `Replace ${selectedIds.length}` : 'Replace selected'}
						</Button>
					{/snippet}
				</SelectionBar>

				{#if groupBy === 'album'}
					<Card variant="bordered" padding="none" class="overflow-hidden">
						<ul class="divide-y divide-line" data-testid="audio-health-album-list">
							{#each albumGroups as group (`${group.category}:${group.album_id}`)}
								{@const badge = issueBadge(group.category)}
								{@const firstTrack = group.tracks[0] ?? null}
								{@const dismissable = isDismissableCategory(group.category)}
								{@const albumActive = albumActiveFor(group.album_id)}
								{@const idleTracks = idleGroupTracks(group)}
								{@const groupSelected =
									idleTracks.length > 0 &&
									idleTracks.every((track) => selectedTrackIds.has(track.track_id))}
								{@const canSelectGroup = group.replaceable && albumActive == null && !noSource}
								<li
									class="flex flex-col gap-2.5 px-3.5 py-3 transition-colors md:flex-row md:items-center md:justify-between max-sm:px-3 {groupSelected
										? 'bg-selected'
										: ''}"
								>
									<div class="flex min-w-0 flex-1 items-center gap-2.5">
										<label
											class="inline-flex size-8 shrink-0 items-center justify-center max-sm:-mx-2 max-sm:-my-1.5 max-sm:size-11 pointer-coarse:size-11 {canSelectGroup
												? 'cursor-pointer'
												: 'cursor-default'}"
											aria-label={`Select ${group.album_title}`}
										>
											<input
												type="checkbox"
												class="checkbox checkbox-sm checkbox-primary"
												checked={groupSelected}
												disabled={!canSelectGroup}
												onchange={(event) => toggleAlbumSelection(group, event.currentTarget)}
											/>
										</label>
										<div class="min-w-0">
											<div class="flex flex-wrap items-center gap-2">
												<a
													class="truncate text-sm font-semibold underline decoration-line underline-offset-2 hover:text-primary"
													href={localAlbumHref(group.album_id)}
												>
													{group.album_title}
												</a>
												<StatusChip size="xs" tone={badge.tone}>{badge.label}</StatusChip>
											</div>
											<p class="truncate text-xs text-muted">
												{group.artist_name}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{albumGroupFact(group)}
											</p>
										</div>
									</div>

									<div
										class="flex shrink-0 flex-wrap items-center gap-1.5 max-sm:justify-start md:justify-end"
									>
										{#if firstTrack}
											<Button
												variant="ghost"
												size="xs"
												icon={Activity}
												loading={spekLoadingId === firstTrack.track_id}
												class="max-sm:min-h-11 pointer-coarse:min-h-11"
												onclick={() => void inspectTrackSpectrogram(firstTrack)}
											>
												Spectrum
											</Button>
										{/if}
										{#if dismissable}
											<AsyncButton
												variant="ghost"
												size="xs"
												icon={group.category === 'playback_failed' ? CheckCircle2 : EyeOff}
												class="max-sm:min-h-11 pointer-coarse:min-h-11"
												pending={dismissingKey === `album:${group.category}:${group.album_id}`}
												onclick={() => handleDismissAlbum(group)}
											>
												{group.category === 'playback_failed' ? 'Clear failures' : 'Known lo-fi'}
											</AsyncButton>
										{/if}
										{#if !group.replaceable}
											<Button
												variant="outline"
												size="xs"
												class="max-sm:min-h-11 pointer-coarse:min-h-11"
												href={localAlbumHref(group.album_id)}
											>
												{group.replace_block_reason === 'missing_edition'
													? 'Choose edition first'
													: 'Match album first'}
											</Button>
										{:else if albumActive}
											<StatusChip size="xs" tone={stageTone(albumActive.stage)}>
												{stageLabel(albumActive.stage)}
											</StatusChip>
											<Button
												variant="ghost"
												size="xs"
												href={withBasePath('/downloads')}
												class="max-sm:min-h-11 pointer-coarse:min-h-11"
											>
												Downloads
											</Button>
											{#if albumActive.is_health_replace}
												<AsyncButton
													variant="ghost"
													size="xs"
													class="max-sm:min-h-11 pointer-coarse:min-h-11"
													disabled={albumActive.stage === 'importing'}
													pending={cancellingAlbumTaskId === albumActive.task_id}
													onclick={() => handleCancelAlbum(group, albumActive.task_id)}
												>
													Cancel
												</AsyncButton>
											{/if}
										{:else}
											<AsyncButton
												variant="outline"
												size="xs"
												icon={Search}
												class="max-sm:min-h-11 pointer-coarse:min-h-11"
												disabled={noSource || idleTracks.length === 0}
												title={noSource ? NO_SOURCE_TITLE : undefined}
												pending={replacingAlbumId === group.album_id}
												onclick={() => handleReplaceAlbum(group, idleTracks)}
											>
												Replace {idleTracks.length}
												{idleTracks.length === 1 ? 'track' : 'tracks'}
											</AsyncButton>
										{/if}
									</div>
								</li>
							{/each}
						</ul>
					</Card>
				{:else}
					<Card variant="bordered" padding="none" class="overflow-hidden">
						<ul class="divide-y divide-line" data-testid="audio-health-list">
							{#each items as item (`${item.category}:${item.track_id}`)}
								{@const badge = issueBadge(item.category, item.unmeasurable_reason)}
								{@const dismissable = isDismissableCategory(item.category)}
								{@const isPlaybackFailure = item.category === 'playback_failed'}
								{@const trackActive = trackActiveFor(item)}
								{@const activeReplacement = activeForTrack(item)}
								{@const isSelected =
									selectedTrackIds.has(item.track_id) && activeReplacement == null}
								{@const canSelect = item.replaceable && activeReplacement == null && !noSource}
								<li
									class="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-2.5 px-3.5 py-3 transition-colors max-sm:gap-2 max-sm:px-3 {isSelected
										? 'bg-selected'
										: ''}"
								>
									<label
										class="inline-flex size-8 shrink-0 items-center justify-center max-sm:-mx-2 max-sm:-my-1.5 max-sm:size-11 pointer-coarse:size-11 {canSelect
											? 'cursor-pointer'
											: 'cursor-default'}"
										aria-label={`Select ${item.track_title}`}
									>
										<input
											type="checkbox"
											class="checkbox checkbox-sm checkbox-primary"
											checked={isSelected}
											disabled={!canSelect}
											onchange={(event) => toggleTrackSelection(item.track_id, event.currentTarget)}
										/>
									</label>

									<div class="flex min-w-0 flex-col gap-2">
										<div class="flex flex-wrap items-start justify-between gap-2 md:gap-x-3">
											<div class="min-w-0 flex-1 basis-[200px]">
												<p class="truncate text-sm font-semibold">{item.track_title}</p>
												<p class="mt-0.5 truncate text-xs text-muted">
													{item.artist_name}<span aria-hidden="true"> &nbsp;·&nbsp; </span>
													<a
														class="underline decoration-line underline-offset-2 hover:text-primary"
														href={localAlbumHref(item.album_id)}
													>
														{item.album_title}
													</a>
												</p>
												<p
													class="mt-0.5 truncate font-mono text-[0.6875rem] text-muted"
													title={item.relative_path}
												>
													{item.relative_path}
												</p>
											</div>

											<div class="flex max-w-full flex-wrap items-center gap-1.5 max-sm:w-full">
												<StatusChip size="xs" tone={badge.tone}>{badge.label}</StatusChip>
												{#if !item.replaceable}
													<Button
														variant="outline"
														size="xs"
														class="max-sm:min-h-11 pointer-coarse:min-h-11"
														href={localAlbumHref(item.album_id)}
														title={item.replace_block_reason === 'missing_edition'
															? 'Choose an edition on the album page before replacing.'
															: 'Match this album to MusicBrainz before replacing.'}
													>
														{item.replace_block_reason === 'missing_edition'
															? 'Choose edition first'
															: 'Match album first'}
													</Button>
												{:else if activeReplacement}
													<StatusChip size="xs" tone={stageTone(activeReplacement.stage)}>
														{stageLabel(activeReplacement.stage)}
													</StatusChip>
													<Button
														variant="ghost"
														size="xs"
														href={withBasePath('/downloads')}
														class="max-sm:min-h-11 pointer-coarse:min-h-11"
													>
														Downloads
													</Button>
													{#if trackActive?.is_health_replace}
														<AsyncButton
															variant="ghost"
															size="xs"
															class="max-sm:min-h-11 pointer-coarse:min-h-11"
															disabled={activeReplacement.stage === 'importing'}
															pending={cancellingTrackId === item.track_id}
															onclick={() => handleCancelTrack(item)}
														>
															Cancel
														</AsyncButton>
													{/if}
												{:else}
													<AsyncButton
														variant="outline"
														size="xs"
														icon={Search}
														class="max-sm:min-h-11 pointer-coarse:min-h-11"
														disabled={noSource}
														title={noSource ? NO_SOURCE_TITLE : undefined}
														pending={replacingTrackId === item.track_id}
														onclick={() => handleReplaceTrack(item)}
													>
														Find replacement
													</AsyncButton>
												{/if}
											</div>
										</div>

										<div class="flex flex-wrap items-center justify-between gap-1.5 md:gap-x-3">
											<p
												class="min-w-0 flex-1 basis-[220px] font-mono text-xs break-words text-muted"
											>
												{issueFact(item)}
											</p>
											<div
												class="flex flex-wrap items-center gap-1.5 max-sm:justify-start md:justify-end"
											>
												{#if item.category === 'suspect_transcode' || item.category === 'upsampled_hires' || item.category === 'corrupt_md5' || item.category === 'padded_bit_depth'}
													<Button
														variant="ghost"
														size="xs"
														icon={Activity}
														loading={spekLoadingId === item.track_id}
														class="max-sm:min-h-11 pointer-coarse:min-h-11"
														onclick={() => void inspectTrackSpectrogram(item)}
													>
														Spectrum
													</Button>
												{/if}
												{#if isPlaybackFailure}
													<AsyncButton
														variant="ghost"
														size="xs"
														icon={CheckCircle2}
														class="max-sm:min-h-11 pointer-coarse:min-h-11"
														pending={dismissingKey === `track:${item.category}:${item.track_id}`}
														disabled={dismissMut.isPending}
														onclick={() => handleDismissTrack(item)}
													>
														Clear failure
													</AsyncButton>
												{:else}
													<AsyncButton
														variant="ghost"
														size="xs"
														icon={RotateCcw}
														class="max-sm:min-h-11 pointer-coarse:min-h-11"
														pending={remeasuringId === item.track_id}
														disabled={remeasure.isPending}
														onclick={() => handleRemeasureTrack(item.track_id)}
													>
														Re-measure
													</AsyncButton>
												{/if}
												{#if dismissable && !isPlaybackFailure}
													<AsyncButton
														variant="ghost"
														size="xs"
														icon={EyeOff}
														class="max-sm:min-h-11 pointer-coarse:min-h-11"
														pending={dismissingKey === `track:${item.category}:${item.track_id}`}
														disabled={dismissMut.isPending}
														onclick={() => handleDismissTrack(item)}
													>
														Known lo-fi
													</AsyncButton>
												{/if}
											</div>
										</div>
									</div>
								</li>
							{/each}
						</ul>
					</Card>
				{/if}
			{/if}

			{#if !isEmpty && healthQuery.hasNextPage && !healthQuery.isPlaceholderData}
				<div class="flex justify-center">
					<Button
						variant="outline"
						size="sm"
						loading={healthQuery.isFetchingNextPage}
						onclick={() => void healthQuery.fetchNextPage()}
					>
						Load more
					</Button>
				</div>
			{/if}
		</div>
	</div>
</QueryBoundary>

{#if SpekDrawer && spekOpen && spekTarget}
	<SpekDrawer
		bind:open={spekOpen}
		source={spekTarget.source}
		title={spekTarget.title}
		subtitle={spekTarget.subtitle}
		codec={spekTarget.codec}
		bitDepth={spekTarget.bitDepth}
		sampleRate={spekTarget.sampleRate}
		onclose={() => (spekOpen = false)}
	/>
{/if}

<AudioHealthReplaceDialog
	bind:open={replaceDialogOpen}
	trackCount={pendingBulkIds.length}
	albumBreakdown={pendingAlbumBreakdown}
	skippedSummary={pendingSkippedSummary}
	onconfirm={confirmBulkReplace}
/>

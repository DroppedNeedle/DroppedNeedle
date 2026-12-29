<!--
	Library Management > Audio health tab (Working family: calm solid stock,
	zero background texture). Shows background audio analysis progress, a quiet
	ReceiptStrip folding zero-count checks, track vs album grouping, actionable
	controls (Known lo-fi dismissal with undo, Clear failure, Spectrogram
	inspector, Find replacement), and informational upsampled hi-res filtering.
-->
<script lang="ts">
	import type { Component } from 'svelte';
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
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { localAlbumHref } from '$lib/utils/entityRoutes';

	import {
		createDismissAudioHealthMutation,
		createRemeasureAudioHealthMutation,
		createRestoreAudioHealthMutation,
		getAudioHealthQuery,
		type AudioHealthAlbumGroup,
		type AudioHealthCategory,
		type AudioHealthDismissalCategory,
		type AudioHealthGroupBy,
		type AudioHealthItem
	} from '../queries/AudioHealthQueries.svelte';

	interface DismissedRecord {
		readonly key: string;
		readonly label: string;
		readonly track_id?: string;
		readonly album_id?: string;
		readonly category: AudioHealthDismissalCategory;
	}

	const MAX_STORED_DISMISSALS = 50;
	const DISMISSAL_CATS = new Set<AudioHealthDismissalCategory>([
		'suspect_transcode',
		'padded_bit_depth',
		'upsampled_hires',
		'playback_failed'
	]);

	function parseDismissedRecords(raw: string | null): DismissedRecord[] {
		if (!raw) return [];
		try {
			const parsed = JSON.parse(raw) as unknown;
			if (!Array.isArray(parsed)) return [];
			const out: DismissedRecord[] = [];
			for (const entry of parsed) {
				if (typeof entry !== 'object' || entry === null) continue;
				const rec = entry as Record<string, unknown>;
				if (
					typeof rec.key !== 'string' ||
					typeof rec.label !== 'string' ||
					typeof rec.category !== 'string' ||
					!DISMISSAL_CATS.has(rec.category as AudioHealthDismissalCategory)
				) {
					continue;
				}
				out.push({
					key: rec.key,
					label: rec.label,
					track_id: typeof rec.track_id === 'string' ? rec.track_id : undefined,
					album_id: typeof rec.album_id === 'string' ? rec.album_id : undefined,
					category: rec.category as AudioHealthDismissalCategory
				});
			}
			return out.slice(0, MAX_STORED_DISMISSALS);
		} catch {
			return [];
		}
	}

	const dismissedChoice = createUserChoice<DismissedRecord[]>({
		keyPrefix: 'droppedneedle_audio_health_dismissed',
		fallback: [],
		parse: parseDismissedRecords
	});

	let selectedCategory = $state<AudioHealthCategory>('all');
	let groupBy = $state<AudioHealthGroupBy>('track');
	let remeasuringId = $state<string | null>(null);
	let remeasuringAll = $state(false);
	let dismissingKey = $state<string | null>(null);
	let restoringKey = $state<string | null>(null);
	let showDismissed = $state(false);
	const recentlyDismissed = $derived(dismissedChoice.value);

	function setRecentlyDismissed(next: DismissedRecord[]): void {
		dismissedChoice.set(next.slice(0, MAX_STORED_DISMISSALS));
	}

	const healthQuery = getAudioHealthQuery(
		() => selectedCategory,
		() => authStore.isAdmin,
		() => groupBy
	);
	const remeasure = createRemeasureAudioHealthMutation();
	const dismissMut = createDismissAudioHealthMutation();
	const restoreMut = createRestoreAudioHealthMutation();

	const firstPage = $derived(healthQuery.data?.pages[0] ?? null);
	const progress = $derived(firstPage?.progress ?? null);
	const counts = $derived(firstPage?.counts ?? null);
	const items = $derived<AudioHealthItem[]>(
		healthQuery.data?.pages.flatMap((page) => page.items) ?? []
	);
	const albumGroups = $derived<AudioHealthAlbumGroup[]>(
		healthQuery.data?.pages.flatMap((page) => page.albums ?? []) ?? []
	);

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

	interface CategoryFilter {
		readonly id: AudioHealthCategory;
		readonly label: string;
		readonly count: number;
		readonly tone: 'default' | 'error' | 'warning' | 'info';
		readonly informational?: boolean;
	}

	const allCategoryFilters = $derived<CategoryFilter[]>(
		counts
			? [
					{ id: 'all', label: 'All findings', count: totalFindings, tone: 'default' },
					{ id: 'corrupt_md5', label: 'Corrupt MD5', count: counts.corrupt_md5, tone: 'error' },
					{
						id: 'unmeasurable',
						label: 'Truncated / unreadable',
						count: counts.unmeasurable,
						tone: 'error'
					},
					{
						id: 'playback_failed',
						label: 'Playback failures (30d)',
						count: counts.playback_failed,
						tone: 'warning'
					},
					{
						id: 'suspect_transcode',
						label: 'Suspect transcodes',
						count: counts.suspect_transcode,
						tone: 'warning'
					},
					{
						id: 'padded_bit_depth',
						label: 'Padded 24-bit',
						count: counts.padded_bit_depth,
						tone: 'info'
					},
					{
						id: 'upsampled_hires',
						label: 'Upsampled hi-res (info)',
						count: upsampledCount,
						tone: 'info',
						informational: true
					}
				]
			: []
	);

	// Fold zero-count non-selected categories into a quiet "N checks clean" summary.
	const visibleFilters = $derived(
		allCategoryFilters.filter((f) => f.id === 'all' || f.count > 0 || f.id === selectedCategory)
	);
	const cleanChecksCount = $derived(
		allCategoryFilters.filter((f) => f.id !== 'all' && !f.informational && f.count === 0).length
	);

	const receiptCells = $derived.by(() => {
		if (!counts) return [];
		const list: { figure: string; label: string; total?: boolean }[] = [
			{ figure: attentionCount.toLocaleString(), label: 'Needs attention', total: true },
			{ figure: totalFindings.toLocaleString(), label: 'Active findings' }
		];
		if (cleanChecksCount > 0) {
			list.push({
				figure: `${cleanChecksCount} / 5`,
				label: 'Clean checks'
			});
		}
		if (upsampledCount > 0) {
			list.push({
				figure: upsampledCount.toLocaleString(),
				label: 'Upsampled hi-res (info)'
			});
		}
		return list;
	});

	const GROUP_OPTIONS: { value: AudioHealthGroupBy; label: string }[] = [
		{ value: 'track', label: 'Tracks' },
		{ value: 'album', label: 'Group by album' }
	];

	function isDismissableCategory(cat: AudioHealthCategory): cat is AudioHealthDismissalCategory {
		return (
			cat === 'suspect_transcode' ||
			cat === 'padded_bit_depth' ||
			cat === 'upsampled_hires' ||
			cat === 'playback_failed'
		);
	}

	function issueBadge(
		category: AudioHealthCategory,
		unmeasurableReason?: AudioHealthItem['unmeasurable_reason']
	): { label: string; tone: 'error' | 'warning' | 'info' | 'neutral' } {
		switch (category) {
			case 'corrupt_md5':
				return { label: 'Corrupt MD5', tone: 'error' };
			case 'unmeasurable':
				return {
					label: unmeasurableReason === 'truncated' ? 'Truncated' : 'Unreadable',
					tone: 'error'
				};
			case 'playback_failed':
				return { label: 'Playback failed', tone: 'warning' };
			case 'suspect_transcode':
				return { label: 'Suspect transcode', tone: 'warning' };
			case 'padded_bit_depth':
				return { label: 'Padded 24-bit', tone: 'info' };
			case 'upsampled_hires':
				return { label: 'Upsampled hi-res', tone: 'info' };
			default:
				return { label: 'Issue', tone: 'neutral' };
		}
	}

	function issueFact(item: AudioHealthItem): string {
		switch (item.category) {
			case 'corrupt_md5':
				return 'STREAMINFO MD5 mismatch (possible bitrot or damaged frame)';
			case 'unmeasurable': {
				switch (item.unmeasurable_reason) {
					case 'truncated':
						return 'Truncated stream (ended before expected frame count)';
					case 'out_of_time':
						return 'Analysis timed out before finishing';
					case 'reshaped':
						return 'File format or channel layout changed mid-stream';
					default:
						return 'Undecodable audio stream';
				}
			}
			case 'playback_failed': {
				const n = item.playback_fail_count ?? 1;
				return `Failed ${n} ${n === 1 ? 'time' : 'times'} during playback in the last 30 days`;
			}
			case 'suspect_transcode': {
				const parts: string[] = [];
				if (item.spectral_cutoff_hz != null) {
					parts.push(`${(item.spectral_cutoff_hz / 1000).toFixed(1)} kHz cliff`);
				} else {
					parts.push('Sharp high-frequency cutoff');
				}
				if (item.transcode_confidence != null) {
					parts.push(`${Math.round(item.transcode_confidence * 100)}% confidence`);
				}
				return parts.join(' · ');
			}
			case 'padded_bit_depth': {
				const eff = item.effective_bit_depth ?? 16;
				const container = item.bit_depth ?? 24;
				const fmt = item.file_format ? ` ${item.file_format.toUpperCase()}` : '';
				return `${eff}-bit audio zero-padded in ${container}-bit${fmt}`;
			}
			case 'upsampled_hires': {
				const rateKhz = item.sample_rate ? `${(item.sample_rate / 1000).toFixed(1)} kHz` : 'hi-res';
				const cut = item.spectral_cutoff_hz
					? `band-limited near ${(item.spectral_cutoff_hz / 1000).toFixed(1)} kHz`
					: 'no energy above CD band';
				return `Informational: ${rateKhz} file ${cut}`;
			}
			default:
				return item.relative_path;
		}
	}

	function albumGroupFact(group: AudioHealthAlbumGroup): string {
		const parts = [`${group.track_count} ${group.track_count === 1 ? 'track' : 'tracks'}`];
		if (group.median_cutoff_hz != null) {
			parts.push(`median ${(group.median_cutoff_hz / 1000).toFixed(1)} kHz cliff`);
		}
		if (group.median_confidence != null) {
			parts.push(`${Math.round(group.median_confidence * 100)}% confidence`);
		}
		return parts.join(' · ');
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
			{:else if groupBy === 'album'}
				<Card variant="bordered" padding="none" class="overflow-hidden">
					<ul class="divide-y divide-line" data-testid="audio-health-album-list">
						{#each albumGroups as group (`${group.category}:${group.album_id}`)}
							{@const badge = issueBadge(group.category)}
							{@const firstTrack = group.tracks[0] ?? null}
							{@const dismissable = isDismissableCategory(group.category)}
							<li class="flex flex-col gap-2.5 px-3.5 py-3">
								<div class="flex flex-col gap-2 md:flex-row md:items-center md:justify-between">
									<div class="min-w-0">
										<div class="flex flex-wrap items-center gap-2">
											<p class="truncate text-sm font-semibold">{group.album_title}</p>
											<StatusChip size="xs" tone={badge.tone}>{badge.label}</StatusChip>
										</div>
										<p class="truncate text-xs text-muted">
											{group.artist_name}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>{albumGroupFact(group)}
										</p>
									</div>

									<div class="flex shrink-0 flex-wrap items-center gap-1.5">
										{#if firstTrack}
											<Button
												variant="outline"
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
												variant="outline"
												size="xs"
												icon={group.category === 'playback_failed' ? CheckCircle2 : EyeOff}
												class="max-sm:min-h-11 pointer-coarse:min-h-11"
												pending={dismissingKey === `album:${group.category}:${group.album_id}`}
												onclick={() => handleDismissAlbum(group)}
											>
												{group.category === 'playback_failed' ? 'Clear failures' : 'Known lo-fi'}
											</AsyncButton>
										{/if}
										<Button
											variant="outline"
											size="xs"
											icon={Search}
											class="max-sm:min-h-11 pointer-coarse:min-h-11"
											href={localAlbumHref(group.album_id)}
										>
											Find replacement
										</Button>
									</div>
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
							<li
								class="grid grid-cols-1 items-center gap-2 px-3.5 py-3 md:grid-cols-[minmax(0,1.4fr)_auto_minmax(0,1.2fr)_auto] md:gap-3"
							>
								<div class="min-w-0">
									<p class="truncate text-sm font-semibold">{item.track_title}</p>
									<p class="truncate text-xs text-muted">
										{item.artist_name}<span aria-hidden="true">
											&nbsp;·&nbsp;
										</span>{item.album_title}
									</p>
									<p
										class="mt-0.5 truncate font-mono text-[0.6875rem] text-muted"
										title={item.relative_path}
									>
										{item.relative_path}
									</p>
								</div>

								<div class="justify-self-start">
									<StatusChip size="xs" tone={badge.tone}>{badge.label}</StatusChip>
								</div>

								<p class="min-w-0 font-mono text-xs break-words text-muted">
									{issueFact(item)}
								</p>

								<div class="flex shrink-0 flex-wrap items-center gap-1.5 md:justify-end">
									{#if item.category === 'suspect_transcode' || item.category === 'upsampled_hires' || item.category === 'corrupt_md5' || item.category === 'padded_bit_depth'}
										<Button
											variant="outline"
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
											variant="outline"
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
											variant="outline"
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
											variant="outline"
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
									<Button
										variant="outline"
										size="xs"
										icon={Search}
										class="max-sm:min-h-11 pointer-coarse:min-h-11"
										href={localAlbumHref(item.album_id)}
									>
										Find replacement
									</Button>
								</div>
							</li>
						{/each}
					</ul>
				</Card>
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

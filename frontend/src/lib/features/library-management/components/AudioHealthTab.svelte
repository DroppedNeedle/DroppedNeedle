<!--
	Library Management > Audio health tab (Working family: calm solid stock,
	zero background texture, strictly read-only diagnostics). Shows v3
	backfill progress, interactive category filter counts, and keyset-paged
	findings with per-row Re-measure and album links.
-->
<script lang="ts">
	import { ExternalLink, HeartPulse, RotateCcw } from 'lucide-svelte';

	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { localAlbumHref } from '$lib/utils/entityRoutes';

	import {
		createRemeasureAudioHealthMutation,
		getAudioHealthQuery,
		type AudioHealthCategory,
		type AudioHealthItem
	} from '../queries/AudioHealthQueries.svelte';

	let selectedCategory = $state<AudioHealthCategory>('all');
	let remeasuringId = $state<string | null>(null);
	let remeasuringAll = $state(false);

	const healthQuery = getAudioHealthQuery(
		() => selectedCategory,
		() => authStore.isAdmin
	);
	const remeasure = createRemeasureAudioHealthMutation();

	const firstPage = $derived(healthQuery.data?.pages[0] ?? null);
	const progress = $derived(firstPage?.progress ?? null);
	const counts = $derived(firstPage?.counts ?? null);
	const items = $derived<AudioHealthItem[]>(
		healthQuery.data?.pages.flatMap((page) => page.items) ?? []
	);

	const totalFindings = $derived(
		counts
			? counts.corrupt_md5 +
					counts.unmeasurable +
					counts.playback_failed +
					counts.suspect_transcode +
					counts.padded_bit_depth
			: 0
	);

	const progressPct = $derived.by(() => {
		if (!progress || progress.total_indexed <= 0) return 100;
		return Math.min(100, Math.round((progress.measured_v3 / progress.total_indexed) * 100));
	});

	interface FilterTile {
		id: AudioHealthCategory;
		label: string;
		count: number;
		tone: 'default' | 'error' | 'warning' | 'info';
	}

	const filterTiles = $derived<FilterTile[]>(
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
						label: 'Playback failures',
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
					}
				]
			: []
	);

	function issueBadge(item: AudioHealthItem): {
		label: string;
		tone: 'error' | 'warning' | 'info' | 'neutral';
	} {
		switch (item.category) {
			case 'corrupt_md5':
				return { label: 'Corrupt MD5', tone: 'error' };
			case 'unmeasurable':
				return {
					label: item.unmeasurable_reason === 'truncated' ? 'Truncated' : 'Unreadable',
					tone: 'error'
				};
			case 'playback_failed':
				return { label: 'Playback failed', tone: 'warning' };
			case 'suspect_transcode':
				return { label: 'Suspect transcode', tone: 'warning' };
			case 'padded_bit_depth':
				return { label: 'Padded 24-bit', tone: 'info' };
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
						return 'Measurement timed out before finishing';
					case 'reshaped':
						return 'File changed on disk during measurement';
					default:
						return 'Undecodable audio stream';
				}
			}
			case 'playback_failed': {
				const n = item.playback_fail_count ?? 1;
				return `Failed ${n} ${n === 1 ? 'time' : 'times'} during playback`;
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
			default:
				return item.relative_path;
		}
	}

	async function handleRemeasureTrack(trackId: string): Promise<void> {
		remeasuringId = trackId;
		try {
			const res = await remeasure.mutateAsync({ track_ids: [trackId] });
			toastStore.show({
				message:
					res.cleared > 0
						? 'Queued track for re-measurement.'
						: 'Track is already queued for measurement.',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not queue track for re-measurement.');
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
						? `Queued ${res.cleared.toLocaleString()} unmeasurable ${res.cleared === 1 ? 'track' : 'tracks'} for re-measurement.`
						: 'No unmeasurable tracks needed clearing.',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, 'Could not queue unmeasurable tracks.');
		} finally {
			remeasuringAll = false;
		}
	}
</script>

<QueryBoundary query={healthQuery} what="audio health diagnostics">
	{#snippet loading()}
		<div class="space-y-4">
			<div class="skeleton h-20 rounded-box"></div>
			<div class="grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-6">
				{#each { length: 6 }, i (i)}
					<div class="skeleton h-16 rounded-field"></div>
				{/each}
			</div>
			<div class="skeleton h-64 rounded-box"></div>
		</div>
	{/snippet}

	<div class="space-y-4" data-testid="audio-health-tab">
		{#if progress}
			<Card variant="bordered" padding="sm" class="gap-2">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div class="min-w-0">
						<p class="text-sm font-semibold">Background forensics backfill (v3)</p>
						<p class="font-mono text-xs text-muted tabular-nums">
							{progress.measured_v3.toLocaleString()} / {progress.total_indexed.toLocaleString()}
							indexed tracks measured ({progressPct}%)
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
					aria-label="Audio forensics backfill progress"
				></progress>
			</Card>
		{/if}

		{#if filterTiles.length > 0}
			<div
				class="grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-6"
				role="group"
				aria-label="Filter audio health findings"
			>
				{#each filterTiles as tile (tile.id)}
					{@const active = selectedCategory === tile.id}
					<button
						type="button"
						aria-pressed={active}
						onclick={() => (selectedCategory = tile.id)}
						class={[
							'flex min-h-11 cursor-pointer flex-col justify-between gap-1 rounded-field border px-3 py-2.5 text-left transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus',
							active
								? 'border-primary bg-selected text-base-content'
								: 'border-edge bg-base-200 text-base-content hover:bg-base-300'
						]}
					>
						<span
							class={[
								'font-display text-2xl leading-none tabular-nums',
								tile.count > 0 && tile.tone === 'error' && 'text-error',
								tile.count > 0 && tile.tone === 'warning' && 'text-warning',
								tile.count > 0 && tile.tone === 'info' && 'text-info',
								tile.tone === 'default' && active && 'text-primary'
							]}
						>
							{tile.count.toLocaleString()}
						</span>
						<span class="font-mono text-[0.6875rem] leading-tight text-muted">
							{tile.label}
						</span>
					</button>
				{/each}
			</div>
		{/if}

		<div aria-busy={healthQuery.isPlaceholderData} class="space-y-4">
			{#if items.length === 0}
				<Card variant="bordered" padding="md">
					<EmptyState
						icon={HeartPulse}
						title={selectedCategory === 'all'
							? 'Library audio healthy'
							: 'No findings in this category'}
						description={selectedCategory === 'all'
							? progress
								? `No corrupt, unreadable, playback-failed, or suspect files found across ${progress.measured_v3.toLocaleString()} measured tracks.`
								: 'No corrupt, unreadable, playback-failed, or suspect files found.'
							: 'Switch to All findings to inspect other categories.'}
					/>
				</Card>
			{:else}
				<Card variant="bordered" padding="none" class="overflow-hidden">
					<ul class="divide-y divide-line" data-testid="audio-health-list">
						{#each items as item (`${item.category}:${item.track_id}`)}
							{@const badge = issueBadge(item)}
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
									<Button
										variant="outline"
										size="xs"
										icon={ExternalLink}
										class="max-sm:min-h-11 pointer-coarse:min-h-11"
										href={localAlbumHref(item.album_id)}
									>
										Album
									</Button>
								</div>
							</li>
						{/each}
					</ul>
				</Card>

				{#if healthQuery.hasNextPage && !healthQuery.isPlaceholderData}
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
			{/if}
		</div>
	</div>
</QueryBoundary>

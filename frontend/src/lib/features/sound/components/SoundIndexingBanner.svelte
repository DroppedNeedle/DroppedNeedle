<!--
	Indexing state for /sound:
	- `compact={false}` (`analysed_count === 0`): full warm-up StatRow + flat real-fraction progress card.
	- `compact={true}` (`analysed_count > 0 && remaining_count > 0`): slim flat bordered strip above live working tabs.
	Only animates "Analysing" when genuinely actively indexing (never pulses on an empty or idle library).
-->
<script lang="ts">
	import Card from '$lib/ui/Card.svelte';
	import LiveUpdatingBadge from '$lib/ui/LiveUpdatingBadge.svelte';
	import StatRow, { type Stat } from '$lib/ui/StatRow.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import type { SoundStatusResponse } from '../queries/soundQueries.svelte';

	interface Props {
		status: SoundStatusResponse;
		compact?: boolean;
	}

	let { status, compact = false }: Props = $props();

	const total = $derived(
		Math.max(status.total_tracks, status.analysed_count + status.remaining_count)
	);
	const pct = $derived(
		total > 0 ? Math.min(100, Math.round((status.analysed_count / total) * 100)) : 0
	);
	const activelyIndexing = $derived(
		status.is_indexing && !status.paused && status.remaining_count > 0 && total > 0
	);

	const stats = $derived<Stat[]>([
		{ label: 'Analysed', value: status.analysed_count.toLocaleString(), accent: true },
		{ label: 'To go', value: status.remaining_count.toLocaleString() },
		{ label: 'Albums mapped', value: status.albums_mapped.toLocaleString() }
	]);
</script>

{#if compact}
	<Card variant="bordered" padding="sm" as="section" aria-label="Sound analysis progress">
		<div class="flex flex-col gap-2">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<div class="flex flex-wrap items-center gap-2.5">
					{#if status.paused}
						<StatusChip tone="warning" size="sm">Paused</StatusChip>
					{:else if activelyIndexing}
						<LiveUpdatingBadge label="Analysing" />
					{:else}
						<StatusChip tone="neutral" size="sm">Waiting</StatusChip>
					{/if}
					<span class="font-mono text-xs font-semibold tabular-nums text-base-content">
						{status.analysed_count.toLocaleString()} of {total.toLocaleString()} analysed
						<span aria-hidden="true">&nbsp;·&nbsp;</span>
						{pct}%
					</span>
				</div>
				<span class="font-mono text-xs text-muted">Yields to scans and playback</span>
			</div>
			<div class="dn-sound-bar" aria-hidden="true">
				<div class="dn-sound-bar__fill" style:width="{pct}%"></div>
			</div>
		</div>
	</Card>
{:else}
	<Card variant="bordered" padding="lg" as="section" aria-label="Sound analysis warm-up">
		<div class="space-y-5">
			<div class="flex flex-wrap items-center justify-between gap-3">
				<div class="space-y-1">
					<h2 class="text-xl text-base-content">
						{total === 0 ? 'Waiting for library tracks' : 'Listening to your library'}
					</h2>
					<p class="text-sm text-muted">
						{#if total === 0}
							Scan a local music folder to start analysing tracks. Sound Map, Journeys, Alchemy,
							Clock, and Tags unlock automatically as tracks finish.
						{:else}
							Analysing your local files. Tabs unlock automatically as tracks finish - Sound Alchemy
							and Sound Tags after your first track, Journeys after two, and the Sound Map after
							five albums.
						{/if}
					</p>
				</div>
				{#if status.paused}
					<StatusChip tone="warning" size="sm">Paused</StatusChip>
				{:else if activelyIndexing}
					<LiveUpdatingBadge label="Analysing" />
				{:else}
					<StatusChip tone="neutral" size="sm">
						{total === 0 ? 'No tracks yet' : 'Idle'}
					</StatusChip>
				{/if}
			</div>

			<StatRow {stats} label="Sound analysis counts" />

			<div class="space-y-2">
				<div class="flex items-center justify-between font-mono text-xs tabular-nums text-muted">
					<span>
						{status.analysed_count.toLocaleString()} of {total.toLocaleString()}
						{total === 1 ? 'track' : 'tracks'} ({pct}%)
					</span>
					<span>Yields to scans and playback</span>
				</div>
				<div
					class="dn-sound-bar"
					role="progressbar"
					aria-label="Tracks analysed"
					aria-valuenow={pct}
					aria-valuemin={0}
					aria-valuemax={100}
				>
					<div class="dn-sound-bar__fill" style:width="{pct}%"></div>
				</div>
			</div>
		</div>
	</Card>
{/if}

<style>
	.dn-sound-bar {
		height: 0.375rem;
		width: 100%;
		overflow: hidden;
		border-radius: 9999px;
		background-color: var(--color-base-300);
	}
	.dn-sound-bar__fill {
		height: 100%;
		background-color: var(--color-secondary);
		transition: width 220ms ease-out;
	}
	@media (prefers-reduced-motion: reduce) {
		.dn-sound-bar__fill {
			transition: none;
		}
	}
</style>

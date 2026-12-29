<!--
	Lazy-loaded Steerable Queue DJ popover panel shared by Turntable.svelte and
	Player.svelte. Keeps queueDj.svelte.ts completely off Home and Listening Room
	initial bundles until the user opens the DJ control.
-->
<script lang="ts">
	import { onMount } from 'svelte';
	import { AudioWaveform, RefreshCw, Undo2 } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import {
		DJ_ARC_DIRECTION_OPTIONS,
		DJ_DRIFT_OPTIONS,
		DJ_FAMILIARITY_OPTIONS,
		QUEUE_DJ_MODES,
		queueDj
	} from '$lib/features/player/state/queueDj.svelte';

	interface Props {
		onopenqueue?: () => void;
		onclose?: () => void;
	}

	let { onopenqueue, onclose }: Props = $props();

	onMount(() => {
		queueDj.ensureRunning();
	});

	const isActive = $derived(queueDj.mode !== 'off');
	const isPaused = $derived(
		queueDj.jamPaused || queueDj.radioPaused || queueDj.repeatOnePaused || queueDj.repeatQueuePaused
	);
</script>

<div class="dn-dj-pop space-y-3" aria-label="Steerable Queue DJ">
	<div class="flex items-center justify-between gap-2">
		<div class="flex items-center gap-1.5">
			<AudioWaveform class="size-3.5 shrink-0 text-secondary" aria-hidden="true" />
			<span class="dn-dj-pop__heading">Queue DJ</span>
			{#if isPaused}
				<StatusChip tone="sound" size="xs">Paused</StatusChip>
			{/if}
		</div>
		<div class="flex items-center gap-1">
			{#if queueDj.canUndo && !queueDj.jamPaused}
				<Button
					variant="ghost"
					size="xs"
					icon={Undo2}
					title={queueDj.lastUndoLabel ?? 'Undo last DJ picks'}
					onclick={() => queueDj.undo()}
				>
					Undo
				</Button>
			{/if}
			{#if onopenqueue}
				<Button
					variant="caps-link"
					size="xs"
					onclick={() => {
						onclose?.();
						onopenqueue();
					}}
				>
					Queue
				</Button>
			{/if}
		</div>
	</div>

	<div class="flex flex-wrap gap-1.5" role="group" aria-label="Queue DJ mode">
		{#each QUEUE_DJ_MODES as option (option.id)}
			{@const selected = queueDj.mode === option.id}
			<Button
				variant="neutral"
				size="xs"
				pill
				active={selected}
				aria-pressed={selected}
				title={option.hint}
				class="dn-dj-pill {option.id !== 'off' ? 'dn-dj-pill--sound' : ''}"
				onclick={() => queueDj.setMode(option.id)}
			>
				{option.label}
			</Button>
		{/each}
	</div>

	{#if isActive && !queueDj.jamPaused}
		<div class="space-y-2 border-t border-line pt-2.5">
			{#if queueDj.mode === 'arc'}
				<div class="flex items-center justify-between gap-2">
					<span class="dn-dj-pop__label">Energy</span>
					<SegmentedChoice
						label="Arc direction"
						size="xs"
						options={DJ_ARC_DIRECTION_OPTIONS}
						value={queueDj.arcDirection}
						onchange={(next) => queueDj.setArcDirection(next)}
					/>
				</div>
			{/if}
			<div class="flex items-center justify-between gap-2">
				<span class="dn-dj-pop__label">Drift</span>
				<SegmentedChoice
					label="Acoustic drift"
					size="xs"
					options={DJ_DRIFT_OPTIONS}
					value={queueDj.drift}
					onchange={(next) => queueDj.setDrift(next)}
				/>
			</div>
			<div class="flex items-center justify-between gap-2">
				<span class="dn-dj-pop__label">Familiarity</span>
				<SegmentedChoice
					label="Track familiarity"
					size="xs"
					options={DJ_FAMILIARITY_OPTIONS}
					value={queueDj.familiarity}
					onchange={(next) => queueDj.setFamiliarity(next)}
				/>
			</div>
			{#if queueDj.mode === 'scout'}
				<ToggleRow
					leading
					label="Include 30s previews"
					bind:checked={
						() => queueDj.scoutIncludePreviews, (on) => queueDj.setScoutIncludePreviews(on)
					}
				/>
			{/if}
		</div>
	{/if}

	<div class="flex min-h-5 items-center justify-between gap-2 border-t border-line pt-2">
		<span class="min-w-0 truncate text-xs text-muted" role="status" title={queueDj.statusLine}>
			{queueDj.statusLine}
		</span>
		<div class="flex shrink-0 items-center gap-1.5">
			{#if queueDj.canRelockFreeze}
				<Button variant="caps-link" size="xs" onclick={() => queueDj.relockFreeze()}>
					Re-lock
				</Button>
			{/if}
			{#if queueDj.hasUpcomingDjPick && !queueDj.jamPaused}
				<Button
					variant="outline"
					size="xs"
					icon={RefreshCw}
					loading={queueDj.swappingEntryId !== null}
					onclick={() => void queueDj.swapNextPick()}
				>
					Swap next
				</Button>
			{/if}
		</div>
	</div>
</div>

<style>
	.dn-dj-pop__heading,
	.dn-dj-pop__label {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-dj-pop :global(.dn-dj-pill.btn-active) {
		--btn-bg: var(--dn-selected);
		--btn-fg: var(--color-base-content);
		--btn-border: var(--dn-edge);
		background-color: var(--dn-selected);
		border-color: var(--dn-edge);
		box-shadow: inset 0 0 0 1px var(--dn-edge);
	}
	.dn-dj-pop :global(.dn-dj-pill--sound.btn-active) {
		--btn-bg: var(--dn-selected);
		--btn-fg: var(--color-secondary);
		--btn-border: var(--color-secondary);
		background-color: var(--dn-selected);
		color: var(--color-secondary);
		border-color: var(--color-secondary);
		box-shadow: inset 0 0 0 1px var(--color-secondary);
	}
</style>

<!--
	Compact Queue DJ bar ("Tape Personalities") mounted lazily inside the Queue
	tab when Sound Analysis is enabled. Lets the listener pick one personality
	(Off, Bridge, Freeze, Deep Cut, Lineage, Arc, Timepiece, Scout), steer Drift
	and Familiarity, swap the next DJ pick in one click, see honest live status
	in a fixed-height row with zero layout jump, and undo the last DJ insertion.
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

	onMount(() => {
		queueDj.ensureRunning();
	});

	const isActive = $derived(queueDj.mode !== 'off');
	const isPaused = $derived(
		queueDj.jamPaused || queueDj.radioPaused || queueDj.repeatOnePaused || queueDj.repeatQueuePaused
	);
</script>

<section class="dn-dj-bar border-b border-line px-4 py-2.5" aria-label="Queue DJ">
	<div class="flex min-h-6 items-center gap-2">
		<AudioWaveform class="size-3.5 shrink-0 text-secondary" aria-hidden="true" />
		<span class="dn-dj-bar__heading">Queue DJ</span>
		{#if isPaused}
			<StatusChip tone="sound" size="xs">Paused</StatusChip>
		{/if}
		<span class="flex-1"></span>
		{#if queueDj.hasUpcomingDjPick && !queueDj.jamPaused}
			<Button
				variant="ghost"
				size="xs"
				icon={RefreshCw}
				loading={queueDj.swappingEntryId !== null}
				title="Swap next DJ pick"
				onclick={() => void queueDj.swapNextPick()}
			>
				Swap next
			</Button>
		{/if}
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
	</div>

	<div class="dn-dj-bar__pills-wrap">
		<div class="dn-dj-bar__pills" role="group" aria-label="Queue DJ mode">
			{#each QUEUE_DJ_MODES as option (option.id)}
				{@const selected = queueDj.mode === option.id}
				<Button
					variant="neutral"
					size="xs"
					pill
					active={selected}
					aria-pressed={selected}
					title={option.hint}
					class="dn-dj-pill shrink-0 {option.id !== 'off' ? 'dn-dj-pill--sound' : ''}"
					onclick={() => queueDj.setMode(option.id)}
				>
					{option.label}
				</Button>
			{/each}
		</div>
	</div>

	{#if isActive && !queueDj.jamPaused}
		<div class="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1.5">
			{#if queueDj.mode === 'arc'}
				<SegmentedChoice
					label="Arc direction"
					size="xs"
					options={DJ_ARC_DIRECTION_OPTIONS}
					value={queueDj.arcDirection}
					onchange={(next) => queueDj.setArcDirection(next)}
				/>
			{/if}
			<SegmentedChoice
				label="Acoustic drift"
				size="xs"
				options={DJ_DRIFT_OPTIONS}
				value={queueDj.drift}
				onchange={(next) => queueDj.setDrift(next)}
			/>
			<SegmentedChoice
				label="Track familiarity"
				size="xs"
				options={DJ_FAMILIARITY_OPTIONS}
				value={queueDj.familiarity}
				onchange={(next) => queueDj.setFamiliarity(next)}
			/>
		</div>
	{/if}

	<div class="mt-1.5 flex h-5 items-center gap-2 text-xs text-muted" role="status">
		<span class="min-w-0 flex-1 truncate" title={queueDj.statusLine}>{queueDj.statusLine}</span>
		{#if queueDj.canRelockFreeze}
			<Button variant="caps-link" size="xs" class="shrink-0" onclick={() => queueDj.relockFreeze()}>
				Re-lock
			</Button>
		{/if}
	</div>

	{#if queueDj.mode === 'scout' && !queueDj.jamPaused}
		<div class="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 border-t border-line/70 pt-2">
			<ToggleRow
				leading
				label="Include 30s previews"
				bind:checked={
					() => queueDj.scoutIncludePreviews, (on) => queueDj.setScoutIncludePreviews(on)
				}
			/>
			<span class="text-xs text-muted">Off plays full tracks on the server</span>
		</div>
	{/if}
</section>

<style>
	.dn-dj-bar__heading {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.2em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	.dn-dj-bar__pills-wrap {
		position: relative;
		margin-top: 0.5rem;
	}

	.dn-dj-bar__pills {
		display: flex;
		flex-wrap: nowrap;
		gap: 0.375rem;
		overflow-x: auto;
		scrollbar-width: none;
		padding-block: 0.125rem;
		padding-inline-end: 1.25rem;
		mask-image: linear-gradient(to right, #000 0%, #000 calc(100% - 1.5rem), transparent 100%);
		-webkit-mask-image: linear-gradient(
			to right,
			#000 0%,
			#000 calc(100% - 1.5rem),
			transparent 100%
		);
	}
	.dn-dj-bar__pills::-webkit-scrollbar {
		display: none;
	}
	@media (min-width: 640px) {
		.dn-dj-bar__pills {
			flex-wrap: wrap;
			overflow-x: visible;
			padding-inline-end: 0;
			mask-image: none;
			-webkit-mask-image: none;
		}
	}

	.dn-dj-bar :global(.dn-dj-pill) {
		position: relative;
	}
	.dn-dj-bar :global(.dn-dj-pill.btn-active) {
		--btn-bg: var(--dn-selected);
		--btn-fg: var(--color-base-content);
		--btn-border: var(--dn-edge);
		background-color: var(--dn-selected);
		border-color: var(--dn-edge);
		box-shadow: inset 0 0 0 1px var(--dn-edge);
	}
	.dn-dj-bar :global(.dn-dj-pill--sound.btn-active) {
		--btn-bg: var(--dn-selected);
		--btn-fg: var(--color-secondary);
		--btn-border: var(--color-secondary);
		background-color: var(--dn-selected);
		color: var(--color-secondary);
		border-color: var(--color-secondary);
		box-shadow: inset 0 0 0 1px var(--color-secondary);
	}

	/* 44px minimum touch target on coarse pointers without expanding pill visuals or clipping inside horizontal scroll */
	@media (pointer: coarse) {
		.dn-dj-bar__pills {
			min-height: 2.75rem;
			align-items: center;
			padding-block: 0.5rem;
			margin-block: -0.375rem;
		}
		.dn-dj-bar :global(.dn-dj-pill::before) {
			position: absolute;
			inset: -0.625rem -0.25rem;
			content: '';
		}
	}
</style>

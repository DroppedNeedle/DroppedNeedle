<!--
	Unified track-number-to-play cell shared across album, playlist, and remote
	track lists. Renders the mono tabular track index at rest, reveals a real
	play button on row hover or focus (and directly on hover-less touch screens),
	swaps to the acid/primary NowPlayingIndicator while active (revealing Pause
	on hover/focus), and keeps Play visible while paused so clicks toggle
	play/pause without restarting. Non-playable rows stay calm muted numbers (or
	a disabled button when `disabledButton` is set for approval-waiting rows).
	Uses scoped CSS so no arbitrary Tailwind utilities enter the global Home
	stylesheet.
-->
<script lang="ts">
	import { Play } from 'lucide-svelte';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';

	interface Props {
		/** Displayed mono track index (e.g. `1`, `"1.2"`). */
		index: string | number;
		/** True while this track is currently playing. */
		playing?: boolean;
		/** True while this track is the loaded current track and paused. */
		paused?: boolean;
		/** True when this track can start playback. */
		playable?: boolean;
		/** Accessible label for the play/resume trigger (e.g. "Play Song Name"). */
		label: string;
		/** Accessible label for the pause trigger while playing (e.g. "Pause Song Name"). */
		pauseLabel?: string;
		/** Accessible label for the disabled button state when `disabledButton` is true. */
		disabledLabel?: string;
		/** Render a disabled button instead of plain text when `!playable`. */
		disabledButton?: boolean;
		/** Width preset: `compact` for track numbers, `wide` for `disc.track` labels. */
		width?: 'compact' | 'wide';
		/** Layout classes only. */
		class?: string;
		onclick?: (event: MouseEvent) => void;
	}

	let {
		index,
		playing = false,
		paused = false,
		playable = true,
		label,
		pauseLabel,
		disabledLabel,
		disabledButton = false,
		width = 'compact',
		class: className = '',
		onclick
	}: Props = $props();

	const interactive = $derived((playable || playing || paused) && Boolean(onclick));
	const effectivePauseLabel = $derived(
		pauseLabel ?? (label.startsWith('Play ') ? `Pause ${label.slice(5)}` : 'Pause')
	);

	function handleClick(event: MouseEvent): void {
		event.stopPropagation();
		onclick?.(event);
	}
</script>

<span
	class="dn-tpc {className}"
	class:dn-tpc--wide={width === 'wide'}
	class:dn-tpc--playable={interactive}
	class:dn-tpc--playing={playing}
	class:dn-tpc--paused={paused}
>
	{#if playing}
		{#if interactive}
			<button
				type="button"
				class="dn-tpc__btn dn-tpc__btn--playing"
				aria-label={effectivePauseLabel}
				aria-pressed="true"
				onclick={handleClick}
			>
				<span class="dn-tpc__eq" aria-hidden="true">
					<NowPlayingIndicator color="bg-primary" />
				</span>
				<svg class="dn-tpc__icon dn-tpc__pause" viewBox="0 0 24 24" aria-hidden="true">
					<rect x="6" y="4" width="4" height="16" rx="1" />
					<rect x="14" y="4" width="4" height="16" rx="1" />
				</svg>
			</button>
		{:else}
			<span class="dn-tpc__playing">
				<NowPlayingIndicator color="bg-primary" />
			</span>
		{/if}
	{:else if paused && interactive}
		<button
			type="button"
			class="dn-tpc__btn dn-tpc__btn--paused"
			aria-label={label}
			aria-pressed="false"
			onclick={handleClick}
		>
			<Play class="dn-tpc__icon" aria-hidden="true" />
		</button>
	{:else if interactive}
		<span class="dn-tpc__num" aria-hidden="true">{index}</span>
		<button type="button" class="dn-tpc__btn" aria-label={label} onclick={handleClick}>
			<Play class="dn-tpc__icon" aria-hidden="true" />
		</button>
	{:else if disabledButton}
		<button type="button" class="dn-tpc__disabled" disabled aria-label={disabledLabel ?? label}>
			<span class="dn-tpc__num" aria-hidden="true">{index}</span>
		</button>
	{:else}
		<span class="dn-tpc__num">{index}</span>
	{/if}
</span>

<style>
	.dn-tpc {
		position: relative;
		display: grid;
		flex: none;
		place-items: center;
		width: 2rem;
		height: 2rem;
		font-family: var(--font-mono);
		font-size: 0.875rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.dn-tpc--wide {
		width: 2.5rem;
	}
	.dn-tpc__num {
		line-height: 1;
		transition: opacity 150ms;
	}
	.dn-tpc__btn {
		position: absolute;
		inset: 0;
		display: grid;
		place-items: center;
		border-radius: var(--radius-field);
		color: var(--color-primary);
		cursor: pointer;
		opacity: 0;
		transition:
			opacity 150ms,
			transform 120ms;
	}
	.dn-tpc__btn:active {
		transform: translateY(1px);
	}
	.dn-tpc__btn:focus-visible {
		opacity: 1;
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	.dn-tpc__btn--playing,
	.dn-tpc__btn--paused {
		opacity: 1;
	}
	.dn-tpc__eq,
	.dn-tpc__btn--playing :global(.dn-tpc__pause) {
		grid-area: 1 / 1;
		transition: opacity 150ms;
	}
	.dn-tpc__btn--playing :global(.dn-tpc__pause) {
		opacity: 0;
	}
	:global(.group:hover) .dn-tpc__btn--playing .dn-tpc__eq,
	.dn-tpc:hover .dn-tpc__btn--playing .dn-tpc__eq,
	.dn-tpc:focus-within .dn-tpc__btn--playing .dn-tpc__eq {
		opacity: 0;
	}
	:global(.group:hover) .dn-tpc__btn--playing :global(.dn-tpc__pause),
	.dn-tpc:hover .dn-tpc__btn--playing :global(.dn-tpc__pause),
	.dn-tpc:focus-within .dn-tpc__btn--playing :global(.dn-tpc__pause) {
		opacity: 1;
	}
	.dn-tpc__playing {
		display: grid;
		place-items: center;
	}
	.dn-tpc__disabled {
		display: grid;
		place-items: center;
		width: 100%;
		height: 100%;
		color: var(--dn-muted);
		cursor: default;
	}
	.dn-tpc :global(.dn-tpc__icon) {
		width: 0.9375rem;
		height: 0.9375rem;
		fill: currentColor;
	}
	:global(.group:hover) .dn-tpc__btn:enabled,
	.dn-tpc:hover .dn-tpc__btn:enabled,
	.dn-tpc:focus-within .dn-tpc__btn:enabled {
		opacity: 1;
	}
	:global(.group:hover) .dn-tpc--playable .dn-tpc__num,
	.dn-tpc--playable:hover .dn-tpc__num,
	.dn-tpc--playable:focus-within .dn-tpc__num {
		opacity: 0;
	}
	@media (pointer: coarse) {
		.dn-tpc {
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
	}
	@media (hover: none) {
		.dn-tpc--playable .dn-tpc__num {
			opacity: 0;
		}
		.dn-tpc--playable .dn-tpc__btn:enabled {
			opacity: 1;
		}
	}
</style>

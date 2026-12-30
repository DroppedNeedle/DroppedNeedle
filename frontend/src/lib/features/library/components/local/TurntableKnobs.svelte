<!--
	The Listening Room deck's rotary volume knob, bass/treble tone knobs, and
	Sound drawer launcher. Extracted from Turntable.svelte.
-->
<script lang="ts">
	import { SlidersHorizontal } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Knob from '$lib/ui/Knob.svelte';

	interface Props {
		volume: number;
		onVolumeChange: (level: number) => void;
		bassGain: number;
		trebleGain: number;
		onBassChange: (dB: number) => void;
		onTrebleChange: (dB: number) => void;
		eqBypassed: boolean;
		eqDisabledReason: string;
		soundActive: boolean;
		onOpenSound: () => void;
	}

	let {
		volume,
		onVolumeChange,
		bassGain,
		trebleGain,
		onBassChange,
		onTrebleChange,
		eqBypassed,
		eqDisabledReason,
		soundActive,
		onOpenSound
	}: Props = $props();

	const dB = (v: number) => `${v > 0 ? '+' : ''}${v} dB`;
</script>

<div class="dn-deck__knobs">
	<Knob
		label="Volume"
		value={volume}
		onchange={onVolumeChange}
		keyStep={5}
		marks={[
			{ at: 0, text: '0' },
			{ at: 50, text: '5' },
			{ at: 100, text: '10' }
		]}
		format={(v) => `${Math.round(v)}%`}
	/>
	<div class="dn-deck__tone">
		<Knob
			size="sm"
			label="Bass"
			value={bassGain}
			onchange={onBassChange}
			min={-12}
			max={12}
			origin={0}
			resetTo={0}
			dots={9}
			format={dB}
			disabled={eqBypassed}
			disabledReason={eqDisabledReason}
		/>
		<Knob
			size="sm"
			label="Treble"
			value={trebleGain}
			onchange={onTrebleChange}
			min={-12}
			max={12}
			origin={0}
			resetTo={0}
			dots={9}
			format={dB}
			disabled={eqBypassed}
			disabledReason={eqDisabledReason}
		/>
		<div class="tooltip tooltip-top dn-deck__eq" data-tip="Sound">
			<IconButton
				size="sm"
				icon={SlidersHorizontal}
				label="Open sound"
				active={soundActive && !eqBypassed}
				onclick={onOpenSound}
			/>
		</div>
	</div>
</div>

<style>
	.dn-deck__knobs {
		display: flex;
		align-items: flex-start;
		justify-content: center;
		gap: 0.75rem;
	}
	.dn-deck__tone {
		display: grid;
		grid-template-columns: auto auto;
		gap: 0.5rem 0.75rem;
		align-items: start;
		justify-items: center;
	}
	.dn-deck__eq {
		grid-column: span 2;
	}

	@container deck (min-width: 34rem) and (max-width: 40rem) {
		.dn-deck__knobs {
			gap: 0.5rem;
		}
		.dn-deck__tone {
			gap: 0.375rem 0.5rem;
		}
		.dn-deck__knobs :global(.dn-knob[data-size='lg']) {
			--knob-size: 6.25rem;
		}
		.dn-deck__knobs :global(.dn-knob[data-size='sm']) {
			--knob-size: 4rem;
		}
	}
	@container deck (max-width: 33.99rem) {
		.dn-deck__tone {
			grid-template-columns: auto auto auto;
			align-items: center;
		}
		.dn-deck__eq {
			grid-column: auto;
			grid-row: 1;
			grid-column-start: 3;
			align-self: center;
		}
		.dn-deck__knobs :global(.dn-knob[data-size='lg']) {
			--knob-size: 7rem;
		}
	}
	@container deck (max-width: 21.99rem) {
		.dn-deck__knobs {
			gap: 0.5rem;
		}
		.dn-deck__tone {
			grid-template-columns: auto auto;
			gap: 0.25rem 0.5rem;
		}
		.dn-deck__eq {
			grid-row: auto;
			grid-column: span 2;
		}
		.dn-deck__knobs :global(.dn-knob[data-size='lg']) {
			--knob-size: 5.75rem;
		}
		.dn-deck__knobs :global(.dn-knob[data-size='sm']) {
			--knob-size: 3.75rem;
		}
	}
	@container deck (min-width: 54rem) {
		.dn-deck__knobs {
			justify-content: space-between;
			gap: 0.5rem;
		}
		.dn-deck__tone {
			grid-template-columns: auto;
			gap: 0.25rem;
		}
		.dn-deck__tone :global(.dn-knob[data-size='sm']) {
			--knob-size: 4.25rem;
		}
		.dn-deck__eq {
			grid-column: auto;
		}
	}
</style>

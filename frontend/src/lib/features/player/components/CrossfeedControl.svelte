<!--
	BS2B headphone crossfeed control for the Sound drawer. Runs four native
	Web Audio `IIRFilterNode`s after the 10-band graphic equalizer with
	click-free 30 ms linear crossfading, automatic bypass on mono sources,
	and a tactile stereo-stage geometry diagram.
-->
<script lang="ts">
	import type { Bs2bPreset } from '$lib/features/player/playback/bs2b';
	import { crossfeedStore } from '$lib/features/player/state/crossfeed.svelte';
	import Card from '$lib/ui/Card.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		bypassed?: boolean;
	}

	let { bypassed = false }: Props = $props();

	const PRESET_META: Record<
		Exclude<Bs2bPreset, 'off'>,
		{ label: string; description: string; spreadDeg: number; feedStrength: number }
	> = {
		default: {
			label: 'Default',
			description: '700 Hz / 4.5 dB feed',
			spreadDeg: 34,
			feedStrength: 0.55
		},
		cmoy: {
			label: 'Chu Moy',
			description: '700 Hz / 6.0 dB feed',
			spreadDeg: 40,
			feedStrength: 0.42
		},
		jmeier: {
			label: 'Jan Meier',
			description: '650 Hz / 9.5 dB feed',
			spreadDeg: 48,
			feedStrength: 0.28
		}
	};

	const OPTIONS: { value: Bs2bPreset; label: string }[] = [
		{ value: 'off', label: 'Off' },
		{ value: 'default', label: 'Default' },
		{ value: 'cmoy', label: 'Chu Moy' },
		{ value: 'jmeier', label: 'Jan Meier' }
	];

	const preset = $derived(crossfeedStore.preset);
	const unsupported = $derived(!crossfeedStore.supported);
	const monoAutoBypassed = $derived(
		!bypassed && !unsupported && preset !== 'off' && crossfeedStore.monoBypass
	);
	const activeMeta = $derived(preset === 'off' ? null : PRESET_META[preset]);
	const specLine = $derived(
		preset === 'off'
			? 'Off - wide headphone stereo (180 deg L/R).'
			: `${PRESET_META[preset].description} - native IIR stereo crossfeed.`
	);

	// Compute L/R virtual speaker ray endpoints for the stage SVG.
	const stageGeometry = $derived.by(() => {
		const active = activeMeta && !bypassed && !unsupported && !monoAutoBypassed;
		const halfAngleRad = ((active ? activeMeta.spreadDeg : 82) * Math.PI) / 180;
		const r = 34;
		const cx = 72;
		const cy = 44;
		return {
			active: Boolean(active),
			lx: cx - Math.sin(halfAngleRad) * r,
			ly: cy - Math.cos(halfAngleRad) * r,
			rx: cx + Math.sin(halfAngleRad) * r,
			ry: cy - Math.cos(halfAngleRad) * r
		};
	});
</script>

<Card variant="bordered" padding="sm" class="gap-2.5">
	<div class="flex items-start justify-between gap-3">
		<div class="min-w-0 flex-1">
			<p class="text-sm font-semibold text-base-content">BS2B headphone crossfeed</p>
			<p class="text-xs text-muted">Reduces headphone fatigue on hard-panned stereo mixes.</p>
		</div>

		<!-- Tactile BS2B stereo stage SVG diagram -->
		<svg
			viewBox="0 0 144 52"
			class="dn-bs2b-stage shrink-0"
			aria-hidden="true"
			data-testid="bs2b-stage-svg"
		>
			<path d="M 28 44 A 44 44 0 0 1 116 44" fill="none" class="dn-bs2b-arc" stroke-width="1" />
			<line
				x1="72"
				y1="44"
				x2={stageGeometry.lx.toFixed(1)}
				y2={stageGeometry.ly.toFixed(1)}
				class={stageGeometry.active ? 'dn-bs2b-ray--on' : 'dn-bs2b-ray'}
				stroke-width="1.5"
			/>
			<line
				x1="72"
				y1="44"
				x2={stageGeometry.rx.toFixed(1)}
				y2={stageGeometry.ry.toFixed(1)}
				class={stageGeometry.active ? 'dn-bs2b-ray--on' : 'dn-bs2b-ray'}
				stroke-width="1.5"
			/>
			{#if stageGeometry.active}
				<path
					d="M {stageGeometry.lx.toFixed(1)} {stageGeometry.ly.toFixed(
						1
					)} Q 72 22 {stageGeometry.rx.toFixed(1)} {stageGeometry.ry.toFixed(1)}"
					fill="none"
					class="dn-bs2b-cross"
					stroke-width="1.2"
					stroke-dasharray="2.5 2"
				/>
			{/if}
			<circle
				cx={stageGeometry.lx.toFixed(1)}
				cy={stageGeometry.ly.toFixed(1)}
				r="3"
				class="dn-bs2b-node"
			/>
			<circle
				cx={stageGeometry.rx.toFixed(1)}
				cy={stageGeometry.ry.toFixed(1)}
				r="3"
				class="dn-bs2b-node"
			/>
			<circle cx="72" cy="44" r="4.5" class="dn-bs2b-listener" />
			<text x="10" y="47" class="dn-bs2b-lbl">L</text>
			<text x="128" y="47" class="dn-bs2b-lbl">R</text>
		</svg>
	</div>

	<div class="overflow-x-auto">
		<SegmentedChoice
			label="BS2B crossfeed preset"
			size="sm"
			options={OPTIONS}
			disabled={bypassed || unsupported}
			bind:value={
				() => crossfeedStore.preset,
				(next) => {
					crossfeedStore.setPreset(next);
				}
			}
		/>
	</div>

	{#if unsupported}
		<p class="text-xs text-muted">This browser does not support Web Audio IIR filters.</p>
	{:else if monoAutoBypassed}
		<div class="flex items-center gap-2">
			<StatusChip size="xs" tone="warning">Mono source - BS2B auto-bypassed</StatusChip>
		</div>
	{:else}
		<p class="font-mono text-xs text-muted">{specLine}</p>
	{/if}
</Card>

<style>
	.dn-bs2b-stage {
		width: 6.5rem;
		height: 2.35rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background: var(--color-base-100);
	}
	.dn-bs2b-arc {
		stroke: var(--dn-line);
		stroke-dasharray: 2 2;
	}
	.dn-bs2b-ray {
		stroke: var(--dn-edge);
	}
	.dn-bs2b-ray--on {
		stroke: var(--dn-title);
	}
	.dn-bs2b-cross {
		stroke: var(--dn-sound);
	}
	.dn-bs2b-node {
		fill: var(--color-base-content);
	}
	.dn-bs2b-listener {
		fill: var(--color-base-300);
		stroke: var(--dn-edge);
		stroke-width: 1.25;
	}
	.dn-bs2b-lbl {
		font-family: var(--font-mono);
		font-size: 8px;
		font-weight: 600;
		fill: var(--dn-muted);
	}
</style>

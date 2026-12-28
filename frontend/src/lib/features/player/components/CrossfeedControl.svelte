<!--
	BS2B headphone crossfeed control for the Sound drawer. Runs four native
	Web Audio `IIRFilterNode`s after the 10-band graphic equalizer with
	click-free 30 ms linear crossfading and automatic bypass on mono sources.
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

	const PRESET_META: Record<Exclude<Bs2bPreset, 'off'>, { label: string; description: string }> = {
		default: { label: 'Default', description: '700 Hz / 4.5 dB feed' },
		cmoy: { label: 'Chu Moy', description: '700 Hz / 6.0 dB feed' },
		jmeier: { label: 'Jan Meier', description: '650 Hz / 9.5 dB feed' }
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
	const chipLabel = $derived(
		monoAutoBypassed ? 'Bypassed' : preset === 'off' ? 'Off' : PRESET_META[preset].label
	);
	const chipTone = $derived<'neutral' | 'action'>(
		preset === 'off' || bypassed || unsupported || monoAutoBypassed ? 'neutral' : 'action'
	);
	const specLine = $derived(
		preset === 'off'
			? 'Off - natural stereo image.'
			: `${PRESET_META[preset].description} - native IIR crossfeed.`
	);
</script>

<Card variant="bordered" padding="sm" class="gap-2.5">
	<div class="flex flex-wrap items-center justify-between gap-2">
		<div class="min-w-0">
			<p class="text-sm font-semibold text-base-content">BS2B headphone crossfeed</p>
			<p class="text-xs text-muted">Reduces headphone fatigue on hard-panned stereo mixes.</p>
		</div>
		<StatusChip size="xs" tone={chipTone}>{chipLabel}</StatusChip>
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

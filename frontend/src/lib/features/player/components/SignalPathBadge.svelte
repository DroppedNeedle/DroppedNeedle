<!--
	Clickable audio quality badge for live playback surfaces (Player bar,
	MobileNowPlayingSheet, Listening Room deck). Wraps `AudioQualityBadge` in
	an accessible button that lazily imports and opens `SignalPathReceipt` on
	click, keeping `AudioQualityBadge` (used on Home's NowPlayingWidget) pure
	and off the Signal Path chunk graph.
-->
<script lang="ts">
	import type { Component } from 'svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import type { NowPlaying } from '../playback/types';
	import AudioQualityBadge from './AudioQualityBadge.svelte';

	interface Props {
		codec?: string | null;
		bitDepth?: number | null;
		bitrate?: number | null;
		sampleRate?: number | null;
		audioChannels?: number | null;
		container?: string | null;
		compact?: boolean;
		converted?: boolean;
		sourceType?: NowPlaying['sourceType'] | null;
		isPreview?: boolean;
		fallbackLabel?: string;
		placement?: 'popover' | 'sheet';
		side?: 'above' | 'below';
	}

	let {
		codec = null,
		bitDepth = null,
		bitrate = null,
		sampleRate = null,
		audioChannels = null,
		container = null,
		compact = false,
		converted = false,
		sourceType = null,
		isPreview = false,
		fallbackLabel,
		placement = 'popover',
		side = 'above'
	}: Props = $props();

	type ReceiptComponent = Component<{
		open: boolean;
		placement?: 'popover' | 'sheet';
		side?: 'above' | 'below';
		anchor?: HTMLElement | null;
		onclose: () => void;
	}>;

	const hasAudioSpec = $derived(
		compact
			? !!codec || converted
			: !!codec ||
					converted ||
					(bitDepth != null && bitDepth > 0) ||
					(bitrate != null && bitrate > 0) ||
					(sampleRate != null && sampleRate > 0) ||
					(audioChannels != null && audioChannels > 0) ||
					(!!container && container !== codec)
	);
	const fallbackChip = $derived.by((): { label: string; tone: 'info' | 'neutral' } | null => {
		if (isPreview || sourceType === 'preview') {
			return { label: fallbackLabel ?? '30s preview', tone: 'info' };
		}
		if (sourceType === 'youtube') {
			return { label: fallbackLabel ?? 'YouTube', tone: 'neutral' };
		}
		return null;
	});
	const hasAnyInfo = $derived(hasAudioSpec || fallbackChip !== null);

	let receiptOpen = $state(false);
	let Receipt = $state.raw<ReceiptComponent | null>(null);
	let triggerEl = $state<HTMLButtonElement | null>(null);

	function toggleSignalPath(): void {
		if (receiptOpen) {
			receiptOpen = false;
			return;
		}
		if (!Receipt) {
			void import('./SignalPathReceipt.svelte')
				.then((mod) => {
					Receipt = mod.default;
					receiptOpen = true;
				})
				.catch((error: unknown) => {
					console.warn('Could not load Signal Path receipt', error);
				});
			return;
		}
		receiptOpen = true;
	}
</script>

{#if hasAnyInfo}
	<button
		bind:this={triggerEl}
		type="button"
		class="inline-flex cursor-pointer flex-wrap items-center gap-1 rounded-field text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus pointer-coarse:-my-2.5 pointer-coarse:min-h-11"
		aria-haspopup="dialog"
		aria-expanded={receiptOpen}
		aria-label="Inspect audio signal path"
		onclick={toggleSignalPath}
	>
		{#if hasAudioSpec}
			<AudioQualityBadge
				{codec}
				{bitDepth}
				{bitrate}
				{sampleRate}
				{audioChannels}
				{container}
				{compact}
				{converted}
			/>
		{:else if fallbackChip}
			<StatusChip size="xs" tone={fallbackChip.tone}>{fallbackChip.label}</StatusChip>
		{/if}
	</button>
	{#if Receipt && receiptOpen}
		<Receipt
			bind:open={receiptOpen}
			{placement}
			{side}
			anchor={triggerEl}
			onclose={() => (receiptOpen = false)}
		/>
	{/if}
{/if}

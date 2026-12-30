<!--
	Clickable audio quality badge for live playback surfaces (Player bar,
	MobileNowPlayingSheet, Listening Room deck). Uses the kit `Popover` on
	desktop (proper focus management, Escape/outside click, portal bounds) and
	a paper bottom-sheet `Modal` on phone (< 640px) or `placement="sheet"`,
	lazily importing `SignalPathReceipt` on open so Home never pays for it.
	Never vanishes when `codec` is absent on local or remote tracks.
-->
<script lang="ts">
	import { onMount, type Component } from 'svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { isLosslessCodec } from '$lib/utils/losslessCodecs';
	import type { NowPlaying } from '../playback/types';
	import { playerStore } from '../state/player.svelte';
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
		open?: boolean;
		placement?: 'inline' | 'popover' | 'sheet';
		onclose: () => void;
	}>;

	const REMOTE_LABELS: Record<string, string> = {
		jellyfin: 'Jellyfin',
		navidrome: 'Navidrome',
		plex: 'Plex'
	};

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
		if (sourceType && sourceType in REMOTE_LABELS) {
			return { label: fallbackLabel ?? REMOTE_LABELS[sourceType], tone: 'neutral' };
		}
		if (sourceType === 'local' || fallbackLabel) {
			return { label: fallbackLabel ?? 'Audio', tone: 'neutral' };
		}
		return null;
	});
	const remoteOutput = $derived(playerStore.shared?.remoteOutput ?? null);
	const remoteChip = $derived.by((): { label: string; tone: 'success' | 'neutral' } | null => {
		if (!remoteOutput) return null;
		return {
			label: remoteOutput.converted ? 'Sonos FLAC' : 'Sonos Direct',
			tone: isLosslessCodec(codec) ? 'success' : 'neutral'
		};
	});
	const hasAnyInfo = $derived(remoteChip !== null || hasAudioSpec || fallbackChip !== null);

	let isPhone = $state(
		typeof window !== 'undefined' && typeof window.matchMedia === 'function'
			? window.matchMedia('(max-width: 639px)').matches
			: false
	);

	onMount(() => {
		if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
		const mq = window.matchMedia('(max-width: 639px)');
		isPhone = mq.matches;
		const onChange = (e: MediaQueryListEvent) => {
			isPhone = e.matches;
		};
		mq.addEventListener('change', onChange);
		return () => mq.removeEventListener('change', onChange);
	});

	const useSheet = $derived(placement === 'sheet' || isPhone);

	let sheetOpen = $state(false);
	let Receipt = $state.raw<ReceiptComponent | null>(null);

	function ensureReceiptLoaded(): void {
		if (Receipt) return;
		void import('./SignalPathReceipt.svelte')
			.then((mod) => {
				Receipt = mod.default;
			})
			.catch((error: unknown) => {
				console.warn('Could not load Signal Path receipt', error);
			});
	}

	function openSheet(): void {
		if (sheetOpen) {
			sheetOpen = false;
			return;
		}
		ensureReceiptLoaded();
		sheetOpen = true;
	}
</script>

{#snippet badgeFace()}
	{#if remoteChip}
		<StatusChip size="xs" tone={remoteChip.tone}>{remoteChip.label}</StatusChip>
	{:else if hasAudioSpec}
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
{/snippet}

{#if hasAnyInfo}
	{#if useSheet}
		<button
			type="button"
			class="inline-flex cursor-pointer flex-wrap items-center gap-1 rounded-field text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus pointer-coarse:-my-2.5 pointer-coarse:min-h-11"
			aria-haspopup="dialog"
			aria-expanded={sheetOpen}
			aria-label="Inspect audio signal path"
			onclick={openSheet}
		>
			{@render badgeFace()}
		</button>
		{#if Receipt && sheetOpen}
			<Receipt bind:open={sheetOpen} placement="sheet" onclose={() => (sheetOpen = false)} />
		{/if}
	{:else}
		<Popover
			label="Inspect audio signal path"
			title="Signal path"
			align="start"
			{side}
			panelWidth={352}
			barePanel
			onopen={ensureReceiptLoaded}
		>
			{#snippet trigger({ open, panelId, onclick })}
				<button
					type="button"
					class="inline-flex cursor-pointer flex-wrap items-center gap-1 rounded-field text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus pointer-coarse:-my-2.5 pointer-coarse:min-h-11"
					aria-haspopup="dialog"
					aria-expanded={open}
					aria-controls={open ? panelId : undefined}
					aria-label="Inspect audio signal path"
					{onclick}
				>
					{@render badgeFace()}
				</button>
			{/snippet}
			{#snippet children(close)}
				{#if Receipt}
					<Receipt placement="inline" onclose={close} />
				{:else}
					<div class="rounded-box border border-edge bg-base-200 p-4 font-mono text-xs text-muted">
						Loading signal path...
					</div>
				{/if}
			{/snippet}
		</Popover>
	{/if}
{/if}

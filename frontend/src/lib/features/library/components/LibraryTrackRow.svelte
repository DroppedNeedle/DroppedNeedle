<script lang="ts">
	import { onDestroy } from 'svelte';
	import Button from '$lib/ui/Button.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { Check, Copy, Pencil } from 'lucide-svelte';
	import AudioQualityBadge from '$lib/features/player/components/AudioQualityBadge.svelte';
	import { formatDrBadge } from './audioHealthBadges';
	import TagEditor from './TagEditor.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { formatBytes, formatDurationSec } from '$lib/utils/formatting';
	import type { TrackView } from '$lib/features/library/queries/types';

	interface Props {
		meta: TrackView;
	}

	let { meta }: Props = $props();

	let editing = $state(false);
	let copied = $state(false);
	let copyTimer: ReturnType<typeof setTimeout> | null = null;

	onDestroy(() => {
		if (copyTimer) clearTimeout(copyTimer);
	});

	async function copyPath(): Promise<void> {
		const path = meta.relative_path;
		if (!path) return;
		const writeText = navigator.clipboard?.writeText;
		if (!writeText) {
			toastStore.show({
				message: "Couldn't reach the clipboard. Select and copy the path.",
				type: 'error'
			});
			return;
		}
		try {
			await writeText.call(navigator.clipboard, path);
			copied = true;
			if (copyTimer) clearTimeout(copyTimer);
			copyTimer = setTimeout(() => {
				copied = false;
				copyTimer = null;
			}, 1800);
		} catch (error) {
			toastStore.fromError(error, "Couldn't copy path to clipboard.");
		}
	}
	const drLabel = $derived(formatDrBadge(meta.dr_score));
	const cutoffKhz = $derived(
		meta.spectral_cutoff_hz != null &&
			(meta.transcode_verdict === 'suspect' || meta.transcode_verdict === 'upsampled_hires')
			? `${(meta.spectral_cutoff_hz / 1000).toFixed(1)} kHz`
			: null
	);
	const hasMasteringChips = $derived(
		Boolean(
			drLabel ||
			meta.lra_lu != null ||
			meta.true_peak_dbtp != null ||
			meta.effective_bit_depth != null ||
			meta.flac_md5_status != null ||
			cutoffKhz
		)
	);
</script>

<div class="bg-base-100/60 px-4 py-3 text-xs">
	<div class="mb-2 flex flex-wrap items-center gap-2">
		<AudioQualityBadge
			codec={meta.format}
			bitDepth={meta.bit_depth}
			bitrate={meta.bit_rate}
			sampleRate={meta.sample_rate}
			audioChannels={meta.channels}
		/>
		{#if authStore.isAdmin}
			<Button
				variant="ghost"
				size="xs"
				icon={Pencil}
				class="ml-auto"
				onclick={() => (editing = true)}
			>
				Edit tags
			</Button>
		{/if}
	</div>

	{#if hasMasteringChips}
		<div class="mb-2 flex flex-wrap items-center gap-1.5" data-testid="track-mastering-stats">
			{#if drLabel}
				<StatusChip size="xs" tone="action">{drLabel}</StatusChip>
			{/if}
			{#if meta.lra_lu != null}
				<StatusChip size="xs">LRA {meta.lra_lu.toFixed(1)} LU</StatusChip>
			{/if}
			{#if meta.true_peak_dbtp != null}
				<StatusChip size="xs">True Peak {meta.true_peak_dbtp.toFixed(1)} dBTP</StatusChip>
			{/if}
			{#if meta.bit_depth_padded}
				<StatusChip size="xs" tone="info">
					Padded {meta.effective_bit_depth ?? 16}-bit in {meta.bit_depth ?? 24}-bit
				</StatusChip>
			{:else if meta.effective_bit_depth != null}
				<StatusChip size="xs">Effective {meta.effective_bit_depth}-bit</StatusChip>
			{/if}
			{#if meta.flac_md5_status === 'pass'}
				<StatusChip size="xs" tone="success">FLAC MD5 OK</StatusChip>
			{:else if meta.flac_md5_status === 'fail'}
				<StatusChip size="xs" tone="error">FLAC MD5 Mismatch</StatusChip>
			{:else if meta.flac_md5_status === 'unset'}
				<StatusChip size="xs">No MD5</StatusChip>
			{/if}
			{#if cutoffKhz}
				<StatusChip size="xs" tone="warning">
					{meta.transcode_verdict === 'upsampled_hires' ? 'Upsampled' : 'Cutoff'}
					{cutoffKhz}
				</StatusChip>
			{/if}
		</div>
	{/if}

	{#if meta.relative_path}
		<div
			class="mb-2 flex items-start justify-between gap-2 rounded-field border border-line bg-base-200 px-2.5 py-1.5"
		>
			<div class="min-w-0 font-mono text-xs break-all">
				<span class="mr-1.5 font-sans text-muted">File:</span>{meta.relative_path}
			</div>
			<Button
				variant="outline"
				size="xs"
				icon={copied ? Check : Copy}
				class="shrink-0"
				onclick={() => void copyPath()}
			>
				{copied ? 'Copied' : 'Copy'}
			</Button>
		</div>
	{/if}

	<dl class="grid grid-cols-1 gap-x-4 gap-y-1 sm:grid-cols-2">
		<div>
			<dt class="inline text-muted">Duration:</dt>
			{formatDurationSec(meta.duration_seconds)}
		</div>
		<div>
			<dt class="inline text-muted">Size:</dt>
			{formatBytes(meta.file_size_bytes)}
		</div>
		{#if meta.bit_rate}
			<div>
				<dt class="inline text-muted">Bitrate:</dt>
				{meta.bit_rate} kbps
			</div>
		{/if}
		{#if meta.sample_rate}
			<div>
				<dt class="inline text-muted">Sample rate:</dt>
				{meta.sample_rate} Hz
			</div>
		{/if}
		{#if meta.recording_mbid}
			<div class="truncate sm:col-span-2">
				<dt class="inline text-muted">Recording MBID:</dt>
				<span class="font-mono">{meta.recording_mbid}</span>
			</div>
		{/if}
		<div class="break-all sm:col-span-2">
			<dt class="inline text-muted">Local track ID:</dt>
			<span class="font-mono">{meta.id}</span>
		</div>
	</dl>
</div>

{#if authStore.isAdmin}
	<TagEditor track={meta} bind:open={editing} />
{/if}

<script lang="ts">
	import { onDestroy, type Component } from 'svelte';
	import Button from '$lib/ui/Button.svelte';
	import { Check, Copy, Pencil } from 'lucide-svelte';
	import AudioQualityBadge from '$lib/features/player/components/AudioQualityBadge.svelte';
	import MasteringSpecStamp from '$lib/features/mastering/MasteringSpecStamp.svelte';
	import type { SpectrogramSource } from '$lib/features/mastering/SpectrogramDrawer.svelte';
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

	type SpectrogramDrawerComponent = Component<{
		open: boolean;
		source: SpectrogramSource | null;
		title: string;
		subtitle?: string | null;
		codec?: string | null;
		bitDepth?: number | null;
		sampleRate?: number | null;
		onclose: () => void;
	}>;
	let spekOpen = $state(false);
	let SpekDrawer = $state.raw<SpectrogramDrawerComponent | null>(null);

	onDestroy(() => {
		if (copyTimer) clearTimeout(copyTimer);
	});

	async function openSpectrogram(): Promise<void> {
		if (SpekDrawer) {
			spekOpen = true;
			return;
		}
		try {
			const mod = await import('$lib/features/mastering/SpectrogramDrawer.svelte');
			SpekDrawer = mod.default;
			spekOpen = true;
		} catch (error) {
			toastStore.fromError(error, 'Could not load the spectrogram inspector.');
		}
	}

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

	const hasMasteringData = $derived(
		Boolean(
			meta.dr_score != null ||
			meta.lra_lu != null ||
			meta.true_peak_dbtp != null ||
			meta.plr_db != null ||
			meta.effective_bit_depth != null ||
			meta.flac_md5_status != null ||
			meta.transcode_verdict != null ||
			meta.spectral_cutoff_hz != null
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

	{#if hasMasteringData}
		<div class="mb-2.5">
			<MasteringSpecStamp track={meta} onInspectSpectrogram={() => void openSpectrogram()} />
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

{#if SpekDrawer && spekOpen}
	<SpekDrawer
		bind:open={spekOpen}
		source={{ kind: 'track', trackId: meta.id }}
		title={meta.title}
		subtitle={`${meta.artist_name} · ${meta.album_title}`}
		codec={meta.format}
		bitDepth={meta.bit_depth}
		sampleRate={meta.sample_rate}
		onclose={() => (spekOpen = false)}
	/>
{/if}

<!--
	Paper forensic slip for held files flagged by the opt-in audio verification
	checks (`suspect_transcode`, `lower_dynamic_range`, or MD5-failed `corrupt`).
	Renders the real 68-band quantized measured `spectral_profile` mapped accurately
	to Nyquist frequency, with on-demand Spectrogram Inspector and A/B comparator
	launchers. When `embedded` is true, renders inside an existing PaperPanel
	without nesting a second paper container.
-->
<script lang="ts">
	import type { Component } from 'svelte';
	import { Activity, Scale, ShieldAlert, TriangleAlert } from 'lucide-svelte';

	import type { components } from '$lib/api/v3/openapi';
	import type { HeldFile } from '$lib/features/downloads/queries/types';
	import type { SpectrogramSource } from '$lib/features/mastering/SpectrogramDrawer.svelte';
	import { frequencyAxisTicks } from '$lib/features/mastering/spectrogramData';
	import Button from '$lib/ui/Button.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';

	type HeldForensicSummary = components['schemas']['HeldForensicSummary'];

	interface Props {
		file: HeldFile;
		/** Optional album-level forensic rollup from the held entry. */
		summary?: HeldForensicSummary | null;
		/** True when already inside a PaperPanel (such as HeldTrackMatchReceipt). */
		embedded?: boolean;
		/** Optional callback to open the A/B mastering comparator. */
		onCompareAb?: () => void;
	}

	let { file, summary = null, embedded = false, onCompareAb }: Props = $props();

	const isSuspect = $derived(file.reason === 'suspect_transcode');
	const isDrDrop = $derived(file.reason === 'lower_dynamic_range');
	const isMd5Corrupt = $derived(file.reason === 'corrupt' && file.forensic_md5_mismatch === true);
	const show = $derived(isSuspect || isDrDrop || isMd5Corrupt);

	const nyquistHz = $derived(
		file.sample_rate && file.sample_rate > 0 ? file.sample_rate / 2 : 22050
	);
	const cutoffHz = $derived(summary?.median_cutoff_hz ?? file.forensic_cutoff_hz ?? null);
	const cutoffKhz = $derived(cutoffHz != null ? (cutoffHz / 1000).toFixed(1) : null);
	const confidenceRaw = $derived(summary?.median_confidence ?? file.forensic_confidence ?? null);
	const confidencePct = $derived(confidenceRaw != null ? Math.round(confidenceRaw * 100) : null);

	// Real 68-band quantized measured spectrum (0..255 => -120..0 dBFS, 0 Hz..Nyquist).
	const profile = $derived.by((): readonly number[] | null => {
		const raw = summary?.spectral_profile ?? file.forensic_spectral_profile;
		return Array.isArray(raw) && raw.length > 0 ? raw : null;
	});

	const PLOT_W = 272;
	const PLOT_H = 56;
	const cutoffRatio = $derived(
		cutoffHz != null && nyquistHz > 0 ? Math.max(0.02, Math.min(0.98, cutoffHz / nyquistHz)) : null
	);
	const axisTicks = $derived(frequencyAxisTicks(nyquistHz));

	const profileBars = $derived.by(() => {
		if (!profile || profile.length === 0) return [];
		const n = profile.length;
		const step = PLOT_W / n;
		const barW = Math.max(1.5, step * 0.78);
		return profile.map((rawByte, i) => {
			const clamped = Math.max(0, Math.min(255, rawByte));
			const norm = clamped / 255;
			const height = Math.max(1.5, norm * (PLOT_H - 4));
			const freqRatio = (i + 0.5) / n;
			const dead = cutoffRatio != null && freqRatio >= cutoffRatio;
			return {
				i,
				x: i * step + (step - barW) / 2,
				y: PLOT_H - 2 - height,
				w: barW,
				h: height,
				dead
			};
		});
	});

	const existingDr = $derived(
		summary?.median_dr_existing ?? file.forensic_existing_dr_score ?? null
	);
	const incomingDr = $derived(summary?.median_dr_incoming ?? file.forensic_dr_score ?? null);
	const drDrop = $derived(
		existingDr != null && incomingDr != null ? Math.round(existingDr - incomingDr) : null
	);
	const drWidthPct = (score: number | null) =>
		score == null ? 0 : Math.max(8, Math.min(100, Math.round((score / 18) * 100)));

	// Lazy-loaded On-Demand Spectrogram Inspector Drawer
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
	let spekLoading = $state(false);

	async function openSpectrogram(): Promise<void> {
		if (SpekDrawer) {
			spekOpen = true;
			return;
		}
		spekLoading = true;
		try {
			const mod = await import('$lib/features/mastering/SpectrogramDrawer.svelte');
			SpekDrawer = mod.default;
			spekOpen = true;
		} finally {
			spekLoading = false;
		}
	}

	const fileLabel = $derived(file.track_title || file.display_name || file.original_name);
</script>

{#snippet body()}
	<div class="dn-forensic" data-testid="held-forensic-slip">
		{#if isSuspect}
			<div class="flex flex-wrap items-baseline justify-between gap-2">
				<p class="dn-forensic__warn flex items-center gap-1.5 text-xs font-semibold">
					<TriangleAlert class="size-3.5 shrink-0" aria-hidden="true" />
					<span>
						{#if cutoffKhz}
							Sharp spectral cliff at {cutoffKhz} kHz (possible lossy transcode)
						{:else}
							Sharp high-frequency spectral cutoff detected
						{/if}
					</span>
				</p>
				<div class="flex flex-wrap items-center gap-2">
					{#if summary && summary.flagged_count > 1}
						<span class="dn-forensic__muted font-mono text-xs tabular-nums">
							{summary.flagged_count} of {summary.decided_count} flagged
						</span>
					{/if}
					{#if confidencePct != null}
						<span class="dn-forensic__muted font-mono text-xs tabular-nums">
							{confidencePct}% confidence
						</span>
					{/if}
				</div>
			</div>

			{#if profileBars.length > 0}
				<div class="dn-forensic__plot">
					<svg
						viewBox="0 0 {PLOT_W} {PLOT_H}"
						preserveAspectRatio="none"
						class="block h-14 w-full"
						aria-hidden="true"
						data-testid="spectral-cliff-svg"
					>
						{#each profileBars as bar (bar.i)}
							<rect
								x={bar.x}
								y={bar.y}
								width={bar.w}
								height={bar.h}
								rx="0.5"
								class={bar.dead ? 'dn-forensic__bin-dead' : 'dn-forensic__bin-live'}
							/>
						{/each}
						{#if cutoffRatio != null}
							<line
								x1={cutoffRatio * PLOT_W}
								y1="2"
								x2={cutoffRatio * PLOT_W}
								y2={PLOT_H - 2}
								stroke-width="1.5"
								stroke-dasharray="3 2"
								class="dn-forensic__cliff-line"
							/>
						{/if}
					</svg>
					<div class="dn-forensic__axis font-mono text-[0.625rem] tabular-nums" aria-hidden="true">
						{#each axisTicks as tick, idx (tick.hz)}
							<span
								class="dn-forensic__tick"
								class:dn-forensic__tick--first={idx === 0}
								class:dn-forensic__tick--last={idx === axisTicks.length - 1}
								style:left="{tick.ratio * 100}%"
							>
								{tick.label}
							</span>
						{/each}
					</div>
				</div>
			{:else}
				<p
					class="dn-forensic__muted rounded-field border border-paper-border px-2.5 py-2 font-mono text-xs"
				>
					No 68-band spectral curve was saved for this file. Open the spectrogram inspector to read
					its full time-frequency spectrum.
				</p>
			{/if}

			<div class="flex flex-wrap items-center justify-between gap-2">
				<p class="dn-forensic__muted text-xs">
					Measured 85th-percentile bands. Catches 128k/192k MP3 transcodes in lossless containers;
					listen below or use anyway to override.
				</p>
				<Button
					variant="paper"
					size="xs"
					icon={Activity}
					loading={spekLoading}
					class="max-sm:min-h-11 pointer-coarse:min-h-11"
					onclick={() => void openSpectrogram()}
				>
					Inspect spectrogram
				</Button>
			</div>
		{:else if isDrDrop}
			<div class="flex flex-wrap items-baseline justify-between gap-2">
				<p class="dn-forensic__warn flex items-center gap-1.5 text-xs font-semibold">
					<TriangleAlert class="size-3.5 shrink-0" aria-hidden="true" />
					<span>
						{#if drDrop != null && drDrop > 0}
							Incoming copy is {drDrop} DR more compressed than your library copy
						{:else}
							Incoming copy has lower dynamic range than your library copy
						{/if}
					</span>
				</p>
				{#if drDrop != null && drDrop > 0}
					<span class="dn-forensic__warn font-mono text-xs tabular-nums">-{drDrop} DR</span>
				{/if}
			</div>

			<div class="grid grid-cols-1 gap-2 sm:grid-cols-2">
				<div class="dn-forensic__dr-card">
					<div class="flex items-baseline justify-between gap-2">
						<span class="dn-forensic__muted font-mono text-[0.625rem] tracking-wider uppercase">
							Your library copy
						</span>
						<span class="dn-forensic__ok font-mono text-sm font-semibold tabular-nums">
							{existingDr != null ? `DR${Math.round(existingDr)}` : 'Unknown'}
						</span>
					</div>
					<div class="dn-forensic__meter" aria-hidden="true">
						<div class="dn-forensic__fill-ok" style:width="{drWidthPct(existingDr)}%"></div>
					</div>
				</div>

				<div class="dn-forensic__dr-card">
					<div class="flex items-baseline justify-between gap-2">
						<span class="dn-forensic__muted font-mono text-[0.625rem] tracking-wider uppercase">
							Incoming upgrade
						</span>
						<span class="dn-forensic__warn font-mono text-sm font-semibold tabular-nums">
							{incomingDr != null ? `DR${Math.round(incomingDr)}` : 'Unknown'}
						</span>
					</div>
					<div class="dn-forensic__meter" aria-hidden="true">
						<div class="dn-forensic__fill-warn" style:width="{drWidthPct(incomingDr)}%"></div>
					</div>
				</div>
			</div>

			<div class="flex flex-wrap items-center justify-between gap-2">
				<p class="dn-forensic__muted text-xs">
					Your existing library copy stays untouched until you decide.
				</p>
				<div class="flex flex-wrap items-center gap-1.5">
					{#if onCompareAb}
						<Button
							variant="paper"
							size="xs"
							icon={Scale}
							class="max-sm:min-h-11 pointer-coarse:min-h-11"
							onclick={onCompareAb}
						>
							Compare A/B
						</Button>
					{/if}
					<Button
						variant="paper"
						size="xs"
						icon={Activity}
						loading={spekLoading}
						class="max-sm:min-h-11 pointer-coarse:min-h-11"
						onclick={() => void openSpectrogram()}
					>
						Inspect spectrogram
					</Button>
				</div>
			</div>
		{:else if isMd5Corrupt}
			<div class="flex flex-wrap items-center justify-between gap-2">
				<p class="dn-forensic__err flex items-center gap-1.5 text-xs font-semibold">
					<ShieldAlert class="size-3.5 shrink-0" aria-hidden="true" />
					<span>FLAC STREAMINFO MD5 checksum mismatch</span>
				</p>
				<Button
					variant="paper"
					size="xs"
					icon={Activity}
					loading={spekLoading}
					class="max-sm:min-h-11 pointer-coarse:min-h-11"
					onclick={() => void openSpectrogram()}
				>
					Inspect spectrogram
				</Button>
			</div>
			<p class="dn-forensic__muted text-xs">
				Decoded audio did not match the MD5 checksum stored in the FLAC header. The download may be
				truncated or corrupted.
			</p>
		{/if}
	</div>
{/snippet}

{#if show}
	{#if embedded}
		<div class="dn-forensic-embedded">
			{@render body()}
		</div>
	{:else}
		<PaperPanel>
			<div class="p-3">
				{@render body()}
			</div>
		</PaperPanel>
	{/if}
{/if}

{#if SpekDrawer && spekOpen}
	<SpekDrawer
		bind:open={spekOpen}
		source={{ kind: 'held', fileId: file.id }}
		title={fileLabel}
		subtitle={file.original_name}
		codec={file.file_format}
		bitDepth={file.bit_depth}
		sampleRate={file.sample_rate}
		onclose={() => (spekOpen = false)}
	/>
{/if}

<style>
	.dn-forensic {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		color: var(--dn-paper-content);
	}

	.dn-forensic-embedded {
		border: 1px solid var(--dn-paper-border);
		border-radius: var(--radius-field);
		background: var(--dn-paper-white);
		padding: 0.625rem 0.75rem;
	}

	.dn-forensic__muted {
		color: var(--dn-muted);
	}

	.dn-forensic__warn {
		color: var(--dn-paper-warning);
	}

	.dn-forensic__ok {
		color: var(--color-success);
	}

	.dn-forensic__err {
		color: var(--color-error);
	}

	.dn-forensic__plot {
		border: 1px solid var(--dn-paper-border);
		border-radius: 0.25rem;
		background: var(--dn-paper-white);
		padding: 0.5rem 0.625rem;
		display: flex;
		flex-direction: column;
		gap: 0.375rem;
	}

	.dn-forensic__bin-live {
		fill: var(--dn-paper-content);
	}

	.dn-forensic__bin-dead {
		fill: var(--dn-paper-border);
	}

	.dn-forensic__cliff-line {
		stroke: var(--dn-paper-warning);
	}

	.dn-forensic__axis {
		position: relative;
		height: 1.05rem;
		border-top: 1px solid var(--dn-paper-border);
		padding-top: 0.2rem;
		color: var(--dn-muted);
	}

	.dn-forensic__tick {
		position: absolute;
		top: 0.2rem;
		transform: translateX(-50%);
		line-height: 1;
		white-space: nowrap;
	}

	.dn-forensic__tick--first {
		transform: translateX(0);
	}

	.dn-forensic__tick--last {
		transform: translateX(-100%);
	}

	.dn-forensic__dr-card {
		border: 1px solid var(--dn-paper-border);
		border-radius: 0.25rem;
		background: var(--dn-paper-white);
		padding: 0.5rem 0.625rem;
		display: flex;
		flex-direction: column;
		gap: 0.375rem;
	}

	.dn-forensic__meter {
		height: 0.5rem;
		border-radius: 0.125rem;
		border: 1px solid var(--dn-paper-border);
		background: var(--dn-paper);
		overflow: hidden;
	}

	.dn-forensic__fill-ok {
		height: 100%;
		background: var(--color-success);
	}

	.dn-forensic__fill-warn {
		height: 100%;
		background: var(--dn-paper-warning);
	}
</style>

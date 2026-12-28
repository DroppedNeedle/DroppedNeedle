<!--
	Paper forensic slip for held files flagged by the opt-in audio verification
	checks (`suspect_transcode`, `lower_dynamic_range`, or MD5-failed `corrupt`).
	When `embedded` is true, renders inside an existing PaperPanel without
	nesting a second paper container.
-->
<script lang="ts">
	import { ShieldAlert, TriangleAlert } from 'lucide-svelte';

	import type { HeldFile } from '$lib/features/downloads/queries/types';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';

	interface Props {
		file: HeldFile;
		/** True when already inside a PaperPanel (such as HeldTrackMatchReceipt). */
		embedded?: boolean;
	}

	let { file, embedded = false }: Props = $props();

	const isSuspect = $derived(file.reason === 'suspect_transcode');
	const isDrDrop = $derived(file.reason === 'lower_dynamic_range');
	const isMd5Corrupt = $derived(file.reason === 'corrupt' && file.forensic_md5_mismatch === true);
	const show = $derived(isSuspect || isDrDrop || isMd5Corrupt);

	const nyquistHz = $derived(
		file.sample_rate && file.sample_rate > 0 ? file.sample_rate / 2 : 22050
	);
	const cutoffHz = $derived(file.forensic_cutoff_hz ?? null);
	const cutoffKhz = $derived(cutoffHz != null ? (cutoffHz / 1000).toFixed(1) : null);
	const nyquistKhz = $derived((nyquistHz / 1000).toFixed(nyquistHz % 1000 === 0 ? 0 : 2));
	const confidencePct = $derived(
		file.forensic_confidence != null ? Math.round(file.forensic_confidence * 100) : null
	);

	// 22-bar schematic spectral profile illustrating the measured cutoff relative to Nyquist.
	const BIN_COUNT = 22;
	const cutoffRatio = $derived(
		cutoffHz != null ? Math.max(0.15, Math.min(0.92, cutoffHz / nyquistHz)) : 0.73
	);
	const cutoffBinIndex = $derived(Math.round(cutoffRatio * BIN_COUNT));
	const spectralBins = $derived.by(() =>
		Array.from({ length: BIN_COUNT }, (_, i) => {
			const dead = i >= cutoffBinIndex;
			const heightPct = dead ? Math.max(6, 12 - (i - cutoffBinIndex)) : Math.max(58, 92 - i * 2);
			return { i, dead, heightPct };
		})
	);

	const existingDr = $derived(file.forensic_existing_dr_score ?? null);
	const incomingDr = $derived(file.forensic_dr_score ?? null);
	const drDrop = $derived(
		existingDr != null && incomingDr != null ? Math.round(existingDr - incomingDr) : null
	);
	const drWidthPct = (score: number | null) =>
		score == null ? 0 : Math.max(8, Math.min(100, Math.round((score / 18) * 100)));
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
				{#if confidencePct != null}
					<span class="dn-forensic__muted font-mono text-xs tabular-nums">
						{confidencePct}% confidence
					</span>
				{/if}
			</div>

			<div class="dn-forensic__plot">
				<svg
					viewBox="0 0 220 56"
					preserveAspectRatio="none"
					class="block h-14 w-full"
					aria-hidden="true"
					data-testid="spectral-cliff-svg"
				>
					{#each spectralBins as bin (bin.i)}
						{@const bh = (bin.heightPct / 100) * 50}
						<rect
							x={bin.i * 10 + 1}
							y={54 - bh}
							width="8"
							height={bh}
							rx="1"
							class={bin.dead ? 'dn-forensic__bin-dead' : 'dn-forensic__bin-live'}
						/>
					{/each}
					<line
						x1={cutoffRatio * 220}
						y1="2"
						x2={cutoffRatio * 220}
						y2="54"
						stroke-width="1.5"
						stroke-dasharray="3 2"
						class="dn-forensic__cliff-line"
					/>
				</svg>
				<div class="dn-forensic__axis font-mono text-[0.625rem] tabular-nums">
					<span>1 kHz</span>
					<span>6 kHz</span>
					<span>12 kHz</span>
					{#if cutoffKhz}
						<span class="dn-forensic__warn">{cutoffKhz} kHz cliff</span>
					{/if}
					<span>{nyquistKhz} kHz</span>
				</div>
			</div>

			<p class="dn-forensic__muted text-xs">
				Catches 128k/192k MP3 transcodes and dead-ceiling upsamples. Listen below or use anyway to
				override.
			</p>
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

			<p class="dn-forensic__muted text-xs">
				Your existing library copy stays untouched until you decide.
			</p>
		{:else if isMd5Corrupt}
			<p class="dn-forensic__err flex items-center gap-1.5 text-xs font-semibold">
				<ShieldAlert class="size-3.5 shrink-0" aria-hidden="true" />
				<span>FLAC STREAMINFO MD5 checksum mismatch</span>
			</p>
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
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: 0.5rem;
		border-top: 1px solid var(--dn-paper-border);
		padding-top: 0.25rem;
		color: var(--dn-muted);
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

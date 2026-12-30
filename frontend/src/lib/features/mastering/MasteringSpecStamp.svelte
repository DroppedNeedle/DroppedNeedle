<!--
	4-cell Mastering Spec Stamp (Format | Dynamics | Loudness | Integrity)
	replacing noisy 10-pill track badge dumps. Uses semantic DR tones
	(DR11+ teal, DR7-10 neutral, DR0-6 amber - never acid) and optionally
	launches the lazy-loaded On-Demand Spectrogram Inspector.
-->
<script lang="ts">
	import { Activity } from 'lucide-svelte';

	import Button from '$lib/ui/Button.svelte';
	import { formatSampleRate } from '$lib/utils/formatting';
	import { isLosslessCodec } from '$lib/utils/losslessCodecs';
	import type { TrackView } from '$lib/features/library/queries/types';
	import { drDescriptor, drSemanticTone } from './drLog';

	interface Props {
		track: Pick<
			TrackView,
			| 'id'
			| 'format'
			| 'bit_depth'
			| 'bit_rate'
			| 'sample_rate'
			| 'channels'
			| 'dr_score'
			| 'lra_lu'
			| 'true_peak_dbtp'
			| 'plr_db'
			| 'effective_bit_depth'
			| 'bit_depth_padded'
			| 'flac_md5_status'
			| 'transcode_verdict'
			| 'spectral_cutoff_hz'
		>;
		/** Optional integrated loudness in LUFS when known (e.g. from track loudness query). */
		integratedLufs?: number | null;
		/** Optional callback to open the on-demand spectrogram inspector for this track. */
		onInspectSpectrogram?: () => void;
	}

	let { track, integratedLufs = null, onInspectSpectrogram }: Props = $props();

	const isLossless = $derived(isLosslessCodec(track.format));

	const formatMain = $derived.by(() => {
		const codec = track.format ? track.format.toUpperCase() : 'AUDIO';
		const rate = formatSampleRate(track.sample_rate);
		if (isLossless) {
			if (track.bit_depth && rate) return `${codec} ${track.bit_depth}/${rate.replace(' kHz', '')}`;
			if (track.bit_depth) return `${codec} ${track.bit_depth}-bit`;
			if (rate) return `${codec} ${rate}`;
			return codec;
		}
		if (track.bit_rate) return `${codec} ${track.bit_rate} kbps`;
		return codec;
	});

	const channelText = $derived.by(() => {
		const ch = track.channels;
		if (!ch || ch <= 0) return null;
		if (ch === 1) return 'Mono';
		if (ch === 2) return 'Stereo';
		if (ch === 6) return '5.1';
		if (ch === 8) return '7.1';
		return `${ch}ch`;
	});

	const formatSub = $derived.by(() => {
		const parts: string[] = [];
		if (track.bit_depth_padded) {
			parts.push(`Padded ${track.effective_bit_depth ?? 16}-bit in ${track.bit_depth ?? 24}-bit`);
		} else if (track.effective_bit_depth != null) {
			parts.push(`Effective ${track.effective_bit_depth}-bit`);
		} else if (!isLossless && track.sample_rate) {
			const rate = formatSampleRate(track.sample_rate);
			if (rate) parts.push(rate);
		}
		if (channelText) parts.push(channelText);
		return parts.join(' · ') || (isLossless ? 'Lossless container' : 'Lossy container');
	});

	const drTone = $derived(drSemanticTone(track.dr_score));
	const drMain = $derived(
		track.dr_score != null && Number.isFinite(track.dr_score)
			? `DR${Math.round(track.dr_score)} · ${drDescriptor(track.dr_score)}`
			: 'Unmeasured'
	);
	const drSub = $derived.by(() => {
		const parts: string[] = [];
		if (track.plr_db != null && Number.isFinite(track.plr_db)) {
			parts.push(`PLR ${track.plr_db.toFixed(1)} dB`);
		}
		if (track.lra_lu != null && Number.isFinite(track.lra_lu)) {
			parts.push(`LRA ${track.lra_lu.toFixed(1)} LU`);
		}
		return parts.join(' · ') || 'Dynamics pending';
	});

	const lufsVal = $derived.by(() => {
		if (integratedLufs != null && Number.isFinite(integratedLufs)) return integratedLufs;
		if (
			track.true_peak_dbtp != null &&
			track.plr_db != null &&
			Number.isFinite(track.true_peak_dbtp) &&
			Number.isFinite(track.plr_db)
		) {
			return track.true_peak_dbtp - track.plr_db;
		}
		return null;
	});

	const loudnessMain = $derived(lufsVal != null ? `${lufsVal.toFixed(1)} LUFS` : 'Unmeasured');
	const loudnessSub = $derived(
		track.true_peak_dbtp != null && Number.isFinite(track.true_peak_dbtp)
			? `True Peak ${track.true_peak_dbtp >= 0 ? '+' : ''}${track.true_peak_dbtp.toFixed(1)} dBTP`
			: 'True peak pending'
	);

	const integrityState = $derived.by(
		(): {
			main: string;
			sub: string;
			tone: 'success' | 'warning' | 'error' | 'info' | 'neutral';
		} => {
			if (track.flac_md5_status === 'fail') {
				return {
					main: 'Corrupt MD5',
					sub: 'FLAC STREAMINFO hash mismatch',
					tone: 'error'
				};
			}
			if (track.transcode_verdict === 'suspect') {
				return {
					main: 'Suspect transcode',
					sub:
						track.spectral_cutoff_hz != null
							? `Cliff at ${(track.spectral_cutoff_hz / 1000).toFixed(1)} kHz`
							: 'Sharp high-frequency cutoff',
					tone: 'warning'
				};
			}
			if (track.transcode_verdict === 'upsampled_hires') {
				return {
					main: 'Upsampled hi-res',
					sub:
						track.spectral_cutoff_hz != null
							? `Band-limited near ${(track.spectral_cutoff_hz / 1000).toFixed(1)} kHz`
							: 'No energy above CD band',
					tone: 'info'
				};
			}
			if (track.bit_depth_padded) {
				return {
					main: 'Padded 24-bit',
					sub: `${track.effective_bit_depth ?? 16}-bit PCM in ${track.bit_depth ?? 24}-bit container`,
					tone: 'info'
				};
			}
			if (track.flac_md5_status === 'pass') {
				return {
					main: 'MD5 Verified',
					sub:
						track.spectral_cutoff_hz != null
							? `Clean to ${(track.spectral_cutoff_hz / 1000).toFixed(1)} kHz`
							: 'FLAC checksum passed',
					tone: 'success'
				};
			}
			if (track.transcode_verdict === 'clean') {
				return {
					main: 'Spectrum clean',
					sub:
						track.spectral_cutoff_hz != null
							? `Energy to ${(track.spectral_cutoff_hz / 1000).toFixed(1)} kHz`
							: 'Full bandwidth verified',
					tone: 'success'
				};
			}
			if (track.flac_md5_status === 'unset') {
				return {
					main: 'No MD5 stored',
					sub: 'Header checksum is zero',
					tone: 'neutral'
				};
			}
			return {
				main: isLossless ? 'Pending check' : 'Lossy source',
				sub: isLossless ? 'Awaiting background analysis' : 'Lossless checks skipped',
				tone: 'neutral'
			};
		}
	);
</script>

<div class="dn-spec-wrap" data-testid="track-mastering-stats">
	<div class="dn-spec-stamp">
		<div class="dn-spec-cell">
			<span class="dn-spec-k">Format</span>
			<span class="dn-spec-v">{formatMain}</span>
			<span class="dn-spec-sub">{formatSub}</span>
		</div>

		<div class="dn-spec-cell">
			<span class="dn-spec-k">Dynamics</span>
			<span
				class="dn-spec-v"
				class:text-success={drTone === 'success'}
				class:text-warning={drTone === 'warning'}
				data-dr-tone={drTone}
			>
				{drMain}
			</span>
			<span class="dn-spec-sub">{drSub}</span>
		</div>

		<div class="dn-spec-cell">
			<span class="dn-spec-k">Loudness</span>
			<span class="dn-spec-v">{loudnessMain}</span>
			<span class="dn-spec-sub">{loudnessSub}</span>
		</div>

		<div class="dn-spec-cell">
			<span class="dn-spec-k">Integrity</span>
			<span
				class="dn-spec-v"
				class:text-success={integrityState.tone === 'success'}
				class:text-warning={integrityState.tone === 'warning'}
				class:text-error={integrityState.tone === 'error'}
				class:text-info={integrityState.tone === 'info'}
			>
				{integrityState.main}
			</span>
			<span class="dn-spec-sub">{integrityState.sub}</span>
		</div>
	</div>

	{#if onInspectSpectrogram}
		<div class="mt-2 flex justify-end">
			<Button
				variant="outline"
				size="xs"
				icon={Activity}
				class="max-sm:min-h-11 pointer-coarse:min-h-11"
				onclick={onInspectSpectrogram}
			>
				Inspect spectrogram
			</Button>
		</div>
	{/if}
</div>

<style>
	.dn-spec-wrap {
		min-width: 0;
	}

	.dn-spec-stamp {
		display: grid;
		grid-template-columns: repeat(4, minmax(0, 1fr));
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background: var(--color-base-200);
		overflow: hidden;
	}

	.dn-spec-cell {
		display: flex;
		flex-direction: column;
		gap: 0.125rem;
		padding: 0.5rem 0.625rem;
		border-right: 1px solid var(--dn-line);
		min-width: 0;
	}

	.dn-spec-cell:last-child {
		border-right: 0;
	}

	.dn-spec-k {
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	.dn-spec-v {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		color: var(--color-base-content);
		overflow-wrap: break-word;
	}

	.dn-spec-sub {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
		overflow-wrap: break-word;
	}

	@media (max-width: 639px) {
		.dn-spec-stamp {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}

		.dn-spec-cell {
			border-bottom: 1px solid var(--dn-line);
		}

		.dn-spec-cell:nth-child(2n) {
			border-right: 0;
		}

		.dn-spec-cell:nth-last-child(-n + 2) {
			border-bottom: 0;
		}
	}
</style>

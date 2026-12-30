<!--
	Controlled Chaos cream paper Signal Path receipt tracing the live 4-stage
	audio chain (01 Source -> 02 Transport -> 03 Browser DSP -> 04 Output) from
	already-fetched player stores with zero extra network requests.

	100% honest status reporting:
	- Browser resampling (source sampleRate != AudioContext sampleRate) -> amber Resampled
	- Digital volume attenuation (< 100%) -> explicitly noted, never Bit-transparent
	- Lossless-to-lossless transcode (e.g. ALAC -> FLAC) -> teal/neutral Lossless transcode
	- Forensic provenance (`upsampled_hires`, `bit_depth_padded`, `Corrupt MD5`, `Suspect`)
	- Suspended/uninitialized AudioContext -> honest state
	- Vertical audio bus line connecting stages + "Open Sound DSP ->" link.

	Desktop (`inline` inside kit `Popover`): renders PaperPanel directly.
	Phone (< 640px) or `placement="sheet"`: renders paper bottom-sheet Modal.
-->
<script lang="ts">
	import { ArrowRight, X } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import { formatSampleRate } from '$lib/utils/formatting';
	import { isLosslessCodec } from '$lib/utils/losslessCodecs';
	import { playerStore } from '../state/player.svelte';
	import { playerDrawer } from '../state/playerDrawer.svelte';
	import { playbackTelemetry } from '../state/playbackTelemetry.svelte';
	import { crossfade } from '../state/crossfade.svelte';
	import { eqStore } from '../state/eq.svelte';
	import { autoEqStore } from '../state/autoEq.svelte';
	import { crossfeedStore } from '../state/crossfeed.svelte';
	import { gearProfilesStore } from '../state/gearProfiles.svelte';
	import type { Bs2bPreset } from '../playback/bs2b';

	interface Props {
		open?: boolean;
		/** `'inline'` renders inside kit `Popover`; `'sheet'` renders inside bottom-sheet `Modal`. */
		placement?: 'inline' | 'popover' | 'sheet';
		onclose: () => void;
	}

	let { open = $bindable(true), placement = 'inline', onclose }: Props = $props();

	const BS2B_NAMES: Record<Exclude<Bs2bPreset, 'off'>, string> = {
		default: 'Default (700 Hz, 4.5 dB)',
		cmoy: 'Chu Moy (700 Hz, 6.0 dB)',
		jmeier: 'Jan Meier (650 Hz, 9.5 dB)'
	};
	const REMOTE_NAMES: Record<string, string> = {
		jellyfin: 'Jellyfin',
		navidrome: 'Navidrome',
		plex: 'Plex'
	};

	const useModal = $derived(placement === 'sheet');
	const titleId = $props.id();

	const np = $derived(playerStore.nowPlaying);
	const loudness = $derived(playbackTelemetry.currentLoudness);
	const replayGain = $derived(playbackTelemetry.replayGain);
	const transcodeFormat = $derived(playbackTelemetry.transcodeFormat);
	const transcodeBitrates = $derived(playbackTelemetry.transcodeBitrates);
	const ctxRate = $derived(playbackTelemetry.audioContextSampleRate);
	const ctxState = $derived(playbackTelemetry.audioContextState);
	const shared = $derived(playerStore.shared);
	const remoteOutput = $derived(shared?.remoteOutput ?? null);
	const masterVolume = $derived(playerStore.volume);

	const sourceType = $derived(np?.sourceType ?? 'local');
	const isYouTube = $derived(sourceType === 'youtube');
	const isPreview = $derived(sourceType === 'preview' || Boolean(np?.isPreview));
	const isRemote = $derived(
		sourceType === 'jellyfin' || sourceType === 'navidrome' || sourceType === 'plex'
	);
	const isLossless = $derived(isLosslessCodec(np?.format));
	const dspBypassed = $derived(isYouTube || isPreview || remoteOutput !== null);
	const userDspDry = $derived(gearProfilesStore.dspBypassed);

	const isLosslessTranscode = $derived(
		isLossless && (playerStore.converting || transcodeFormat !== null) && transcodeFormat === 'flac'
	);
	const isLossyTranscode = $derived(
		(playerStore.converting || transcodeFormat !== null) && !isLosslessTranscode
	);

	const isResampled = $derived(
		!dspBypassed &&
			ctxRate != null &&
			ctxRate > 0 &&
			np?.sampleRate != null &&
			np.sampleRate > 0 &&
			Math.abs(ctxRate - np.sampleRate) >= 10
	);
	const isDigitalVolumeAttenuated = $derived(!dspBypassed && masterVolume < 100);
	const isCtxNotRunning = $derived(!dspBypassed && ctxState !== 'running');

	const eqHasCurve = $derived(eqStore.enabled && eqStore.gains.some((g) => Math.abs(g) > 0.01));

	const anyDspModifying = $derived.by(() => {
		if (dspBypassed) return false;
		const rgActive = crossfade.evenOutVolume && replayGain !== null && replayGain.mode !== 'none';
		const autoEqActive =
			!userDspDry && (autoEqStore.active || autoEqStore.hasTilt || autoEqStore.hasHeadroomTrim);
		const graphicActive = !userDspDry && eqHasCurve;
		const bs2bActive = !userDspDry && crossfeedStore.active && !playbackTelemetry.monoSource;
		return rgActive || graphicActive || autoEqActive || bs2bActive;
	});

	const isBitTransparent = $derived(
		!dspBypassed &&
			!anyDspModifying &&
			!isResampled &&
			!isDigitalVolumeAttenuated &&
			!isCtxNotRunning &&
			!isLossyTranscode
	);

	const purityBadge = $derived.by((): { label: string; tone: 'ok' | 'warn' | 'neutral' } => {
		if (remoteOutput) {
			return {
				label: remoteOutput.converted ? 'Sonos FLAC' : 'Sonos Direct',
				tone: isLossless ? 'ok' : 'neutral'
			};
		}
		if (isYouTube) return { label: 'YouTube', tone: 'warn' };
		if (isPreview) return { label: '30s Preview', tone: 'warn' };
		if (loudness?.flac_md5_status === 'fail') return { label: 'Corrupt MD5', tone: 'warn' };
		if (loudness?.transcode_verdict === 'suspect') return { label: 'Suspect', tone: 'warn' };
		if (isLossyTranscode) return { label: 'Transcoded', tone: 'warn' };
		if (isResampled) return { label: 'Resampled', tone: 'warn' };
		if (loudness?.transcode_verdict === 'upsampled_hires') {
			return { label: 'Upsampled', tone: 'warn' };
		}
		if (loudness?.bit_depth_padded) return { label: 'Padded 24-bit', tone: 'neutral' };
		if (isLosslessTranscode) return { label: 'Lossless transcode', tone: 'ok' };
		if (isRemote) return { label: REMOTE_NAMES[sourceType] ?? 'Remote', tone: 'neutral' };
		if (isLossless && isBitTransparent) return { label: 'Lossless', tone: 'ok' };
		if (isLossless) return { label: 'Enhanced', tone: 'ok' };
		return { label: 'Lossy', tone: 'neutral' };
	});

	const trackSubtitle = $derived.by(() => {
		if (!np) return 'No active track';
		return [np.trackName || np.albumName, np.artistName].filter(Boolean).join(' · ');
	});

	const channelLabel = $derived.by(() => {
		const ch = np?.audioChannels;
		if (!ch || ch <= 0) return null;
		if (ch === 1) return 'Mono';
		if (ch === 2) return 'Stereo';
		if (ch === 6) return '5.1';
		if (ch === 8) return '7.1';
		return `${ch}ch`;
	});

	const sourceMain = $derived.by(() => {
		if (!np) return 'No source loaded';
		if (isYouTube) return 'YouTube embed stream';
		if (isPreview) return '30-second preview clip';
		const codec = np.format ? np.format.toUpperCase() : 'Audio';
		const depth = np.bitDepth && np.bitDepth > 0 ? `${np.bitDepth}-bit` : null;
		const rate = formatSampleRate(np.sampleRate);
		const bitrate = !isLossless && np.bitRate && np.bitRate > 0 ? `${np.bitRate} kbps` : null;
		const spec = [depth, rate, bitrate, channelLabel].filter(Boolean).join(' / ');
		if (isRemote) {
			const host = REMOTE_NAMES[sourceType] ?? sourceType;
			return spec ? `${host} · ${codec} ${spec}` : `${host} · ${codec}`;
		}
		return spec ? `${codec} ${spec}` : codec;
	});

	const sourceLufs = $derived.by(() => {
		if (loudness?.track_gain_db == null) return null;
		return `${(-18 - loudness.track_gain_db).toFixed(1)} LUFS`;
	});

	const transportMain = $derived.by(() => {
		if (remoteOutput) {
			if (remoteOutput.converted) {
				const rate = formatSampleRate(remoteOutput.targetRate) ?? '48 kHz';
				return `Server transcode -> FLAC ${rate} / ${remoteOutput.targetBits}-bit`;
			}
			if (remoteOutput.transport === 'sonos_cloud') {
				return isLossless
					? 'Direct lossless stream to Sonos (Cloud)'
					: 'Direct stream to Sonos (Cloud)';
			}
			return isLossless ? 'Direct lossless stream to Sonos (LAN)' : 'Direct stream to Sonos (LAN)';
		}
		if (isYouTube) return 'YouTube iframe player';
		if (isPreview) return 'Direct preview CDN stream';
		const target = transcodeFormat;
		if (playerStore.converting || target) {
			if (target === 'opus') {
				const kbps = transcodeBitrates?.opus_kbps;
				return kbps ? `Server transcode -> Opus ${kbps} kbps` : 'Server transcode -> Opus';
			}
			if (target === 'mp3') {
				const kbps = transcodeBitrates?.mp3_kbps;
				return kbps ? `Server transcode -> MP3 ${kbps} kbps` : 'Server transcode -> MP3';
			}
			if (target === 'flac') {
				return isLossless ? 'Lossless server transcode -> FLAC' : 'Server transcode -> FLAC';
			}
			return 'Server transcode for browser';
		}
		if (isRemote) {
			return `Remote ${REMOTE_NAMES[sourceType] ?? sourceType} relay`;
		}
		return isLossless ? 'Direct lossless stream' : 'Direct original stream';
	});

	const transportFact = $derived.by(() => {
		if (remoteOutput) {
			if (remoteOutput.converted) {
				return `Converted to seekable FLAC (${remoteOutput.maxBitDepth}-bit / 48 kHz room ceiling)`;
			}
			if (remoteOutput.transport === 'sonos_cloud') {
				return 'Bit-exact HTTP range stream fetched by Sonos Cloud';
			}
			return 'Bit-exact local HTTP range stream to Sonos speaker';
		}
		const parts: string[] = [];
		if (isYouTube) {
			parts.push('Streamed directly by YouTube outside DroppedNeedle');
		} else if (isPreview) {
			parts.push('Unrouted <audio> element (cross-origin preview)');
		} else if (isLosslessTranscode) {
			parts.push('Lossless PCM re-packed to FLAC for browser playback (zero lossy compression)');
		} else if (playerStore.converting || transcodeFormat) {
			parts.push('Converted on the fly for browser compatibility');
		} else if (isRemote) {
			parts.push('Relayed through DroppedNeedle stream gateway');
		} else {
			parts.push('Bit-exact HTTP range stream from local library');
		}
		if (shared) parts.push(`Jam: ${shared.line}`);
		return parts.join(' · ');
	});

	const dspSummaryHeadline = $derived.by(() => {
		if (remoteOutput) return 'Bypassed (remote speaker)';
		if (dspBypassed) return 'Browser DSP bypassed';
		if (isCtxNotRunning) return `AudioContext ${ctxState ?? 'not started'}`;
		if (userDspDry) return 'DSP bypassed (Dry A/B active)';
		if (anyDspModifying) return 'Web Audio processing active';
		if (isDigitalVolumeAttenuated) return `Digital volume attenuation (${masterVolume}%)`;
		if (isResampled) return 'Browser mixer resampling active';
		return 'Bit-transparent pass-through';
	});

	const replayGainLine = $derived.by(() => {
		if (!crossfade.evenOutVolume) return 'ReplayGain: Off';
		if (!replayGain || replayGain.mode === 'none') return 'ReplayGain: No loudness data';
		const modeLabel = replayGain.mode === 'album' ? 'Album' : 'Track';
		const sign = replayGain.appliedDb >= 0 ? '+' : '';
		const src = replayGain.source === 'measured' ? 'measured' : 'tags';
		const lim = replayGain.peakLimited ? ', peak limited' : '';
		return `ReplayGain: ${modeLabel} ${sign}${replayGain.appliedDb.toFixed(1)} dB (${src}${lim})`;
	});

	const autoEqLine = $derived.by(() => {
		if (userDspDry) return 'AutoEQ / Tilt: Bypassed (Dry)';
		const parts: string[] = [];
		if (autoEqStore.active && autoEqStore.profile) {
			const p = autoEqStore.profile;
			parts.push(`${p.name} (${p.preampDb.toFixed(1)} dB, ${p.filters.length} bands)`);
		}
		if (autoEqStore.hasTilt) {
			parts.push(
				`Tilt W:${autoEqStore.warmthDb > 0 ? '+' : ''}${autoEqStore.warmthDb.toFixed(1)} / A:${autoEqStore.airDb > 0 ? '+' : ''}${autoEqStore.airDb.toFixed(1)} dB`
			);
		}
		if (autoEqStore.hasHeadroomTrim) {
			parts.push(`Headroom trim ${autoEqStore.headroomTrimDb.toFixed(1)} dB`);
		}
		return parts.length > 0 ? `AutoEQ: ${parts.join(' · ')}` : 'AutoEQ: Off';
	});

	const graphicEqLine = $derived.by(() => {
		if (userDspDry) return '10-band EQ: Bypassed (Dry)';
		if (!eqHasCurve) return '10-band EQ: Flat';
		return `10-band EQ: ${eqStore.activePreset ?? 'Custom'}`;
	});

	const crossfeedLine = $derived.by(() => {
		if (crossfeedStore.preset === 'off') return 'BS2B Crossfeed: Off';
		if (userDspDry) return 'BS2B Crossfeed: Bypassed (Dry)';
		if (!crossfeedStore.supported) return 'BS2B Crossfeed: Unavailable in this browser';
		if (playbackTelemetry.monoSource) return 'BS2B Crossfeed: Auto-bypassed on mono';
		return `BS2B Crossfeed: ${BS2B_NAMES[crossfeedStore.preset]}`;
	});

	const outputMain = $derived.by(() => {
		if (remoteOutput) return `Sonos · ${remoteOutput.roomName}`;
		if (dspBypassed) return 'Browser media output';
		if (ctxRate && ctxRate > 0) {
			return `AudioContext @ ${(ctxRate / 1000).toFixed(1)} kHz`;
		}
		return 'AudioContext pending';
	});

	const outputResampleNote = $derived.by(() => {
		if (!isResampled || !ctxRate || !np?.sampleRate) return null;
		return `Browser resamples ${(np.sampleRate / 1000).toFixed(1)} kHz -> ${(ctxRate / 1000).toFixed(1)} kHz`;
	});

	const outputSuspendedWarning = $derived(
		!dspBypassed && (ctxState === 'suspended' || ctxState === 'interrupted')
	);

	function openSoundDsp(): void {
		playerDrawer.tab = 'eq';
		playerDrawer.open = true;
		onclose();
	}
</script>

{#snippet receiptBody()}
	<div class="dn-sig" data-testid="signal-path-receipt">
		<div class="dn-sig__head">
			<div class="min-w-0">
				{#if !useModal}
					<p id={titleId} class="dn-sig__title">Signal path</p>
				{/if}
				<p class="dn-sig__sub truncate">{trackSubtitle}</p>
			</div>
			<div class="flex shrink-0 items-center gap-1.5">
				<span
					class={[
						'dn-sig__badge',
						purityBadge.tone === 'ok' && 'dn-sig__badge--ok',
						purityBadge.tone === 'warn' && 'dn-sig__badge--warn'
					]}
					data-testid="signal-path-purity"
				>
					{purityBadge.label}
				</span>
				{#if !useModal}
					<IconButton icon={X} size="xs" label="Close signal path" onclick={onclose} />
				{/if}
			</div>
		</div>

		<ol class="dn-sig__chain">
			<li class="dn-sig__step">
				<span class="dn-sig__rail" aria-hidden="true">
					<span class="dn-sig__num">01</span>
					<span class="dn-sig__bus"></span>
				</span>
				<div class="min-w-0">
					<p class="dn-sig__label">Source</p>
					<p class="dn-sig__main">{sourceMain}</p>
					<div class="dn-sig__facts">
						{#if isRemote}
							<span>Remote media server (local forensics unavailable)</span>
						{:else if isYouTube}
							<span>Codec managed by YouTube</span>
						{:else if isPreview}
							<span>External 30s preview</span>
						{:else if loudness}
							{#if loudness.bit_depth_padded}
								<span class="dn-sig__warn">
									Padded {loudness.effective_bit_depth ?? 16}-bit in {np?.bitDepth ?? 24}-bit
								</span>
							{:else if loudness.bit_depth_padded === false && loudness.effective_bit_depth != null}
								<span>Effective {loudness.effective_bit_depth}-bit</span>
							{/if}
							{#if loudness.flac_md5_status === 'pass'}
								<span class="dn-sig__ok">MD5 Verified</span>
							{:else if loudness.flac_md5_status === 'fail'}
								<span class="dn-sig__err">MD5 Corrupt</span>
							{:else if loudness.flac_md5_status === 'unset'}
								<span>No MD5</span>
							{/if}
							{#if loudness.transcode_verdict === 'suspect'}
								<span class="dn-sig__warn">
									Suspect transcode{loudness.spectral_cutoff_hz
										? ` (${(loudness.spectral_cutoff_hz / 1000).toFixed(1)} kHz)`
										: ''}
								</span>
							{:else if loudness.transcode_verdict === 'upsampled_hires'}
								<span class="dn-sig__warn">Upsampled hi-res (band-limited)</span>
							{/if}
							{#if loudness.dr_score != null}
								<span>DR{Math.round(loudness.dr_score)}</span>
							{/if}
							{#if loudness.plr_db != null}
								<span>PLR {loudness.plr_db.toFixed(1)} dB</span>
							{/if}
							{#if sourceLufs}
								<span>{sourceLufs}</span>
							{/if}
							{#if loudness.true_peak_dbtp != null}
								<span>TP {loudness.true_peak_dbtp.toFixed(1)} dBTP</span>
							{/if}
							{#if loudness.lra_lu != null}
								<span>LRA {loudness.lra_lu.toFixed(1)} LU</span>
							{/if}
						{:else}
							<span>Awaiting background analysis</span>
						{/if}
					</div>
				</div>
			</li>

			<li class="dn-sig__step">
				<span class="dn-sig__rail" aria-hidden="true">
					<span class="dn-sig__num">02</span>
					<span class="dn-sig__bus"></span>
				</span>
				<div class="min-w-0">
					<p class="dn-sig__label">Server / Transport</p>
					<p class="dn-sig__main">{transportMain}</p>
					<p class="dn-sig__facts">{transportFact}</p>
				</div>
			</li>

			<li class="dn-sig__step">
				<span class="dn-sig__rail" aria-hidden="true">
					<span class="dn-sig__num">03</span>
					<span class="dn-sig__bus"></span>
				</span>
				<div class="min-w-0">
					<p class="dn-sig__label">Browser DSP</p>
					{#if dspBypassed}
						<p class="dn-sig__main" class:dn-sig__warn={!remoteOutput}>{dspSummaryHeadline}</p>
						<p class="dn-sig__facts">
							{remoteOutput
								? 'Browser EQ, AutoEQ, Crossfeed and Crossfade do not apply to Sonos output'
								: isYouTube
									? 'YouTube embeds play inside an iframe outside Web Audio'
									: '30s previews play on an unrouted element outside Web Audio'}
						</p>
					{:else}
						<p class="dn-sig__main" class:dn-sig__warn={isCtxNotRunning || userDspDry}>
							{dspSummaryHeadline}
						</p>
						<ul class="dn-sig__dsp-list">
							<li>{replayGainLine}</li>
							<li>{autoEqLine}</li>
							<li>{graphicEqLine}</li>
							<li
								class:dn-sig__warn={crossfeedStore.preset !== 'off' &&
									(!crossfeedStore.supported || playbackTelemetry.monoSource)}
							>
								{crossfeedLine}
							</li>
							{#if isDigitalVolumeAttenuated}
								<li>Master volume: {masterVolume}% (post-meter gain stage)</li>
							{/if}
						</ul>
					{/if}
				</div>
			</li>

			<li class="dn-sig__step dn-sig__step--last">
				<span class="dn-sig__rail" aria-hidden="true">
					<span class="dn-sig__num">04</span>
				</span>
				<div class="min-w-0">
					<p class="dn-sig__label">Output</p>
					<p class="dn-sig__main">{outputMain}</p>
					<div class="dn-sig__facts">
						{#if remoteOutput}
							<span>
								{remoteOutput.transport === 'sonos_lan' ? 'Local network (UPnP)' : 'Sonos Cloud'} · Volume
								{remoteOutput.muted ? 'Muted' : `${remoteOutput.volume}%`}
							</span>
						{:else if dspBypassed}
							<span>System audio device</span>
						{:else if outputSuspendedWarning}
							<span class="dn-sig__warn">
								AudioContext {ctxState} - tap Play to resume Web Audio DSP
							</span>
						{:else}
							<span>Web Audio {ctxState ?? 'not initialized'}</span>
							{#if outputResampleNote}
								<span class="dn-sig__warn">{outputResampleNote}</span>
							{/if}
						{/if}
					</div>
				</div>
			</li>
		</ol>

		{#if !dspBypassed}
			<div class="dn-sig__foot">
				<Button
					variant="paper"
					size="xs"
					icon={ArrowRight}
					iconPosition="end"
					onclick={openSoundDsp}
				>
					Open Sound DSP
				</Button>
			</div>
		{/if}
	</div>
{/snippet}

{#if useModal}
	{#if open}
		<Modal bind:open paper bottomSheet closeButton size="sm" title="Signal path" {onclose}>
			{@render receiptBody()}
		</Modal>
	{/if}
{:else}
	<PaperPanel scrollBody class="max-h-[calc(100dvh-2rem)]">
		<div class="p-3.5">
			{@render receiptBody()}
		</div>
	</PaperPanel>
{/if}

<style>
	.dn-sig {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		color: var(--dn-paper-content);
	}

	.dn-sig__head {
		display: flex;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.5rem;
		padding-bottom: 0.625rem;
		border-bottom: 1px solid var(--dn-paper-border);
	}

	.dn-sig__title {
		margin: 0;
		font-family: var(--font-display);
		font-size: 1.125rem;
		line-height: 1;
		letter-spacing: 0.03em;
		text-transform: uppercase;
	}

	.dn-sig__sub {
		margin-top: 0.2rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		color: var(--dn-muted);
	}

	.dn-sig__badge {
		display: inline-flex;
		align-items: center;
		padding: 0.1875rem 0.4375rem;
		border-radius: 999px;
		border: 1px solid var(--dn-paper-border);
		background: var(--dn-paper-white);
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 600;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--dn-paper-content);
	}

	.dn-sig__badge--ok {
		border-color: var(--color-success);
		color: var(--color-success);
	}

	.dn-sig__badge--warn {
		border-color: var(--dn-paper-warning);
		color: var(--dn-paper-warning);
	}

	.dn-sig__chain {
		margin: 0.25rem 0 0;
		padding: 0;
		list-style: none;
		display: flex;
		flex-direction: column;
	}

	.dn-sig__step {
		display: grid;
		grid-template-columns: 1.5rem minmax(0, 1fr);
		gap: 0.5rem;
		padding: 0.5rem 0;
		border-bottom: 1px dashed var(--dn-paper-border);
	}

	.dn-sig__step--last {
		border-bottom: none;
		padding-bottom: 0.25rem;
	}

	.dn-sig__rail {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 0.25rem;
	}

	.dn-sig__bus {
		width: 1.5px;
		flex: 1;
		min-height: 1rem;
		background: var(--dn-paper-border);
	}

	.dn-sig__num {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		color: var(--dn-muted);
		padding-top: 0.0625rem;
		line-height: 1;
	}

	.dn-sig__label {
		font-family: var(--font-mono);
		font-size: 0.625rem;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	.dn-sig__main {
		margin-top: 0.125rem;
		font-size: 0.8125rem;
		font-weight: 600;
		line-height: 1.3;
	}

	.dn-sig__facts {
		margin-top: 0.2rem;
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 0.625rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		line-height: 1.35;
		color: var(--dn-muted);
	}

	.dn-sig__dsp-list {
		margin: 0.2rem 0 0;
		padding: 0;
		list-style: none;
		display: flex;
		flex-direction: column;
		gap: 0.125rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		line-height: 1.35;
		color: var(--dn-muted);
	}

	.dn-sig__foot {
		margin-top: 0.5rem;
		padding-top: 0.5rem;
		border-top: 1px solid var(--dn-paper-border);
		display: flex;
		justify-content: flex-end;
	}

	.dn-sig__ok {
		color: var(--color-success);
		font-weight: 600;
	}

	.dn-sig__warn {
		color: var(--dn-paper-warning);
		font-weight: 600;
	}

	.dn-sig__err {
		color: var(--color-error);
		font-weight: 600;
	}
</style>

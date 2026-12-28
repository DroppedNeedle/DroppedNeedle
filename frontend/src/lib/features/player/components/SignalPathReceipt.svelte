<!--
	Controlled Chaos cream paper Signal Path receipt tracing the live 4-stage
	audio chain (01 Source -> 02 Transport -> 03 Browser DSP -> 04 Output) from
	already-fetched player stores with zero extra network requests.

	Desktop (`placement="popover"` at >= 640px): anchored floating PaperPanel.
	Phone (< 640px) or `placement="sheet"`: paper bottom-sheet Modal.
-->
<script lang="ts">
	import { onMount } from 'svelte';
	import { X } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import { formatSampleRate } from '$lib/utils/formatting';
	import { playerStore } from '../state/player.svelte';
	import { playbackTelemetry } from '../state/playbackTelemetry.svelte';
	import { crossfade } from '../state/crossfade.svelte';
	import { eqStore } from '../state/eq.svelte';
	import { autoEqStore } from '../state/autoEq.svelte';
	import { crossfeedStore } from '../state/crossfeed.svelte';
	import type { Bs2bPreset } from '../playback/bs2b';

	interface Props {
		open: boolean;
		placement?: 'popover' | 'sheet';
		side?: 'above' | 'below';
		anchor?: HTMLElement | null;
		onclose: () => void;
	}

	let {
		open = $bindable(false),
		placement = 'popover',
		side = 'above',
		anchor = null,
		onclose
	}: Props = $props();

	const LOSSLESS_CODECS = new Set(['flac', 'alac', 'wav', 'aiff', 'dsd', 'ape', 'wv', 'pcm']);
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

	let isPhone = $state(
		typeof window !== 'undefined' && typeof window.matchMedia === 'function'
			? window.matchMedia('(max-width: 639px)').matches
			: false
	);
	let popoverEl = $state<HTMLDivElement | null>(null);
	let popLeft = $state(16);
	let popTop = $state(16);
	let popWidth = $state(344);
	const titleId = $props.id();

	const useModal = $derived(placement === 'sheet' || isPhone || !anchor);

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

	function positionPopover(): void {
		if (!anchor || typeof window === 'undefined') return;
		const rect = anchor.getBoundingClientRect();
		const vw = document.documentElement.clientWidth;
		const vh = document.documentElement.clientHeight;
		const gutter = 12;
		const width = Math.min(352, vw - gutter * 2);
		popWidth = width;
		const left = Math.max(gutter, Math.min(rect.left, vw - gutter - width));
		popLeft = left;

		const maxPanelHeight = Math.max(200, vh - gutter * 2);
		const estHeight = Math.min(popoverEl?.offsetHeight || 360, maxPanelHeight);
		const preferAbove = side === 'above';
		if (preferAbove && rect.top - estHeight - 10 >= gutter) {
			popTop = rect.top - estHeight - 10;
		} else if (!preferAbove && rect.bottom + estHeight + 10 <= vh - gutter) {
			popTop = rect.bottom + 10;
		} else if (rect.top >= vh - rect.bottom) {
			popTop = Math.max(gutter, rect.top - estHeight - 10);
		} else {
			popTop = Math.max(gutter, Math.min(vh - gutter - estHeight, rect.bottom + 10));
		}
	}

	$effect(() => {
		if (!open || useModal) return;
		positionPopover();
		const frame = requestAnimationFrame(positionPopover);
		const onResize = () => positionPopover();
		const onKey = (e: KeyboardEvent) => {
			if (e.key === 'Escape') {
				e.preventDefault();
				e.stopPropagation();
				onclose();
				anchor?.focus();
			}
		};
		const onPointerDown = (e: PointerEvent) => {
			const target = e.target as Node | null;
			if (!target) return;
			if (popoverEl?.contains(target) || anchor?.contains(target)) return;
			onclose();
		};
		window.addEventListener('resize', onResize);
		window.addEventListener('scroll', onResize, true);
		document.addEventListener('keydown', onKey, true);
		document.addEventListener('pointerdown', onPointerDown, true);
		return () => {
			cancelAnimationFrame(frame);
			window.removeEventListener('resize', onResize);
			window.removeEventListener('scroll', onResize, true);
			document.removeEventListener('keydown', onKey, true);
			document.removeEventListener('pointerdown', onPointerDown, true);
		};
	});

	const np = $derived(playerStore.nowPlaying);
	const loudness = $derived(playbackTelemetry.currentLoudness);
	const replayGain = $derived(playbackTelemetry.replayGain);
	const transcodeFormat = $derived(playbackTelemetry.transcodeFormat);
	const transcodeBitrates = $derived(playbackTelemetry.transcodeBitrates);
	const ctxRate = $derived(playbackTelemetry.audioContextSampleRate);
	const ctxState = $derived(playbackTelemetry.audioContextState);
	const shared = $derived(playerStore.shared);

	const sourceType = $derived(np?.sourceType ?? 'local');
	const isYouTube = $derived(sourceType === 'youtube');
	const isPreview = $derived(sourceType === 'preview' || Boolean(np?.isPreview));
	const isRemote = $derived(
		sourceType === 'jellyfin' || sourceType === 'navidrome' || sourceType === 'plex'
	);
	const isLossless = $derived(np?.format ? LOSSLESS_CODECS.has(np.format.toLowerCase()) : false);
	const dspBypassed = $derived(isYouTube || isPreview);

	const eqHasCurve = $derived(eqStore.enabled && eqStore.gains.some((g) => Math.abs(g) > 0.01));

	const anyDspModifying = $derived.by(() => {
		if (dspBypassed) return false;
		const rgActive = crossfade.evenOutVolume && replayGain !== null && replayGain.mode !== 'none';
		const autoEqActive = autoEqStore.active;
		const bs2bActive = crossfeedStore.active && !playbackTelemetry.monoSource;
		return rgActive || eqHasCurve || autoEqActive || bs2bActive;
	});

	const purityBadge = $derived.by((): { label: string; tone: 'ok' | 'warn' | 'neutral' } => {
		if (isYouTube) return { label: 'YouTube', tone: 'warn' };
		if (isPreview) return { label: '30s Preview', tone: 'warn' };
		if (loudness?.flac_md5_status === 'fail') return { label: 'Corrupt MD5', tone: 'warn' };
		if (loudness?.transcode_verdict === 'suspect') return { label: 'Suspect', tone: 'warn' };
		if (playerStore.converting || transcodeFormat) return { label: 'Transcoded', tone: 'warn' };
		if (isRemote) return { label: REMOTE_NAMES[sourceType] ?? 'Remote', tone: 'neutral' };
		if (isLossless && !anyDspModifying) return { label: 'Lossless', tone: 'ok' };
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
			if (target === 'flac') return 'Server transcode -> FLAC';
			return 'Server transcode for browser';
		}
		if (isRemote) {
			return `Remote ${REMOTE_NAMES[sourceType] ?? sourceType} relay`;
		}
		return isLossless ? 'Direct lossless stream' : 'Direct original stream';
	});

	const transportFact = $derived.by(() => {
		const parts: string[] = [];
		if (isYouTube) {
			parts.push('Streamed directly by YouTube outside DroppedNeedle');
		} else if (isPreview) {
			parts.push('Unrouted <audio> element (cross-origin preview)');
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
		if (!autoEqStore.active || !autoEqStore.profile) return 'AutoEQ: Off';
		const p = autoEqStore.profile;
		return `AutoEQ: ${p.name} (${p.preampDb.toFixed(1)} dB preamp, ${p.filters.length} bands)`;
	});

	const graphicEqLine = $derived.by(() => {
		if (!eqHasCurve) return '10-band EQ: Flat';
		return `10-band EQ: ${eqStore.activePreset ?? 'Custom'}`;
	});

	const crossfeedLine = $derived.by(() => {
		if (crossfeedStore.preset === 'off') return 'BS2B Crossfeed: Off';
		if (!crossfeedStore.supported) return 'BS2B Crossfeed: Unavailable in this browser';
		if (playbackTelemetry.monoSource) return 'BS2B Crossfeed: Auto-bypassed on mono';
		return `BS2B Crossfeed: ${BS2B_NAMES[crossfeedStore.preset]}`;
	});

	const outputMain = $derived.by(() => {
		if (dspBypassed) return 'Browser media output';
		if (ctxRate && ctxRate > 0) {
			return `AudioContext @ ${(ctxRate / 1000).toFixed(1)} kHz`;
		}
		return 'AudioContext pending';
	});

	const outputResampleNote = $derived.by(() => {
		if (dspBypassed || !ctxRate || !np?.sampleRate || np.sampleRate <= 0) return null;
		if (Math.abs(ctxRate - np.sampleRate) < 10) return null;
		return `Browser resamples ${(np.sampleRate / 1000).toFixed(1)} kHz -> ${(ctxRate / 1000).toFixed(1)} kHz`;
	});

	const outputSuspendedWarning = $derived(
		!dspBypassed && (ctxState === 'suspended' || ctxState === 'interrupted')
	);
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
				>
					{purityBadge.label}
				</span>
				{#if !useModal}
					<IconButton
						icon={X}
						size="xs"
						label="Close signal path"
						onclick={() => {
							onclose();
							anchor?.focus();
						}}
					/>
				{/if}
			</div>
		</div>

		<ol class="dn-sig__chain">
			<li class="dn-sig__step">
				<span class="dn-sig__num" aria-hidden="true">01</span>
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
								<span class="dn-sig__warn">Upsampled hi-res</span>
							{/if}
							{#if loudness.dr_score != null}
								<span>DR{Math.round(loudness.dr_score)}</span>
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
							<span>Awaiting background measurement</span>
						{/if}
					</div>
				</div>
			</li>

			<li class="dn-sig__step">
				<span class="dn-sig__num" aria-hidden="true">02</span>
				<div class="min-w-0">
					<p class="dn-sig__label">Transport</p>
					<p class="dn-sig__main">{transportMain}</p>
					<p class="dn-sig__facts">{transportFact}</p>
				</div>
			</li>

			<li class="dn-sig__step">
				<span class="dn-sig__num" aria-hidden="true">03</span>
				<div class="min-w-0">
					<p class="dn-sig__label">Browser DSP</p>
					{#if dspBypassed}
						<p class="dn-sig__main dn-sig__warn">Browser DSP bypassed</p>
						<p class="dn-sig__facts">
							{isYouTube
								? 'YouTube embeds play inside an iframe outside Web Audio'
								: '30s previews play on an unrouted element outside Web Audio'}
						</p>
					{:else}
						<p class="dn-sig__main">
							{anyDspModifying ? 'Web Audio processing active' : 'Bit-transparent pass-through'}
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
						</ul>
					{/if}
				</div>
			</li>

			<li class="dn-sig__step">
				<span class="dn-sig__num" aria-hidden="true">04</span>
				<div class="min-w-0">
					<p class="dn-sig__label">Output</p>
					<p class="dn-sig__main">{outputMain}</p>
					<div class="dn-sig__facts">
						{#if dspBypassed}
							<span>System audio device</span>
						{:else if outputSuspendedWarning}
							<span class="dn-sig__warn">
								AudioContext {ctxState} - tap Play to resume Web Audio DSP
							</span>
						{:else}
							<span>Web Audio {ctxState ?? 'ready'}</span>
							{#if outputResampleNote}
								<span>{outputResampleNote}</span>
							{/if}
						{/if}
					</div>
				</div>
			</li>
		</ol>
	</div>
{/snippet}

{#if open}
	{#if useModal}
		<Modal bind:open paper bottomSheet closeButton size="sm" title="Signal path" {onclose}>
			{@render receiptBody()}
		</Modal>
	{:else}
		<div
			bind:this={popoverEl}
			role="dialog"
			aria-labelledby={titleId}
			class="fixed z-90 shadow-lg"
			style:left="{popLeft}px"
			style:top="{popTop}px"
			style:width="{popWidth}px"
		>
			<PaperPanel scrollBody class="max-h-[calc(100dvh-1.5rem)]">
				<div class="p-3.5">
					{@render receiptBody()}
				</div>
			</PaperPanel>
		</div>
	{/if}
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

	.dn-sig__step:last-child {
		border-bottom: none;
		padding-bottom: 0;
	}

	.dn-sig__num {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		color: var(--dn-muted);
		padding-top: 0.0625rem;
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

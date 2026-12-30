/**
 * Native Web Audio BS2B (Bauer stereophonic-to-binaural) headphone crossfeed.
 *
 * Uses four `IIRFilterNode`s in a 2-channel crossfeed matrix (strict CSP safe,
 * zero AudioWorklet). Coefficients come from the exact pre-warped bilinear
 * transform so `H_hi(z) + H_lo(z) === 1` identically at all frequencies and
 * sample rates (exact unity mono gain with zero phase comb filtering).
 */
import type { ParamRamps } from './paramRamp';

export type Bs2bPreset = 'off' | 'default' | 'cmoy' | 'jmeier';

export interface Bs2bPresetSpec {
	readonly fcutHz: number;
	readonly feedDb: number;
}

export const BS2B_PRESETS: Record<Exclude<Bs2bPreset, 'off'>, Bs2bPresetSpec> = {
	default: { fcutHz: 700, feedDb: 4.5 },
	cmoy: { fcutHz: 700, feedDb: 6.0 },
	jmeier: { fcutHz: 650, feedDb: 9.5 }
};

export interface Bs2bCoeffs {
	/** Cross-channel low-pass feedforward `[b0, b1]`. */
	readonly ffLo: [number, number];
	/** Same-channel high-shelf feedforward `[b0, b1]`. */
	readonly ffHi: [number, number];
	/** Shared feedback `[1, a1]` where `a1 < 0` in Web Audio sign convention. */
	readonly fb: [number, number];
}

/**
 * Exact pre-warped bilinear BS2B filter coefficients for Web Audio `IIRFilterNode`.
 *
 * Web Audio's difference equation is `y[n] = b0*x[n] + b1*x[n-1] - a1*y[n-1]`,
 * so the stable real low-pass pole at `p = (1 - k) / (1 + k) > 0` requires
 * `fb[1] = a1 = -p = (k - 1) / (1 + k)` (strictly negative for `0 < fc < fs/4`).
 */
export function computeBs2bCoeffs(fcutHz: number, feedDb: number, sampleRate: number): Bs2bCoeffs {
	const safeRate = Math.max(8000, sampleRate);
	const safeFcut = Math.max(20, Math.min(fcutHz, safeRate * 0.45));
	const gLo = 1 / (1 + 10 ** (feedDb / 20));
	const gHiDc = 1 - gLo;
	const k = Math.tan((Math.PI * safeFcut) / safeRate);
	const inv = 1 / (1 + k);
	const a1 = (k - 1) * inv;
	return {
		ffLo: [gLo * k * inv, gLo * k * inv],
		ffHi: [(1 + gHiDc * k) * inv, (gHiDc * k - 1) * inv],
		fb: [1, a1]
	};
}

// Linear 30 ms dry/wet crossfade avoids the +3 dB bump of equal-power curves
// on phase-coherent signals.
const CROSSFADE_S = 0.03;
const REAP_DELAY_MS = 50;

interface WetSlot {
	readonly preset: Exclude<Bs2bPreset, 'off'>;
	readonly splitter: ChannelSplitterNode;
	readonly hiL: IIRFilterNode;
	readonly loL: IIRFilterNode;
	readonly hiR: IIRFilterNode;
	readonly loR: IIRFilterNode;
	readonly merger: ChannelMergerNode;
	readonly wetGain: GainNode;
}

interface RetiringSlot {
	readonly slot: WetSlot;
	readonly timer: ReturnType<typeof setTimeout>;
}

/**
 * Stereo BS2B crossfeed stage with click-free linear dry/wet & preset swapping,
 * idle wet-slot disconnection (0% CPU when off), and automatic mono bypass.
 */
export class Bs2bStage {
	readonly input: GainNode;
	readonly output: GainNode;
	readonly supported: boolean;

	private readonly context: AudioContext;
	private readonly ramps: ParamRamps;
	private readonly dryGain: GainNode;
	private activeSlot: WetSlot | null = null;
	private retiring = new Set<RetiringSlot>();
	private preset: Bs2bPreset = 'off';
	private monoBypass = false;

	constructor(context: AudioContext, ramps: ParamRamps) {
		this.context = context;
		this.ramps = ramps;
		this.supported =
			typeof context.createIIRFilter === 'function' &&
			typeof context.createChannelSplitter === 'function' &&
			typeof context.createChannelMerger === 'function';

		// Explicit stereo upmix guarantees 2 valid channels for ChannelSplitterNode(2).
		this.input = context.createGain();
		this.input.channelCount = 2;
		this.input.channelCountMode = 'explicit';
		this.input.channelInterpretation = 'speakers';

		this.dryGain = context.createGain();
		this.output = context.createGain();

		this.input.connect(this.dryGain);
		this.dryGain.connect(this.output);
		this.ramps.hold(this.dryGain.gain, 1);
	}

	get effectivePreset(): Bs2bPreset {
		return this.monoBypass || !this.supported ? 'off' : this.preset;
	}

	setPreset(preset: Bs2bPreset): void {
		this.preset = preset;
		this.sync();
	}

	setMonoBypass(isMono: boolean): void {
		if (this.monoBypass === isMono) return;
		this.monoBypass = isMono;
		this.sync();
	}

	private createWetSlot(preset: Exclude<Bs2bPreset, 'off'>): WetSlot {
		const spec = BS2B_PRESETS[preset];
		const { ffLo, ffHi, fb } = computeBs2bCoeffs(
			spec.fcutHz,
			spec.feedDb,
			this.context.sampleRate || 48000
		);
		const splitter = this.context.createChannelSplitter(2);
		const hiL = this.context.createIIRFilter(ffHi, fb);
		const loL = this.context.createIIRFilter(ffLo, fb);
		const hiR = this.context.createIIRFilter(ffHi, fb);
		const loR = this.context.createIIRFilter(ffLo, fb);
		const merger = this.context.createChannelMerger(2);
		const wetGain = this.context.createGain();

		this.input.connect(splitter);
		splitter.connect(hiL, 0);
		splitter.connect(loL, 0);
		splitter.connect(hiR, 1);
		splitter.connect(loR, 1);

		hiL.connect(merger, 0, 0);
		loR.connect(merger, 0, 0);
		hiR.connect(merger, 0, 1);
		loL.connect(merger, 0, 1);

		merger.connect(wetGain);
		wetGain.connect(this.output);
		this.ramps.hold(wetGain.gain, 0);

		return { preset, splitter, hiL, loL, hiR, loR, merger, wetGain };
	}

	private disconnectSlot(slot: WetSlot): void {
		try {
			this.input.disconnect(slot.splitter);
		} catch {
			// Already disconnected.
		}
		slot.splitter.disconnect();
		slot.hiL.disconnect();
		slot.loL.disconnect();
		slot.hiR.disconnect();
		slot.loR.disconnect();
		slot.merger.disconnect();
		slot.wetGain.disconnect();
		this.ramps.forget(slot.wetGain.gain);
	}

	private retireSlot(slot: WetSlot): void {
		if (!this.ramps.running) {
			this.disconnectSlot(slot);
			return;
		}
		this.ramps.ramp(slot.wetGain.gain, 0, CROSSFADE_S, 'linear');
		const entry: RetiringSlot = {
			slot,
			timer: setTimeout(() => {
				this.retiring.delete(entry);
				this.disconnectSlot(slot);
			}, REAP_DELAY_MS)
		};
		this.retiring.add(entry);
	}

	private sync(): void {
		if (!this.supported) return;
		const target = this.effectivePreset;

		if (target === 'off') {
			this.ramps.ramp(this.dryGain.gain, 1, CROSSFADE_S, 'linear');
			if (this.activeSlot) {
				const outgoing = this.activeSlot;
				this.activeSlot = null;
				this.retireSlot(outgoing);
			}
			return;
		}

		if (this.activeSlot?.preset === target) {
			this.ramps.ramp(this.dryGain.gain, 0, CROSSFADE_S, 'linear');
			this.ramps.ramp(this.activeSlot.wetGain.gain, 1, CROSSFADE_S, 'linear');
			return;
		}

		const incoming = this.createWetSlot(target);
		if (this.activeSlot) {
			this.retireSlot(this.activeSlot);
		}
		this.activeSlot = incoming;
		this.ramps.ramp(this.dryGain.gain, 0, CROSSFADE_S, 'linear');
		this.ramps.ramp(incoming.wetGain.gain, 1, CROSSFADE_S, 'linear');
	}

	destroy(): void {
		for (const entry of this.retiring) {
			clearTimeout(entry.timer);
			this.disconnectSlot(entry.slot);
		}
		this.retiring.clear();
		if (this.activeSlot) {
			this.disconnectSlot(this.activeSlot);
			this.activeSlot = null;
		}
		this.input.disconnect();
		this.dryGain.disconnect();
		this.output.disconnect();
		this.ramps.forget(this.dryGain.gain);
	}
}

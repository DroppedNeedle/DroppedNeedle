/**
 * Pre-graphic-EQ headphone AutoEQ + Harman Warmth/Air tilt stage.
 *
 * Uses a double-buffered `WetSlot` architecture (matching `bs2b.ts`):
 * - Swapping profiles or adjusting tilt builds the new filter bank on a fresh
 *   `WetSlot`, crossfades smoothly from the outgoing slot (or dry path) to the
 *   incoming slot over 25 ms linear, and disconnects the retired slot after
 *   50 ms - eliminating the +6..+9 dB dry-signal blast and biquad impulse click.
 * - Uses exact RBJ `IIRFilterNode` coefficients whenever a `lowshelf` or
 *   `highshelf` filter specifies custom `Q` (since Web Audio's
 *   `BiquadFilterNode` ignores `.Q` on shelf types), with safe `BiquadFilterNode`
 *   fallback if `createIIRFilter` is unavailable.
 * - Turning AutoEQ/tilt off ramps cleanly to dry and disconnects all wet slots
 *   so idle DSP consumes 0% CPU.
 */
import { computeRbjCoeffs } from '../dsp/dspMath';
import type { ParamRamps } from './paramRamp';

export type AutoEqFilterType = 'peaking' | 'lowshelf' | 'highshelf';

export interface AutoEqBand {
	readonly type: AutoEqFilterType;
	readonly frequency: number;
	readonly gain: number;
	readonly q: number;
}

export interface AutoEqConfig {
	readonly enabled: boolean;
	readonly preampDb: number;
	readonly filters: readonly AutoEqBand[];
	/** Optional Harman warmth low-shelf offset at 105 Hz (-6..+6 dB). */
	readonly warmthDb?: number;
	/** Optional Harman air high-shelf offset at 8 kHz (-6..+6 dB). */
	readonly airDb?: number;
}

export const AUTOEQ_BAND_COUNT = 10;

const CROSSFADE_S = 0.025;
const REAP_DELAY_MS = 50;
const WARMTH_FREQ_HZ = 105;
const AIR_FREQ_HZ = 8000;
const TILT_SHELF_Q = 0.71;

function clamp(v: number, min: number, max: number): number {
	return Math.max(min, Math.min(max, v));
}

function dbToLinear(db: number): number {
	return 10 ** (db / 20);
}

/** Expands AutoEQ + optional Warmth/Air tilt into the concrete active band list. */
export function resolveActiveBands(config: AutoEqConfig): AutoEqBand[] {
	const out: AutoEqBand[] = [];
	if (config.enabled && config.filters.length > 0) {
		for (const band of config.filters.slice(0, AUTOEQ_BAND_COUNT)) {
			if (Math.abs(band.gain) > 0.001) out.push(band);
		}
	}
	const warmth = clamp(config.warmthDb ?? 0, -6, 6);
	if (Math.abs(warmth) > 0.05) {
		out.push({ type: 'lowshelf', frequency: WARMTH_FREQ_HZ, gain: warmth, q: TILT_SHELF_Q });
	}
	const air = clamp(config.airDb ?? 0, -6, 6);
	if (Math.abs(air) > 0.05) {
		out.push({ type: 'highshelf', frequency: AIR_FREQ_HZ, gain: air, q: TILT_SHELF_Q });
	}
	return out;
}

function configKey(config: AutoEqConfig, bands: readonly AutoEqBand[]): string {
	const list = bands.map((b) => `${b.type}:${b.frequency}:${b.gain}:${b.q}`).join('|');
	return `${config.preampDb}|${list}`;
}

type FilterNode = BiquadFilterNode | IIRFilterNode;

interface WetSlot {
	readonly signature: string;
	readonly preamp: GainNode;
	readonly filters: FilterNode[];
	readonly wetGain: GainNode;
	readonly preampDb: number;
}

interface RetiringSlot {
	readonly slot: WetSlot;
	readonly timer: ReturnType<typeof setTimeout>;
}

export class AutoEqStage {
	readonly input: GainNode;
	readonly output: GainNode;

	private readonly context: AudioContext;
	private readonly ramps: ParamRamps;
	private readonly dryGain: GainNode;
	private activeSlot: WetSlot | null = null;
	private retiring = new Set<RetiringSlot>();

	constructor(context: AudioContext, ramps: ParamRamps) {
		this.context = context;
		this.ramps = ramps;

		this.input = context.createGain();
		this.dryGain = context.createGain();
		this.output = context.createGain();

		this.input.connect(this.dryGain);
		this.dryGain.connect(this.output);
		this.ramps.hold(this.dryGain.gain, 1);
	}

	private createFilterNode(band: AutoEqBand): FilterNode {
		const sampleRate = this.context.sampleRate || 48000;
		const maxFreq = Math.min(20000, sampleRate * 0.45);
		const frequency = clamp(band.frequency, 20, maxFreq);
		const gain = clamp(band.gain, -24, 24);
		const q = clamp(band.q, 0.1, 30);

		// Web Audio BiquadFilterNode ignores `.Q` on lowshelf/highshelf.
		// Use exact RBJ IIRFilterNode whenever a shelf specifies Q and IIR is supported.
		if (
			(band.type === 'lowshelf' || band.type === 'highshelf') &&
			typeof this.context.createIIRFilter === 'function'
		) {
			const { b, a } = computeRbjCoeffs(band.type, frequency, gain, q, sampleRate);
			return this.context.createIIRFilter(b, a);
		}

		const filter = this.context.createBiquadFilter();
		filter.type = band.type;
		filter.frequency.value = frequency;
		filter.Q.value = q;
		filter.gain.value = gain;
		return filter;
	}

	private createWetSlot(
		signature: string,
		preampDb: number,
		bands: readonly AutoEqBand[]
	): WetSlot {
		const preamp = this.context.createGain();
		const safePreampDb = clamp(preampDb, -24, 12);
		this.ramps.hold(preamp.gain, dbToLinear(safePreampDb));

		const filters = bands.map((b) => this.createFilterNode(b));
		const wetGain = this.context.createGain();
		this.ramps.hold(wetGain.gain, 0);

		this.input.connect(preamp);
		if (filters.length > 0) {
			preamp.connect(filters[0]);
			for (let i = 1; i < filters.length; i++) {
				filters[i - 1].connect(filters[i]);
			}
			filters[filters.length - 1].connect(wetGain);
		} else {
			preamp.connect(wetGain);
		}
		wetGain.connect(this.output);

		return { signature, preamp, filters, wetGain, preampDb: safePreampDb };
	}

	private disconnectSlot(slot: WetSlot): void {
		try {
			this.input.disconnect(slot.preamp);
		} catch {
			// Already disconnected.
		}
		slot.preamp.disconnect();
		for (const filter of slot.filters) {
			filter.disconnect();
		}
		slot.wetGain.disconnect();
		this.ramps.forget(slot.preamp.gain);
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

	apply(config: AutoEqConfig): void {
		const bands = resolveActiveBands(config);
		const effectivePreamp = Number.isFinite(config.preampDb) ? clamp(config.preampDb, -24, 12) : 0;
		const active = bands.length > 0 || Math.abs(effectivePreamp) > 0.01;

		if (!active) {
			this.ramps.ramp(this.dryGain.gain, 1, CROSSFADE_S, 'linear');
			if (this.activeSlot) {
				const outgoing = this.activeSlot;
				this.activeSlot = null;
				this.retireSlot(outgoing);
			}
			return;
		}

		const nextSig = configKey({ ...config, preampDb: effectivePreamp }, bands);

		if (this.activeSlot?.signature === nextSig) {
			this.ramps.ramp(this.dryGain.gain, 0, CROSSFADE_S, 'linear');
			this.ramps.ramp(this.activeSlot.wetGain.gain, 1, CROSSFADE_S, 'linear');
			return;
		}

		// Double-buffered click-free swap: build incoming slot, crossfade directly
		// from outgoing wet slot (never boosting dryGain to 1.0 mid-swap!).
		const incoming = this.createWetSlot(nextSig, effectivePreamp, bands);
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

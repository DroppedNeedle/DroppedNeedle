/**
 * Pre-graphic-EQ headphone AutoEQ stage: negative preamp + 10 parametric
 * `BiquadFilterNode`s in parallel with a dry bypass path.
 *
 * - Turning AutoEQ off ramps cleanly to dry (25 ms linear) and disconnects the
 *   wet chain after 50 ms so idle DSP consumes 0% CPU.
 * - Swapping headphone profiles while active ramps to dry (15 ms), mutates
 *   filter types/frequencies/Qs/gains while muted, and ramps back to wet
 *   (15 ms) with a generation guard so rapid switching never clicks.
 */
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
}

export const AUTOEQ_BAND_COUNT = 10;

const TOGGLE_RAMP_S = 0.025;
const SWAP_RAMP_S = 0.015;
const SWAP_MUTATE_DELAY_MS = 18;
const DISCONNECT_DELAY_MS = 50;

function clamp(v: number, min: number, max: number): number {
	return Math.max(min, Math.min(max, v));
}

function dbToLinear(db: number): number {
	return 10 ** (db / 20);
}

function configKey(config: AutoEqConfig): string {
	const bands = config.filters
		.slice(0, AUTOEQ_BAND_COUNT)
		.map((b) => `${b.type}:${b.frequency}:${b.gain}:${b.q}`)
		.join('|');
	return `${config.preampDb}|${bands}`;
}

export class AutoEqStage {
	readonly input: GainNode;
	readonly output: GainNode;

	private readonly context: AudioContext;
	private readonly ramps: ParamRamps;
	private readonly dryGain: GainNode;
	private readonly preamp: GainNode;
	private readonly filters: BiquadFilterNode[];
	private readonly wetGain: GainNode;
	private wetConnected = false;
	private activeSignature = '';
	private generation = 0;
	private pendingTimer: ReturnType<typeof setTimeout> | null = null;

	constructor(context: AudioContext, ramps: ParamRamps) {
		this.context = context;
		this.ramps = ramps;

		this.input = context.createGain();
		this.dryGain = context.createGain();
		this.output = context.createGain();
		this.preamp = context.createGain();
		this.wetGain = context.createGain();

		this.filters = Array.from({ length: AUTOEQ_BAND_COUNT }, () => {
			const filter = context.createBiquadFilter();
			filter.type = 'peaking';
			filter.frequency.value = 1000;
			filter.Q.value = 1;
			filter.gain.value = 0;
			return filter;
		});

		// Internal wet chain is permanently wired; only its entry/exit edges are
		// connected to input/output while active.
		this.preamp.connect(this.filters[0]);
		for (let i = 1; i < this.filters.length; i++) {
			this.filters[i - 1].connect(this.filters[i]);
		}
		this.filters[this.filters.length - 1].connect(this.wetGain);

		this.input.connect(this.dryGain);
		this.dryGain.connect(this.output);
		this.ramps.hold(this.dryGain.gain, 1);
		this.ramps.hold(this.wetGain.gain, 0);
	}

	private clearTimer(): void {
		if (this.pendingTimer !== null) {
			clearTimeout(this.pendingTimer);
			this.pendingTimer = null;
		}
	}

	private connectWet(): void {
		if (this.wetConnected) return;
		this.input.connect(this.preamp);
		this.wetGain.connect(this.output);
		this.wetConnected = true;
	}

	private disconnectWet(): void {
		if (!this.wetConnected) return;
		try {
			this.input.disconnect(this.preamp);
		} catch {
			// Already disconnected.
		}
		try {
			this.wetGain.disconnect(this.output);
		} catch {
			// Already disconnected.
		}
		this.wetConnected = false;
	}

	private writeParams(config: AutoEqConfig): void {
		const maxFreq = Math.min(20000, (this.context.sampleRate || 48000) * 0.45);
		const preampLinear = dbToLinear(clamp(config.preampDb, -24, 12));
		this.ramps.hold(this.preamp.gain, preampLinear);

		for (let i = 0; i < AUTOEQ_BAND_COUNT; i++) {
			const filter = this.filters[i];
			const band = config.filters[i];
			if (band) {
				filter.type = band.type;
				this.ramps.hold(filter.frequency, clamp(band.frequency, 20, maxFreq));
				this.ramps.hold(filter.Q, clamp(band.q, 0.1, 30));
				this.ramps.hold(filter.gain, clamp(band.gain, -24, 24));
			} else {
				filter.type = 'peaking';
				this.ramps.hold(filter.frequency, 1000);
				this.ramps.hold(filter.Q, 1);
				this.ramps.hold(filter.gain, 0);
			}
		}
		this.activeSignature = configKey(config);
	}

	apply(config: AutoEqConfig): void {
		this.clearTimer();
		const gen = ++this.generation;
		const active = config.enabled && config.filters.length > 0;

		if (!active) {
			this.ramps.ramp(this.dryGain.gain, 1, TOGGLE_RAMP_S, 'linear');
			this.ramps.ramp(this.wetGain.gain, 0, TOGGLE_RAMP_S, 'linear');
			if (!this.wetConnected) return;
			if (!this.ramps.running) {
				this.disconnectWet();
				return;
			}
			this.pendingTimer = setTimeout(() => {
				this.pendingTimer = null;
				if (gen === this.generation) this.disconnectWet();
			}, DISCONNECT_DELAY_MS);
			return;
		}

		const nextSig = configKey(config);

		if (!this.wetConnected) {
			this.writeParams(config);
			this.ramps.hold(this.wetGain.gain, 0);
			this.connectWet();
			this.ramps.ramp(this.dryGain.gain, 0, TOGGLE_RAMP_S, 'linear');
			this.ramps.ramp(this.wetGain.gain, 1, TOGGLE_RAMP_S, 'linear');
			return;
		}

		if (nextSig === this.activeSignature) {
			this.ramps.ramp(this.dryGain.gain, 0, TOGGLE_RAMP_S, 'linear');
			this.ramps.ramp(this.wetGain.gain, 1, TOGGLE_RAMP_S, 'linear');
			return;
		}

		// Click-free profile swap: mute wet -> mutate filter types/params -> restore wet.
		if (!this.ramps.running) {
			this.writeParams(config);
			this.ramps.hold(this.dryGain.gain, 0);
			this.ramps.hold(this.wetGain.gain, 1);
			return;
		}

		this.ramps.ramp(this.dryGain.gain, 1, SWAP_RAMP_S, 'linear');
		this.ramps.ramp(this.wetGain.gain, 0, SWAP_RAMP_S, 'linear');
		this.pendingTimer = setTimeout(() => {
			this.pendingTimer = null;
			if (gen !== this.generation) return;
			this.writeParams(config);
			this.ramps.ramp(this.dryGain.gain, 0, SWAP_RAMP_S, 'linear');
			this.ramps.ramp(this.wetGain.gain, 1, SWAP_RAMP_S, 'linear');
		}, SWAP_MUTATE_DELAY_MS);
	}

	destroy(): void {
		this.clearTimer();
		this.generation++;
		this.disconnectWet();
		this.input.disconnect();
		this.dryGain.disconnect();
		this.output.disconnect();
		this.preamp.disconnect();
		this.wetGain.disconnect();
		this.ramps.forget(this.dryGain.gain);
		this.ramps.forget(this.preamp.gain);
		this.ramps.forget(this.wetGain.gain);
		for (const filter of this.filters) {
			filter.disconnect();
			this.ramps.forget(filter.frequency);
			this.ramps.forget(filter.Q);
			this.ramps.forget(filter.gain);
		}
	}
}

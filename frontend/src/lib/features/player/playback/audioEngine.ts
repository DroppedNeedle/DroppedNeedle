import { EQ_FREQUENCIES, EQ_BAND_COUNT, EQ_MIN_GAIN, EQ_MAX_GAIN } from '../state/eqPresets';
import type { AutoEqConfig, AutoEqStage } from './autoEqStage';
import type { Bs2bPreset, Bs2bStage } from './bs2b';
import { ParamRamps, type FadeCurve } from './paramRamp';

export type { FadeCurve } from './paramRamp';
export type { AutoEqConfig } from './autoEqStage';
export type { Bs2bPreset } from './bs2b';

export type AutoEqStageCtor = new (context: AudioContext, ramps: ParamRamps) => AutoEqStage;
export type Bs2bStageCtor = new (context: AudioContext, ramps: ParamRamps) => Bs2bStage;

const DEFAULT_Q = 1.4;
// Small FFT keeps per-frame visualiser reads cheap; 128 yields 64 bins.
const ANALYSER_FFT_SIZE = 128;
// 256 samples (~5.3 ms at 48 kHz) gives crisp stereo RMS + peak meter reads.
const STEREO_FFT_SIZE = 256;
// Smooth graphic EQ transitions prevent audible clicks when dragging or toggling.
const EQ_RAMP_S = 0.02;
const FLOOR_DB = -120;

export interface StereoLevels {
	readonly leftRmsDb: number;
	readonly rightRmsDb: number;
	readonly leftPeak: number;
	readonly rightPeak: number;
}

export type AudioStateListener = (
	state: AudioContextState | null,
	sampleRate: number | null
) => void;

interface DeckNodes {
	source: MediaElementAudioSourceNode;
	/** The deck's loudness level; 1 until levelling sets it. */
	level: GainNode;
	/** Fades between tracks, scheduled on the context's clock. */
	fade: GainNode;
}

// Safari's DOM audio session, which TypeScript's DOM types do not have yet.
type AudioSessionNavigator = Navigator & { audioSession?: { type: string } };

/**
 * iOS keeps a context running with the screen locked only under a playback
 * session. Claimed when a song starts, not at load, since it stops other
 * apps' sound; safe to call again.
 */
export function claimPlaybackSession(): void {
	try {
		const session = (navigator as AudioSessionNavigator).audioSession;
		if (session) session.type = 'playback';
	} catch {
		// WebKit throws InvalidStateError once the page has gone; the song still plays.
	}
}

function measureChannel(buf: Float32Array<ArrayBuffer>): { rmsDb: number; peak: number } {
	let sumSq = 0;
	let peak = 0;
	for (let i = 0; i < buf.length; i++) {
		const s = buf[i];
		sumSq += s * s;
		const abs = s < 0 ? -s : s;
		if (abs > peak) peak = abs;
	}
	const rms = Math.sqrt(sumSq / buf.length);
	const rmsDb = rms > 1e-6 ? 20 * Math.log10(rms) : FLOOR_DB;
	return { rmsDb, peak };
}

/**
 * Both decks, each through its own level and fade gains, into one deck bus,
 * lazy-installed headphone AutoEQ, 10-band graphic equalizer, lazy-installed
 * native BS2B crossfeed, and master output (destination, spectrum analyser,
 * and lazy refcounted stereo meter tap).
 */
export class AudioEngine {
	private context: AudioContext | null = null;
	private readonly ramps = new ParamRamps(() => this.context);
	private decks: DeckNodes[] = [];
	private deckBus: GainNode | null = null;
	private autoEqOut: GainNode | null = null;
	private autoEq: AutoEqStage | null = null;
	private autoEqCtor: AutoEqStageCtor | null = null;
	private filters: BiquadFilterNode[] = [];
	private bs2bIn: GainNode | null = null;
	private bs2b: Bs2bStage | null = null;
	private bs2bCtor: Bs2bStageCtor | null = null;
	private masterOut: GainNode | null = null;
	private analyser: AnalyserNode | null = null;
	private freqData: Uint8Array<ArrayBuffer> | null = null;
	private stereoMeterRefs = 0;
	private stereoSplitter: ChannelSplitterNode | null = null;
	private analyserL: AnalyserNode | null = null;
	private analyserR: AnalyserNode | null = null;
	private stereoBufL: Float32Array<ArrayBuffer> | null = null;
	private stereoBufR: Float32Array<ArrayBuffer> | null = null;
	private connected: readonly HTMLAudioElement[] = [];
	private stateListeners = new Set<AudioStateListener>();
	private lastAutoEq: AutoEqConfig | null = null;
	private lastCrossfeed: Bs2bPreset = 'off';
	private lastMonoBypass = false;

	connect(elements: readonly HTMLAudioElement[]): void {
		if (
			elements.length === this.connected.length &&
			elements.every((el, i) => this.connected[i] === el)
		) {
			return;
		}
		if (this.connected.length > 0) this.destroyGraph();
		try {
			this.build(elements);
		} catch (error) {
			// A deck that would not connect leaves no half-built graph behind.
			this.destroyGraph();
			throw error;
		}
		this.connected = elements;
		this.emitState();
	}

	private build(elements: readonly HTMLAudioElement[]): void {
		const context = new AudioContext();
		this.context = context;

		const deckBus = context.createGain();
		const autoEqOut = context.createGain();
		const filters = EQ_FREQUENCIES.map((freq) => {
			const filter = context.createBiquadFilter();
			filter.type = 'peaking';
			filter.frequency.value = freq;
			filter.Q.value = DEFAULT_Q;
			filter.gain.value = 0;
			return filter;
		});
		const bs2bIn = context.createGain();
		const masterOut = context.createGain();

		this.deckBus = deckBus;
		this.autoEqOut = autoEqOut;
		this.filters = filters;
		this.bs2bIn = bs2bIn;
		this.masterOut = masterOut;

		for (const element of elements) {
			const source = context.createMediaElementSource(element);
			const level = context.createGain();
			const fade = context.createGain();
			this.ramps.hold(level.gain, 1);
			this.ramps.hold(fade.gain, 1);
			this.decks.push({ source, level, fade });
			source.connect(level);
			level.connect(fade);
			fade.connect(deckBus);
		}

		// Bypass wires sit in place until AutoEQ / BS2B stages are lazily installed.
		deckBus.connect(autoEqOut);
		autoEqOut.connect(filters[0]);
		for (let i = 1; i < filters.length; i++) {
			filters[i - 1].connect(filters[i]);
		}
		filters[filters.length - 1].connect(bs2bIn);
		bs2bIn.connect(masterOut);
		masterOut.connect(context.destination);

		// Analyser is a terminal sink (not connected onward), so it never alters the audio.
		if (typeof context.createAnalyser === 'function') {
			this.analyser = context.createAnalyser();
			this.analyser.fftSize = ANALYSER_FFT_SIZE;
			this.analyser.smoothingTimeConstant = 0.82;
			masterOut.connect(this.analyser);
		}

		if (this.autoEqCtor && this.lastAutoEq?.enabled && this.lastAutoEq.filters.length > 0) {
			this.installAutoEq(this.autoEqCtor);
			this.autoEq?.apply(this.lastAutoEq);
		}
		if (this.bs2bCtor && this.lastCrossfeed !== 'off' && !this.lastMonoBypass) {
			this.installBs2b(this.bs2bCtor);
			this.bs2b?.setPreset(this.lastCrossfeed);
		}
		if (this.stereoMeterRefs > 0) this.attachStereoMeter();

		// Away from running, no ramp can be heard to its end: snap all params to their targets.
		context.addEventListener('statechange', () => {
			if (this.context !== context) return;
			if (!this.running) this.ramps.snapAll();
			this.emitState();
		});
	}

	private installAutoEq(Ctor: AutoEqStageCtor): void {
		this.autoEqCtor = Ctor;
		if (this.autoEq || !this.context || !this.deckBus || !this.autoEqOut) return;
		const stage = new Ctor(this.context, this.ramps);
		// Stage starts dry=1, wet=0; connect it before dropping the bypass wire for click-free swap.
		this.deckBus.connect(stage.input);
		stage.output.connect(this.autoEqOut);
		try {
			this.deckBus.disconnect(this.autoEqOut);
		} catch {
			// Already disconnected.
		}
		this.autoEq = stage;
	}

	private installBs2b(Ctor: Bs2bStageCtor): void {
		this.bs2bCtor = Ctor;
		if (this.bs2b || !this.context || !this.bs2bIn || !this.masterOut) return;
		const stage = new Ctor(this.context, this.ramps);
		this.bs2bIn.connect(stage.input);
		stage.output.connect(this.masterOut);
		try {
			this.bs2bIn.disconnect(this.masterOut);
		} catch {
			// Already disconnected.
		}
		this.bs2b = stage;
		if (this.lastMonoBypass) stage.setMonoBypass(true);
	}

	private emitState(): void {
		const state = this.state;
		const rate = this.sampleRate;
		for (const listener of this.stateListeners) {
			listener(state, rate);
		}
	}

	private attachStereoMeter(): void {
		if (this.stereoSplitter || !this.context || !this.masterOut) return;
		if (
			typeof this.context.createChannelSplitter !== 'function' ||
			typeof this.context.createAnalyser !== 'function'
		) {
			return;
		}
		const splitter = this.context.createChannelSplitter(2);
		const left = this.context.createAnalyser();
		const right = this.context.createAnalyser();
		left.fftSize = STEREO_FFT_SIZE;
		right.fftSize = STEREO_FFT_SIZE;
		this.masterOut.connect(splitter);
		splitter.connect(left, 0);
		splitter.connect(right, 1);
		this.stereoSplitter = splitter;
		this.analyserL = left;
		this.analyserR = right;
		this.stereoBufL = new Float32Array(STEREO_FFT_SIZE);
		this.stereoBufR = new Float32Array(STEREO_FFT_SIZE);
	}

	private detachStereoMeter(): void {
		if (this.stereoSplitter && this.masterOut) {
			try {
				this.masterOut.disconnect(this.stereoSplitter);
			} catch {
				// Already disconnected.
			}
		}
		this.stereoSplitter?.disconnect();
		this.analyserL?.disconnect();
		this.analyserR?.disconnect();
		this.stereoSplitter = null;
		this.analyserL = null;
		this.analyserR = null;
		this.stereoBufL = null;
		this.stereoBufR = null;
	}

	/**
	 * Refcounted stereo meter tap. Connects `masterOut -> stereoSplitter(2) ->
	 * analyserL / analyserR` only while at least one consumer holds a lease.
	 */
	acquireStereoMeter(): () => void {
		this.stereoMeterRefs++;
		if (this.stereoMeterRefs === 1) this.attachStereoMeter();
		let released = false;
		return () => {
			if (released) return;
			released = true;
			this.stereoMeterRefs = Math.max(0, this.stereoMeterRefs - 1);
			if (this.stereoMeterRefs === 0) this.detachStereoMeter();
		};
	}

	/**
	 * Instantaneous stereo RMS (dBFS) and linear peak (0..1+) read from the
	 * preallocated time-domain buffers, or null while the stereo tap is inactive.
	 */
	getStereoLevels(): StereoLevels | null {
		if (!this.analyserL || !this.analyserR || !this.stereoBufL || !this.stereoBufR) return null;
		if (
			typeof this.analyserL.getFloatTimeDomainData !== 'function' ||
			typeof this.analyserR.getFloatTimeDomainData !== 'function'
		) {
			return null;
		}
		this.analyserL.getFloatTimeDomainData(this.stereoBufL);
		this.analyserR.getFloatTimeDomainData(this.stereoBufR);
		const left = measureChannel(this.stereoBufL);
		const right = measureChannel(this.stereoBufR);
		return {
			leftRmsDb: left.rmsDb,
			rightRmsDb: right.rmsDb,
			leftPeak: left.peak,
			rightPeak: right.peak
		};
	}

	/**
	 * Current frequency spectrum (0-255 per bin) for the visualiser, or null when
	 * no analyser is available. The buffer is owned and reused across frames.
	 */
	getFrequencyData(): Uint8Array | null {
		if (!this.analyser) return null;
		if (!this.freqData || this.freqData.length !== this.analyser.frequencyBinCount) {
			this.freqData = new Uint8Array(this.analyser.frequencyBinCount);
		}
		this.analyser.getByteFrequencyData(this.freqData);
		return this.freqData;
	}

	setAutoEq(config: AutoEqConfig, StageCtor?: AutoEqStageCtor): void {
		this.lastAutoEq = config;
		if (StageCtor) this.autoEqCtor = StageCtor;
		if (!this.autoEq && config.enabled && config.filters.length > 0) {
			if (this.autoEqCtor) {
				this.installAutoEq(this.autoEqCtor);
			} else {
				void import('./dspStages')
					.then(({ AutoEqStage }) => {
						this.installAutoEq(AutoEqStage);
						if (this.lastAutoEq) this.autoEq?.apply(this.lastAutoEq);
					})
					.catch((error: unknown) => {
						console.warn('Could not load AutoEQ stage', error);
					});
				return;
			}
		}
		this.autoEq?.apply(config);
	}

	setCrossfeed(preset: Bs2bPreset, StageCtor?: Bs2bStageCtor): void {
		this.lastCrossfeed = preset;
		if (StageCtor) this.bs2bCtor = StageCtor;
		if (!this.bs2b && preset !== 'off' && !this.lastMonoBypass) {
			if (this.bs2bCtor) {
				this.installBs2b(this.bs2bCtor);
			} else {
				void import('./dspStages')
					.then(({ Bs2bStage }) => {
						this.installBs2b(Bs2bStage);
						this.bs2b?.setPreset(this.lastCrossfeed);
					})
					.catch((error: unknown) => {
						console.warn('Could not load BS2B crossfeed stage', error);
					});
				return;
			}
		}
		this.bs2b?.setPreset(preset);
	}

	setMonoBypass(isMono: boolean): void {
		this.lastMonoBypass = isMono;
		if (!isMono && !this.bs2b && this.lastCrossfeed !== 'off') {
			this.setCrossfeed(this.lastCrossfeed);
			return;
		}
		this.bs2b?.setMonoBypass(isMono);
	}

	setBandGain(index: number, dB: number): void {
		const filter = this.filters[index];
		if (index < 0 || index >= EQ_BAND_COUNT || !filter) return;
		const clamped = Math.max(EQ_MIN_GAIN, Math.min(EQ_MAX_GAIN, dB));
		this.ramps.ramp(filter.gain, clamped, EQ_RAMP_S, 'linear');
	}

	setAllGains(gains: readonly number[]): void {
		for (let i = 0; i < EQ_BAND_COUNT; i++) {
			const filter = this.filters[i];
			if (filter) {
				const clamped = Math.max(EQ_MIN_GAIN, Math.min(EQ_MAX_GAIN, gains[i] ?? 0));
				this.ramps.ramp(filter.gain, clamped, EQ_RAMP_S, 'linear');
			}
		}
	}

	setEnabled(enabled: boolean, storedGains: readonly number[]): void {
		if (enabled) {
			this.setAllGains(storedGains);
		} else {
			for (const filter of this.filters) {
				this.ramps.ramp(filter.gain, 0, EQ_RAMP_S, 'linear');
			}
		}
	}

	getFrequencies(): readonly number[] {
		return EQ_FREQUENCIES;
	}

	isConnected(): boolean {
		return this.connected.length > 0;
	}

	/** Whether the context is playing, so a fade scheduled now is heard. */
	get running(): boolean {
		return this.context?.state === 'running';
	}

	get sampleRate(): number | null {
		return this.context?.sampleRate ?? null;
	}

	get state(): AudioContextState | null {
		return this.context?.state ?? null;
	}

	get supportsCrossfeed(): boolean {
		if (this.bs2b) return this.bs2b.supported;
		if (this.context) {
			return (
				typeof this.context.createIIRFilter === 'function' &&
				typeof this.context.createChannelSplitter === 'function' &&
				typeof this.context.createChannelMerger === 'function'
			);
		}
		return (
			typeof AudioContext !== 'undefined' &&
			typeof AudioContext.prototype?.createIIRFilter === 'function'
		);
	}

	onStateChange(cb: AudioStateListener): () => void {
		this.stateListeners.add(cb);
		return () => {
			this.stateListeners.delete(cb);
		};
	}

	/**
	 * Sets a deck's loudness level (a linear gain), at once or in a straight
	 * line over `rampSeconds`. It sits before the fade, so a fade never
	 * undoes it.
	 */
	setLevel(deck: number, gain: number, rampSeconds = 0): void {
		const nodes = this.decks[deck];
		if (!nodes || !this.context) return;
		this.ramps.ramp(nodes.level.gain, gain, rampSeconds, 'linear');
	}

	/** Holds a deck's fade gain at `value` from now on, dropping any fade under way. */
	holdFade(deck: number, value: number): void {
		this.fade(deck, value, 0, 'linear');
	}

	/**
	 * Fades a deck from where it is now to `to` over `seconds`.
	 */
	fade(deck: number, to: number, seconds: number, curve: FadeCurve): void {
		const nodes = this.decks[deck];
		if (!nodes || !this.context) return;
		this.ramps.ramp(nodes.fade.gain, to, seconds, curve);
	}

	async resume(): Promise<void> {
		// Safari reports `interrupted` after a call or another app took the sound.
		const state: string | undefined = this.context?.state;
		if (this.context && (state === 'suspended' || state === 'interrupted')) {
			await this.context.resume();
		}
	}

	private destroyGraph(): void {
		this.detachStereoMeter();
		this.autoEq?.destroy();
		this.bs2b?.destroy();
		for (const filter of this.filters) {
			filter.disconnect();
		}
		for (const nodes of this.decks) {
			nodes.source.disconnect();
			nodes.level.disconnect();
			nodes.fade.disconnect();
		}
		this.deckBus?.disconnect();
		this.autoEqOut?.disconnect();
		this.bs2bIn?.disconnect();
		this.masterOut?.disconnect();
		this.analyser?.disconnect();
		this.ramps.clear();
		if (this.context && this.context.state !== 'closed') {
			void this.context.close();
		}
		this.deckBus = null;
		this.autoEqOut = null;
		this.autoEq = null;
		this.filters = [];
		this.bs2bIn = null;
		this.bs2b = null;
		this.masterOut = null;
		this.decks = [];
		this.analyser = null;
		this.freqData = null;
		this.context = null;
		this.connected = [];
	}

	destroy(): void {
		this.destroyGraph();
		this.stereoMeterRefs = 0;
		this.emitState();
	}
}

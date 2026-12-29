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
// 1024 samples (~21.3 ms at 48 kHz) covers a full 60 fps frame with zero missed peaks
// and yields smooth stereo phase / Lissajous goniometer traces.
const STEREO_FFT_SIZE = 1024;
// Smooth graphic EQ and DSP bypass transitions prevent audible clicks.
const EQ_RAMP_S = 0.02;
const BYPASS_RAMP_S = 0.02;
const VOLUME_RAMP_S = 0.015;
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
type AudioContextWithLatency = AudioContext & { baseLatency?: number; outputLatency?: number };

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

/**
 * Converts a 0..100 UI volume slider to a smooth logarithmic/perceptual linear
 * gain (`0` -> silent, `100` -> unity 1.0, `50` -> ~0.25 / -12 dB).
 */
export function volumePercentToGain(level: number): number {
	const clamped = Math.max(0, Math.min(100, level));
	if (clamped <= 0) return 0;
	if (clamped >= 100) return 1;
	const norm = clamped / 100;
	return norm * norm;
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

function hasActiveAutoEq(config: AutoEqConfig | null): boolean {
	if (!config) return false;
	const hasProfile = config.enabled && config.filters.length > 0;
	const hasTilt = Math.abs(config.warmthDb ?? 0) > 0.05 || Math.abs(config.airDb ?? 0) > 0.05;
	const hasPreamp = Math.abs(config.preampDb) > 0.01;
	return hasProfile || hasTilt || hasPreamp;
}

/**
 * Both decks, each through its own level and fade gains, into one deck bus,
 * click-free DSP bypass split (`dspDry` vs `dspWet` -> lazy-installed headphone
 * AutoEQ/tilt -> 10-band graphic EQ -> lazy-installed BS2B crossfeed), into
 * `masterOut` (pre-volume spectrum analyser and lazy refcounted stereo meter
 * tap), and finally a post-meter logarithmic `volumeGain` -> destination.
 */
export class AudioEngine {
	private context: AudioContext | null = null;
	private readonly ramps = new ParamRamps(() => this.context);
	private decks: DeckNodes[] = [];
	private deckBus: GainNode | null = null;
	private dspWetIn: GainNode | null = null;
	private dspDryBypass: GainNode | null = null;
	private autoEqOut: GainNode | null = null;
	private autoEq: AutoEqStage | null = null;
	private autoEqCtor: AutoEqStageCtor | null = null;
	private filters: BiquadFilterNode[] = [];
	private bs2bIn: GainNode | null = null;
	private bs2b: Bs2bStage | null = null;
	private bs2bCtor: Bs2bStageCtor | null = null;
	private masterOut: GainNode | null = null;
	private volumeGain: GainNode | null = null;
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
	private lastMasterVolume = 100;
	private dspBypassed = false;
	private eqActive = false;
	private graphGen = 0;
	private autoEqLoadGen = 0;
	private bs2bLoadGen = 0;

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
		this.graphGen++;
		const context = new AudioContext();
		this.context = context;

		const deckBus = context.createGain();
		const dspWetIn = context.createGain();
		const dspDryBypass = context.createGain();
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
		const volumeGain = context.createGain();

		this.deckBus = deckBus;
		this.dspWetIn = dspWetIn;
		this.dspDryBypass = dspDryBypass;
		this.autoEqOut = autoEqOut;
		this.filters = filters;
		this.bs2bIn = bs2bIn;
		this.masterOut = masterOut;
		this.volumeGain = volumeGain;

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

		// DSP wet path and click-free A/B dry bypass path merge into pre-volume masterOut.
		this.ramps.hold(dspWetIn.gain, this.dspBypassed ? 0 : 1);
		this.ramps.hold(dspDryBypass.gain, this.dspBypassed ? 1 : 0);
		deckBus.connect(dspDryBypass);
		dspDryBypass.connect(masterOut);

		deckBus.connect(dspWetIn);
		dspWetIn.connect(autoEqOut);
		autoEqOut.connect(filters[0]);
		for (let i = 1; i < filters.length; i++) {
			filters[i - 1].connect(filters[i]);
		}
		filters[filters.length - 1].connect(bs2bIn);
		bs2bIn.connect(masterOut);

		// Post-meter logarithmic master volume stage keeps VU/phase metering volume-independent.
		this.ramps.hold(volumeGain.gain, volumePercentToGain(this.lastMasterVolume));
		masterOut.connect(volumeGain);
		volumeGain.connect(context.destination);

		// Analyser taps pre-volume masterOut as a terminal sink (never alters audio).
		if (typeof context.createAnalyser === 'function') {
			this.analyser = context.createAnalyser();
			this.analyser.fftSize = ANALYSER_FFT_SIZE;
			this.analyser.smoothingTimeConstant = 0.82;
			masterOut.connect(this.analyser);
		}

		if (this.autoEqCtor && hasActiveAutoEq(this.lastAutoEq)) {
			this.installAutoEq(this.autoEqCtor);
			if (this.lastAutoEq) this.autoEq?.apply(this.lastAutoEq);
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
		if (this.autoEq || !this.context || !this.dspWetIn || !this.autoEqOut) return;
		const stage = new Ctor(this.context, this.ramps);
		// Stage starts dry=1, wet=0; connect it before dropping the bypass wire for click-free swap.
		this.dspWetIn.connect(stage.input);
		stage.output.connect(this.autoEqOut);
		try {
			this.dspWetIn.disconnect(this.autoEqOut);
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

	/** Reused preallocated stereo time-domain buffers, or null while inactive. */
	getStereoBuffers(): { left: Float32Array<ArrayBuffer>; right: Float32Array<ArrayBuffer> } | null {
		if (
			!this.analyserL ||
			!this.analyserR ||
			!this.stereoBufL ||
			!this.stereoBufR ||
			typeof this.analyserL.getFloatTimeDomainData !== 'function'
		) {
			return null;
		}
		this.analyserL.getFloatTimeDomainData(this.stereoBufL);
		this.analyserR.getFloatTimeDomainData(this.stereoBufR);
		return { left: this.stereoBufL, right: this.stereoBufR };
	}

	/**
	 * Instantaneous stereo RMS (dBFS) and linear peak (0..1+) read from the
	 * preallocated 1024-sample time-domain buffers, or null while inactive.
	 */
	getStereoLevels(): StereoLevels | null {
		const bufs = this.getStereoBuffers();
		if (!bufs) return null;
		const left = measureChannel(bufs.left);
		const right = measureChannel(bufs.right);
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

	/** Post-meter logarithmic master volume (0..100). */
	setMasterVolume(level: number): void {
		const clamped = Math.max(0, Math.min(100, level));
		this.lastMasterVolume = clamped;
		if (!this.volumeGain) return;
		this.ramps.ramp(this.volumeGain.gain, volumePercentToGain(clamped), VOLUME_RAMP_S, 'linear');
	}

	get masterVolume(): number {
		return this.lastMasterVolume;
	}

	/** Instant click-free dry/wet A/B bypass across the entire Web Audio DSP chain. */
	setDspBypass(bypassed: boolean): void {
		this.dspBypassed = bypassed;
		if (!this.dspWetIn || !this.dspDryBypass) return;
		this.ramps.ramp(this.dspWetIn.gain, bypassed ? 0 : 1, BYPASS_RAMP_S, 'linear');
		this.ramps.ramp(this.dspDryBypass.gain, bypassed ? 1 : 0, BYPASS_RAMP_S, 'linear');
	}

	get isDspBypassed(): boolean {
		return this.dspBypassed;
	}

	setAutoEq(config: AutoEqConfig, StageCtor?: AutoEqStageCtor): void {
		this.lastAutoEq = config;
		const loadGen = ++this.autoEqLoadGen;
		const currentGraph = this.graphGen;
		if (StageCtor) this.autoEqCtor = StageCtor;
		if (!this.autoEq && hasActiveAutoEq(config)) {
			if (this.autoEqCtor) {
				this.installAutoEq(this.autoEqCtor);
			} else {
				void import('./dspStages')
					.then(({ AutoEqStage }) => {
						// Guard against late-resolving import after DSP turned off or graph rebuilt.
						if (loadGen !== this.autoEqLoadGen || currentGraph !== this.graphGen) return;
						if (!hasActiveAutoEq(this.lastAutoEq)) return;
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
		const loadGen = ++this.bs2bLoadGen;
		const currentGraph = this.graphGen;
		if (StageCtor) this.bs2bCtor = StageCtor;
		if (!this.bs2b && preset !== 'off' && !this.lastMonoBypass) {
			if (this.bs2bCtor) {
				this.installBs2b(this.bs2bCtor);
			} else {
				void import('./dspStages')
					.then(({ Bs2bStage }) => {
						// Guard against late-resolving import after crossfeed turned off or track went mono.
						if (loadGen !== this.bs2bLoadGen || currentGraph !== this.graphGen) return;
						if (this.lastCrossfeed === 'off' || this.lastMonoBypass) return;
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
		// Invalidate any in-flight BS2B lazy import when switching to mono.
		if (isMono) this.bs2bLoadGen++;
		if (!isMono && !this.bs2b && this.lastCrossfeed !== 'off') {
			this.setCrossfeed(this.lastCrossfeed);
			return;
		}
		this.bs2b?.setMonoBypass(isMono);
	}

	setBandGain(index: number, dB: number): void {
		const filter = this.filters[index];
		if (index < 0 || index >= EQ_BAND_COUNT || !filter) return;
		this.eqActive = true;
		const clamped = Math.max(EQ_MIN_GAIN, Math.min(EQ_MAX_GAIN, dB));
		this.ramps.ramp(filter.gain, clamped, EQ_RAMP_S, 'linear');
	}

	setAllGains(gains: readonly number[]): void {
		this.eqActive = true;
		for (let i = 0; i < EQ_BAND_COUNT; i++) {
			const filter = this.filters[i];
			if (filter) {
				const clamped = Math.max(EQ_MIN_GAIN, Math.min(EQ_MAX_GAIN, gains[i] ?? 0));
				this.ramps.ramp(filter.gain, clamped, EQ_RAMP_S, 'linear');
			}
		}
	}

	setEnabled(enabled: boolean, storedGains: readonly number[]): void {
		this.eqActive = enabled;
		if (enabled) {
			this.setAllGains(storedGains);
		} else {
			for (const filter of this.filters) {
				this.ramps.ramp(filter.gain, 0, EQ_RAMP_S, 'linear');
			}
		}
	}

	/** DAC + AudioContext pipeline latency in seconds for lyrics sync compensation. */
	getOutputLatencySeconds(): number {
		const ctx = this.context as AudioContextWithLatency | null;
		if (!ctx) return 0;
		const sum = (ctx.baseLatency ?? 0) + (ctx.outputLatency ?? 0);
		return Number.isFinite(sum) ? Math.max(0, Math.min(1.5, sum)) : 0;
	}

	getFrequencies(): readonly number[] {
		return EQ_FREQUENCIES;
	}

	isConnected(): boolean {
		return this.connected.length > 0;
	}

	/** True when any DSP stage or bypass state has been touched on the live graph. */
	hasActiveDsp(): boolean {
		return this.eqActive || this.autoEq !== null || this.bs2b !== null || this.dspBypassed;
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
		this.graphGen++;
		this.autoEqLoadGen++;
		this.bs2bLoadGen++;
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
		this.dspWetIn?.disconnect();
		this.dspDryBypass?.disconnect();
		this.autoEqOut?.disconnect();
		this.bs2bIn?.disconnect();
		this.masterOut?.disconnect();
		this.volumeGain?.disconnect();
		this.analyser?.disconnect();
		this.ramps.clear();
		if (this.context && this.context.state !== 'closed') {
			void this.context.close();
		}
		this.deckBus = null;
		this.dspWetIn = null;
		this.dspDryBypass = null;
		this.autoEqOut = null;
		this.autoEq = null;
		this.filters = [];
		this.bs2bIn = null;
		this.bs2b = null;
		this.masterOut = null;
		this.volumeGain = null;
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

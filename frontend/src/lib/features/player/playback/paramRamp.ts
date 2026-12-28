/**
 * Firefox-safe analytical AudioParam ramp tracker.
 *
 * Firefox lacks `AudioParam.cancelAndHoldAtTime`, so any in-flight ramp is
 * cancelled and restarted from its analytically evaluated position at
 * `context.currentTime`. While the `AudioContext` is not `running`, ramps snap
 * immediately to their target so paused/suspended transitions never leave
 * pending automations behind.
 */

// Straight lines a power-curve fade is approximated with.
const CURVE_STEPS = 16;

/**
 * How a ramp moves: `linear` keeps the sum of two gains constant (for a join
 * inside one waveform or dry/wet crossfade); `power` keeps the sum of their
 * squares constant (for a crossfade between two uncorrelated songs).
 */
export type FadeCurve = 'linear' | 'power';

export interface RampPlan {
	from: number;
	to: number;
	start: number;
	seconds: number;
	curve: FadeCurve;
}

function shape(plan: RampPlan, x: number): number {
	if (plan.curve === 'linear') return x;
	return plan.to > plan.from ? Math.sin((x * Math.PI) / 2) : 1 - Math.cos((x * Math.PI) / 2);
}

/** Analytical value of `plan` at `time` (in AudioContext seconds). */
export function valueAt(plan: RampPlan, time: number): number {
	if (plan.seconds <= 0 || time >= plan.start + plan.seconds) return plan.to;
	if (time <= plan.start) return plan.from;
	const x = (time - plan.start) / plan.seconds;
	return plan.from + (plan.to - plan.from) * shape(plan, x);
}

/**
 * Tracks scheduled ramps across AudioParams on one AudioContext so mid-ramp
 * retargeting and suspend/resume snaps stay click-free in all browsers.
 */
export class ParamRamps {
	private plans = new Map<AudioParam, RampPlan>();
	private readonly getContext: () => AudioContext | null;

	constructor(getContext: () => AudioContext | null) {
		this.getContext = getContext;
	}

	get running(): boolean {
		return this.getContext()?.state === 'running';
	}

	/** Current analytical value of `param` at `context.currentTime`. */
	valueOf(param: AudioParam): number {
		const ctx = this.getContext();
		const plan = this.plans.get(param);
		if (!plan || !ctx) return param.value;
		return valueAt(plan, ctx.currentTime);
	}

	/** Immediately sets `param` to `value`, dropping any scheduled ramp. */
	hold(param: AudioParam, value: number): void {
		this.ramp(param, value, 0, 'linear');
	}

	/**
	 * Moves `param` from its current analytical position to `to` over `seconds`
	 * using `curve`. Snaps immediately when `seconds <= 0` or when the context
	 * is not `running`.
	 */
	ramp(param: AudioParam, to: number, seconds: number, curve: FadeCurve = 'linear'): void {
		const ctx = this.getContext();
		if (!ctx) {
			param.value = to;
			this.plans.delete(param);
			return;
		}
		const now = ctx.currentTime;
		const dur = this.running ? Math.max(0, seconds) : 0;
		const existing = this.plans.get(param);
		const from = existing ? valueAt(existing, now) : param.value;
		const plan: RampPlan = { from, to, start: now, seconds: dur, curve };
		this.plans.set(param, plan);

		if (typeof param.cancelScheduledValues !== 'function') {
			param.value = to;
			return;
		}

		param.cancelScheduledValues(0);
		if (dur <= 0) {
			param.setValueAtTime(to, now);
			param.value = to;
			return;
		}

		param.setValueAtTime(from, now);
		const steps = curve === 'linear' ? 1 : CURVE_STEPS;
		for (let i = 1; i <= steps; i++) {
			const time = now + (dur * i) / steps;
			param.linearRampToValueAtTime(valueAt(plan, time), time);
		}
	}

	/** Snaps every tracked param to its target (called when the context stops running). */
	snapAll(): void {
		for (const [param, plan] of this.plans) {
			this.hold(param, plan.to);
		}
	}

	/** Drops tracking for a node being disconnected or destroyed. */
	forget(param: AudioParam): void {
		this.plans.delete(param);
	}

	clear(): void {
		this.plans.clear();
	}
}

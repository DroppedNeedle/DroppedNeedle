/**
 * The server's clock, for times the server gives. A person's own clock can be
 * minutes off. Each answer to a request of ours that names its time is one
 * reading, right to within half its trip, so of the last few the quickest
 * trip is trusted.
 */
const KEPT = 8;
/** Two readings may differ by this much more than their trips allow, ms: clocks drift, and count whole ms. */
const DRIFT_MS = 20;

let readings: { trip: number; ahead: number }[] = [];

/** An answer to a request sent at `sentAt` (`Date.now()`) says it was made at `serverMs`. */
export function heardServerTime(serverMs: number, sentAt: number): void {
	const now = Date.now();
	const trip = Math.max(0, now - sentAt);
	const ahead = serverMs + trip / 2 - now;
	// One that can't be true beside this one was read before this device's clock was set.
	const still = readings.filter(
		(one) => Math.abs(one.ahead - ahead) <= (one.trip + trip) / 2 + DRIFT_MS
	);
	readings = [...still, { trip, ahead }].slice(-KEPT);
}

/** What the server's clock said when this device's said `at` (`Date.now()`); null until it named a time. */
export function serverTimeAt(at: number): number | null {
	if (readings.length === 0) return null;
	const best = readings.reduce((a, b) => (b.trip < a.trip ? b : a));
	return Math.round(at + best.ahead);
}

/** The server's time now, unix ms; this device's until the server named its own. */
export const serverNow = (): number => serverTimeAt(Date.now()) ?? Date.now();

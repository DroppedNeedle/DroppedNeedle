/**
 * The server's clock, for times the server gives. A person's own clock can be
 * minutes off. Each answer to a request of ours that names its time is one
 * reading, right to within half its trip, so of the last few the quickest
 * trip is trusted.
 */
const KEPT = 8;

let readings: { trip: number; ahead: number }[] = [];

/** An answer to a request sent at `sentAt` (`Date.now()`) says it was made at `serverMs`. */
export function heardServerTime(serverMs: number, sentAt: number): void {
	const now = Date.now();
	const trip = Math.max(0, now - sentAt);
	readings = [...readings, { trip, ahead: serverMs + trip / 2 - now }].slice(-KEPT);
}

/** The server's time now, unix ms; this device's until the server named its own. */
export function serverNow(): number {
	if (readings.length === 0) return Date.now();
	const best = readings.reduce((a, b) => (b.trip < a.trip ? b : a));
	return Date.now() + best.ahead;
}

import { api } from '$lib/api/client';

export const COVER_VISUAL_SETTLE_MS = 6500;

// Quick polls for a cover being fetched, then slower ones for a cover
// archive that is down for a while (it answered 500 for minutes on
// 2026-10-31): about ten minutes in all while the cover is on screen, so a
// short outage does not leave the placeholder until the page is reloaded.
const RETRY_DELAYS_MS = [
	1500, 3000, 5000, 8000, 12000, 20000, 30000, 60000, 120000, 300000
] as const;
const REQUEST_TIMEOUT_MS = 10_000;

export type CoverWarmUpdate =
	{ status: 'warming' } | { status: 'ready'; url: string } | { status: 'failed' };

type Listener = (update: CoverWarmUpdate) => void;

interface WarmEntry {
	url: string;
	listeners: Set<Listener>;
	retryIndex: number;
	state: CoverWarmUpdate;
	timer: ReturnType<typeof setTimeout> | null;
	controller: AbortController | null;
}

const entries = new Map<string, WarmEntry>();

function notify(entry: WarmEntry, update: CoverWarmUpdate) {
	entry.state = update;
	for (const listener of entry.listeners) listener(update);
}

function dispose(key: string, entry: WarmEntry) {
	if (entry.timer) clearTimeout(entry.timer);
	entry.controller?.abort();
	if (entry.state.status === 'ready') URL.revokeObjectURL(entry.state.url);
	entries.delete(key);
}

function schedule(key: string, entry: WarmEntry) {
	if (entry.retryIndex >= RETRY_DELAYS_MS.length) {
		notify(entry, { status: 'failed' });
		return;
	}

	const delay = RETRY_DELAYS_MS[entry.retryIndex];
	entry.timer = setTimeout(() => void poll(key, entry), delay);
}

async function poll(key: string, entry: WarmEntry) {
	entry.timer = null;
	if (entries.get(key) !== entry || entry.listeners.size === 0) return;

	entry.retryIndex += 1;
	entry.controller = new AbortController();

	try {
		const response = await api.raw(entry.url, {
			cache: 'no-store',
			signal: entry.controller.signal,
			timeoutMs: REQUEST_TIMEOUT_MS
		});

		if (response.status === 202) {
			schedule(key, entry);
			return;
		}

		// 204 is the server's word that there is no art.
		if (response.ok && response.status !== 204) {
			const objectUrl = URL.createObjectURL(await response.blob());
			notify(entry, { status: 'ready', url: objectUrl });
			return;
		}

		if (response.status >= 500 && entry.retryIndex < RETRY_DELAYS_MS.length) {
			schedule(key, entry);
			return;
		}

		notify(entry, { status: 'failed' });
	} catch {
		if (entries.get(key) !== entry || entry.controller.signal.aborted) return;
		if (entry.retryIndex < RETRY_DELAYS_MS.length) schedule(key, entry);
		else notify(entry, { status: 'failed' });
	} finally {
		entry.controller = null;
	}
}

// The browser keeps 250 resource timing entries by default and then drops new
// ones; the app's own scripts and a long grid pass that, which would turn the
// status check below off. Raised once, when this module loads.
const RESOURCE_TIMING_ENTRIES = 1000;
if (typeof performance !== 'undefined') {
	performance.setResourceTimingBufferSize?.(RESOURCE_TIMING_ENTRIES);
}

/**
 * True when the browser saw `url` answer that there is no art (204) or refuse
 * it (a 4xx, such as a proxy's block page), so polling would only ask again.
 * Safari does not put the status in its resource timing entries: this reports
 * false there, and the first poll finds out.
 */
export function coverAnswerSettled(url: string): boolean {
	if (typeof performance === 'undefined' || !url) return false;
	const entries = performance.getEntriesByName(url, 'resource');
	const last = entries[entries.length - 1];
	if (!last || !('responseStatus' in last)) return false;
	const status = Number(last.responseStatus);
	return status === 204 || (status >= 400 && status < 500 && status !== 429);
}

export function watchWarmingCover(url: string, listener: Listener): () => void {
	let entry = entries.get(url);
	if (!entry) {
		entry = {
			url,
			listeners: new Set(),
			retryIndex: 0,
			state: { status: 'warming' },
			timer: null,
			controller: null
		};
		entries.set(url, entry);
		schedule(url, entry);
	}

	entry.listeners.add(listener);
	listener(entry.state);

	return () => {
		entry.listeners.delete(listener);
		if (entry.listeners.size === 0) dispose(url, entry);
	};
}

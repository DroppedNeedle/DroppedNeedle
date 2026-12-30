import {
	fetchNowPlayingSnapshot,
	type NowPlayingEntry
} from '$lib/features/player/playback/playbackGateway';
import { serverEvents, type EventDispatcher } from '$lib/queries/events/dispatcher';
import type { MuxUnsubscribe } from '$lib/queries/events/MuxEventStream';

// Client view over one presence row: the v3 entry plus client-only fields.
// audio_codec/bitrate are v2-only and stay absent on v3 rows (the quality
// badge hides itself when they are missing).
export interface NowPlayingSession {
	id: string;
	user_name: string;
	track_name: string;
	artist_name: string;
	album_name: string;
	cover_url: string;
	device_name: string;
	is_paused: boolean;
	source?: string;
	progress_ms?: number | null;
	duration_ms?: number | null;
	redacted?: boolean;
	audio_codec?: string;
	bitrate?: number;
	_isLocal?: boolean;
}

function nowPlayingEntryToSession(entry: NowPlayingEntry): NowPlayingSession {
	return {
		id: entry.id,
		user_name: entry.user_name,
		track_name: entry.track_name,
		artist_name: entry.artist_name,
		album_name: entry.album_name ?? '',
		cover_url: entry.cover_url,
		device_name: entry.device_name,
		is_paused: entry.is_paused,
		source: entry.source,
		progress_ms: entry.progress_ms,
		duration_ms: entry.duration_ms,
		redacted: entry.redacted
	};
}

// Server-driven presence: hydrate once over HTTP, then receive privacy-projected
// snapshots live over SSE (the `now-playing` channel). The 1s tick only smooths
// the progress bar between snapshots while an unpaused session exists - it never
// invents sessions.
const TICK_MS = 1_000;
const FROZEN_BASIS_MS = 15_000;
const MAX_INTERPOLATION_ADVANCE_MS = 12_000;

type InterpolationBasis = { serverProgress: number; updatedAt: number };

export function createNowPlayingStore(
	events: EventDispatcher = serverEvents,
	loadSnapshot: () => Promise<{ sessions?: NowPlayingEntry[] }> = fetchNowPlayingSnapshot
) {
	let sessions = $state.raw<NowPlayingSession[]>([]);
	let unsubSnapshot: MuxUnsubscribe | null = null;
	let unsubDisplayName: MuxUnsubscribe | null = null;
	let tickTimer: ReturnType<typeof setInterval> | undefined;
	let running = false;
	let snapshots = 0;

	const interpBasis = new Map<string, InterpolationBasis>(); // eslint-disable-line svelte/prefer-svelte-reactivity -- non-reactive internal interpolation table

	const activeSessions = $derived(sessions.filter((s) => !s.is_paused));
	const primarySession = $derived(activeSessions[0] ?? sessions[0] ?? null);

	function hasActiveSession(): boolean {
		return sessions.some((s) => !s.is_paused);
	}

	function syncTickTimer(): void {
		if (!running || (typeof document !== 'undefined' && document.hidden) || !hasActiveSession()) {
			stopTickTimer();
		} else {
			startTickTimer();
		}
	}

	function applySnapshot(incoming: NowPlayingSession[]): void {
		const now = Date.now();
		const newIds = new Set<string>(); // eslint-disable-line svelte/prefer-svelte-reactivity -- transient snapshot id set
		for (const s of incoming) {
			newIds.add(s.id);
			if (s.progress_ms == null) continue;
			const prev = interpBasis.get(s.id);
			// refresh the basis on every live (non-paused) snapshot, not only when the
			// position advanced - so a momentarily-unchanged position on a playing track
			// doesn't stop the bar
			if (!prev || prev.serverProgress !== s.progress_ms || !s.is_paused) {
				interpBasis.set(s.id, { serverProgress: s.progress_ms, updatedAt: now });
			}
		}
		for (const key of interpBasis.keys()) {
			if (!newIds.has(key)) interpBasis.delete(key);
		}
		if (incoming.length === 0 && sessions.length === 0) {
			syncTickTimer();
			return;
		}
		sessions = incoming;
		syncTickTimer();
	}

	function tick(): void {
		if (typeof document !== 'undefined' && document.hidden) return;
		if (!hasActiveSession()) {
			stopTickTimer();
			return;
		}
		const now = Date.now();
		let changed = false;
		const nextSessions = sessions.map((s) => {
			if (s.is_paused || !s.duration_ms || s.progress_ms == null) return s;
			const basis = interpBasis.get(s.id);
			if (!basis) {
				const next = Math.min(s.progress_ms + TICK_MS, s.duration_ms);
				if (next === s.progress_ms) return s;
				changed = true;
				return { ...s, progress_ms: next };
			}
			const basisAge = now - basis.updatedAt;
			if (basisAge > FROZEN_BASIS_MS) return s;
			const elapsed = Math.min(basisAge, MAX_INTERPOLATION_ADVANCE_MS);
			const interpolated = Math.min(basis.serverProgress + elapsed, s.duration_ms);
			if (interpolated === s.progress_ms) return s;
			changed = true;
			return { ...s, progress_ms: interpolated };
		});
		if (changed) sessions = nextSessions;
	}

	// same entry shape as GET /now-playing: optional fields may be absent
	function onSnapshot(data: { sessions?: NowPlayingEntry[] }): void {
		snapshots += 1;
		applySnapshot((data.sessions ?? []).map(nowPlayingEntryToSession));
	}

	function onDisplayNameChanged(data: { user_id: string; display_name: string }): void {
		const prefix = `${data.user_id}:`;
		let changed = false;
		const next = sessions.map((session) => {
			if (!session.id.startsWith(prefix) || session.user_name === data.display_name) {
				return session;
			}
			changed = true;
			return { ...session, user_name: data.display_name };
		});
		if (changed) sessions = next;
	}

	async function hydrate(): Promise<void> {
		const asked = snapshots;
		try {
			const data = await loadSnapshot();
			if (snapshots !== asked) return; // the stream has said something newer
			applySnapshot((data.sessions ?? []).map(nowPlayingEntryToSession));
		} catch {
			// the SSE snapshot replayed on connect will populate us shortly
		}
	}

	function startTickTimer(): void {
		if (tickTimer !== undefined) return;
		if (typeof document !== 'undefined' && document.hidden) return;
		tickTimer = setInterval(tick, TICK_MS);
	}

	function stopTickTimer(): void {
		if (tickTimer !== undefined) {
			clearInterval(tickTimer);
			tickTimer = undefined;
		}
	}

	function handleVisibilityChange(): void {
		if (!running) return;
		if (document.hidden) {
			stopTickTimer();
		} else {
			tick();
			syncTickTimer();
		}
	}

	function start(): void {
		if (running) return;
		running = true;
		void hydrate();
		unsubSnapshot = events.on('snapshot', onSnapshot);
		unsubDisplayName = events.on('profile.display_name_changed', onDisplayNameChanged);
		syncTickTimer();
		if (typeof document !== 'undefined') {
			document.addEventListener('visibilitychange', handleVisibilityChange);
		}
	}

	function stop(): void {
		running = false;
		unsubSnapshot?.();
		unsubSnapshot = null;
		unsubDisplayName?.();
		unsubDisplayName = null;
		stopTickTimer();
		if (typeof document !== 'undefined') {
			document.removeEventListener('visibilitychange', handleVisibilityChange);
		}
		if (sessions.length > 0) sessions = [];
		interpBasis.clear();
	}

	function isSourcePlaying(src: string): boolean {
		return sessions.some((s) => s.source === src && !s.is_paused);
	}

	function sourceHasSessions(src: string): boolean {
		return sessions.some((s) => s.source === src);
	}

	function sessionsForSource(src: string): NowPlayingSession[] {
		return sessions.filter((s) => s.source === src);
	}

	return {
		get sessions() {
			return sessions;
		},
		get activeSessions() {
			return activeSessions;
		},
		get primarySession() {
			return primarySession;
		},
		start,
		stop,
		refresh: hydrate,
		isSourcePlaying,
		sourceHasSessions,
		sessionsForSource
	};
}

export const nowPlayingStore = createNowPlayingStore();

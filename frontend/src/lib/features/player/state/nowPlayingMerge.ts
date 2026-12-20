import { formatDurationSec } from '$lib/utils/formatting';
import type { NowPlayingSession } from './nowPlayingSessions.svelte';

/**
 * Combine the viewer's own local web-player session with the server presence feed,
 * and how a session's progress line reads.
 *
 * Only the web player's *own* echo (`{myId}:web`) is dropped - it's already shown,
 * un-redacted and instant, via the local overlay, so we'd otherwise see it twice.
 * The viewer's OTHER devices (connected apps like Manet/Finamp, keyed
 * `{myId}:compat:*`) and everyone else are kept. An upstream-server poll echo of the
 * very track playing locally is also de-duped.
 */
export function mergeNowPlayingSessions(
	local: NowPlayingSession | null,
	server: NowPlayingSession[],
	myId: string | undefined
): NowPlayingSession[] {
	const webEchoId = myId ? `${myId}:web` : null;
	let filtered = webEchoId ? server.filter((s) => s.id !== webEchoId) : server.slice();
	if (local) {
		filtered = filtered.filter(
			(s) => !(s.source === local.source && s.track_name === local.track_name)
		);
		return [local, ...filtered];
	}
	return filtered;
}

/**
 * A card's progress line: how full the bar is and the times beside it.
 * Null when the session gives no position. A length not known yet (the
 * next song still loading) draws an empty bar beside the position alone,
 * so the line, and the card's height, stay put.
 */
export function sessionProgress(
	session: NowPlayingSession
): { percent: number; elapsed: string; total: string | null } | null {
	const { progress_ms: at, duration_ms: length } = session;
	if (at == null) return null;
	const clock = (ms: number) => formatDurationSec(Math.floor(ms / 1000), '0:00');
	if (length == null || length <= 0) return { percent: 0, elapsed: clock(at), total: null };
	return { percent: Math.min(100, (at / length) * 100), elapsed: clock(at), total: clock(length) };
}

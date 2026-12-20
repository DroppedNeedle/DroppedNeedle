import { nowPlayingStore } from '$lib/features/player/state/nowPlayingSessions.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { mergeNowPlayingSessions } from '$lib/features/player/state/nowPlayingMerge';
import type { NowPlayingSession } from '$lib/features/player/state/nowPlayingSessions.svelte';

// The viewer's own current web-player track is rendered from local state (always
// un-redacted and instant), while every other session comes from the server feed.
// jellyfin/navidrome/plex web playback is surfaced by the server-side poll, so the
// local overlay also covers it and we de-dupe the echo below.
const LOCAL_SOURCES = new Set(['jellyfin', 'navidrome', 'plex', 'local', 'youtube']);

function buildLocalSessionBase(): NowPlayingSession | null {
	const state = playerStore.playbackState;
	if (state === 'idle' || state === 'error') return null;
	const np = playerStore.nowPlaying;
	if (!np || !np.trackName) return null;

	const src = np.sourceType;
	if (!LOCAL_SOURCES.has(src)) return null;

	return {
		// One local card, kept across songs so it updates in place.
		id: 'local',
		user_name: authStore.user?.display_name ?? '',
		track_name: np.trackName ?? '',
		artist_name: np.artistName,
		album_name: np.albumName,
		cover_url: np.coverUrl ?? '',
		device_name: '',
		// Loading or buffering the next song still reads as playing.
		is_paused: state === 'paused' || state === 'ended',
		source: src,
		_isLocal: true
	};
}

function createMergedStore() {
	// Split out of progress/duration so source-playing indicators do not re-run at 4 Hz.
	const localBase = $derived.by(() => buildLocalSessionBase());
	const mergedBase = $derived.by(() =>
		mergeNowPlayingSessions(localBase, nowPlayingStore.sessions, authStore.user?.id)
	);

	const mergedSessions = $derived.by(() => {
		if (!localBase) return mergedBase;
		const localWithProgress: NowPlayingSession = {
			...localBase,
			progress_ms: playerStore.progress * 1000,
			duration_ms: playerStore.duration * 1000
		};
		return [localWithProgress, ...mergedBase.slice(1)];
	});

	const primarySession = $derived(mergedBase.find((s) => !s.is_paused) ?? mergedBase[0] ?? null);

	function isSourcePlaying(src: string): boolean {
		return mergedBase.some((s) => s.source === src && !s.is_paused);
	}

	function sessionsForSource(src: string): NowPlayingSession[] {
		return mergedSessions.filter((s) => s.source === src);
	}

	return {
		get sessions() {
			return mergedSessions;
		},
		get primarySession() {
			return primarySession;
		},
		isSourcePlaying,
		sessionsForSource
	};
}

export const nowPlayingMerged = createMergedStore();

/**
 * Reactive controller for remote speaker playback (Sonos LAN / future Cloud).
 *
 * Lazily loaded only when `integrationStatus.speakers === true` and the user
 * opens the speaker picker or `SpeakerFeed` mounts. Takes over the player bar
 * through `SharedQueue` (`remoteOutput`) so `Player.svelte` and
 * `SignalPathReceipt.svelte` stay decoupled from speaker code.
 */
import { v3 } from '$lib/api/v3/endpoint';
import { getApiUrl } from '$lib/api/api-utils';
import { ApiError } from '$lib/api/errors';
import { serverEvents, type ServerEventData } from '$lib/queries/events/dispatcher';
import { playerStore } from '$lib/features/player/state/player.svelte';
import type {
	RemoteOutputInfo,
	SharedPlayer,
	SharedQueue
} from '$lib/features/player/state/sharedQueue.svelte';
import type { QueueItem } from '$lib/features/player/playback/types';
import { toastStore } from '$lib/stores/toast';
import {
	fetchSonosRooms,
	fetchSonosStatus,
	playSonos,
	sendSonosCommand,
	setSonosGroup,
	stopSonos,
	updateSonosQueue,
	type SonosSessionView,
	type SpeakerRoom,
	type SpeakerTrack
} from '../queries/speakers.svelte';
import SpeakerTab from '../components/SpeakerTab.svelte';

function trackToQueueItem(track: SpeakerTrack, index: number): QueueItem {
	return {
		trackSourceId: track.track_id,
		trackName: track.title,
		artistName: track.artist_name,
		trackNumber: index + 1,
		albumId: track.album_id,
		localAlbumId: track.album_id,
		albumName: track.album_title,
		coverUrl: track.cover_available
			? getApiUrl(v3('/api/v3/covers/album/{album_id}', { path: { album_id: track.album_id } }))
			: null,
		sourceType: 'local',
		format: track.codec || track.format,
		bitDepth: track.bit_depth ?? null,
		bitRate: track.bit_rate ?? null,
		sampleRate: track.sample_rate ?? null,
		audioChannels: track.channels ?? null,
		duration: track.duration_ms > 0 ? track.duration_ms / 1000 : undefined,
		entryId: track.item_id
	};
}

function localTrackIdsFrom(items: QueueItem[]): {
	ids: string[];
	skipped: number;
} {
	const ids: string[] = [];
	let skipped = 0;
	for (const item of items) {
		if (item.sourceType === 'local' && item.trackSourceId && !item.isPreview) {
			ids.push(item.trackSourceId);
		} else {
			skipped += 1;
		}
	}
	return { ids, skipped };
}

function createSpeakersStore() {
	let rooms = $state.raw<SpeakerRoom[]>([]);
	let loadingRooms = $state(false);
	let roomsError = $state<string | null>(null);
	let addressWarning = $state<string | null>(null);
	let canControlLocal = $state(true);
	let cloudEnabled = $state(false);
	let cloudLinked = $state(false);
	let session = $state.raw<SonosSessionView | null>(null);
	let controlling = $state(false);
	let busy = $state(false);
	let feedRefCount = 0;
	let stopEvents: (() => void) | null = null;
	let ticker: ReturnType<typeof setInterval> | null = null;
	let heldPlayer: SharedPlayer | null = null;
	let volumeTimer: ReturnType<typeof setTimeout> | null = null;
	let lastRenderedQueueKey: string | null = null;
	let statusSeq = 0;
	let roomsSeq = 0;

	const currentTrack = $derived(
		session ? (session.tracks[session.current_index] ?? session.tracks[0] ?? null) : null
	);

	const remoteOutput = $derived.by((): RemoteOutputInfo | undefined => {
		if (!session) return undefined;
		const track = currentTrack;
		return {
			transport: session.transport,
			roomName: session.room_name,
			playing: session.playing,
			maxBitDepth: session.max_bit_depth,
			volume: session.volume,
			muted: session.muted,
			converted: track?.converted ?? false,
			targetRate: track?.target_rate ?? 44_100,
			targetBits: track?.target_bits ?? 16
		};
	});

	function stopTicker(): void {
		if (ticker !== null) {
			clearInterval(ticker);
			ticker = null;
		}
	}

	function syncTicker(): void {
		stopTicker();
		if (!controlling || !session?.playing) return;
		ticker = setInterval(() => {
			if (!session || !session.playing || !controlling || !heldPlayer) return;
			const cur = session.tracks[session.current_index];
			const nextMs = session.position_ms + 1000;
			const capped = cur && cur.duration_ms > 0 ? Math.min(nextMs, cur.duration_ms) : nextMs;
			session = { ...session, position_ms: capped };
			heldPlayer.spot(capped / 1000);
		}, 1000);
	}

	function queueKeyFor(next: SonosSessionView): string {
		return `${next.session_id}:${next.queue_version}:${next.current_index}:${next.tracks.length}`;
	}

	function renderIntoPlayer(next: SonosSessionView, forceShow = false): void {
		if (!heldPlayer || next.tracks.length === 0) return;
		const key = queueKeyFor(next);
		if (forceShow || key !== lastRenderedQueueKey) {
			const items = next.tracks.map(trackToQueueItem);
			const idx = Math.max(0, Math.min(next.current_index, items.length - 1));
			heldPlayer.show(items, idx, next.position_ms / 1000);
			lastRenderedQueueKey = key;
		} else {
			heldPlayer.spot(next.position_ms / 1000);
		}
		heldPlayer.setPlaying?.(next.playing);
		syncTicker();
	}

	function applySession(next: SonosSessionView, takePlayer: boolean): void {
		session = next;
		let justTook = false;
		if (takePlayer && !heldPlayer) {
			heldPlayer = playerStore.share(sharedQueue);
			controlling = true;
			justTook = true;
		}
		if (controlling && heldPlayer) {
			renderIntoPlayer(next, justTook);
		}
	}

	function clearControl(how: 'kept' | 'left'): void {
		stopTicker();
		if (volumeTimer !== null) {
			clearTimeout(volumeTimer);
			volumeTimer = null;
		}
		lastRenderedQueueKey = null;
		const handle = heldPlayer;
		heldPlayer = null;
		controlling = false;
		if (handle) handle.letGo(how);
	}

	async function runCommand(cmd: Parameters<typeof sendSonosCommand>[1]): Promise<void> {
		if (!session) return;
		try {
			const updated = await sendSonosCommand(session.session_id, cmd);
			applySession(updated, false);
		} catch (error) {
			toastStore.fromError(error, 'Could not control Sonos speaker.');
		}
	}

	async function pushUpcoming(upcomingIds: string[]): Promise<void> {
		if (!session) return;
		try {
			const updated = await updateSonosQueue(session.session_id, {
				upcoming_track_ids: upcomingIds
			});
			applySession(updated, false);
		} catch (error) {
			toastStore.fromError(error, 'Could not update Sonos queue.');
		}
	}

	const sharedQueue: SharedQueue = {
		get name() {
			return session ? `Sonos · ${session.room_name}` : 'Sonos';
		},
		Panel: SpeakerTab,
		get line() {
			return session ? `Sonos · ${session.room_name}` : 'Sonos';
		},
		get count() {
			if (!session) return 0;
			return Math.max(0, session.tracks.length - session.current_index - 1);
		},
		get upcoming() {
			if (!session) return null;
			return Math.max(0, session.tracks.length - session.current_index - 1);
		},
		locked: null,
		playLocked: null,
		takesNext: true,
		passes: () => 0,
		elsewhere: true,
		get remoteOutput() {
			return remoteOutput;
		},
		play(items: QueueItem[]): boolean {
			if (!session) return false;
			const { ids, skipped } = localTrackIdsFrom(items);
			if (ids.length === 0) {
				// Non-local items (e.g. YouTube/remote/preview) stop the Sonos speaker
				// and hand the player back to browser playback so audio never doubles.
				const id = session.session_id;
				session = null;
				clearControl('left');
				toastStore.notify('Sonos plays local library tracks only.', 'info');
				void stopSonos(id, false).catch(() => undefined);
				return false;
			}
			if (skipped > 0) {
				toastStore.notify(
					`Skipped ${skipped} non-local ${skipped === 1 ? 'track' : 'tracks'}. Sonos plays local library tracks.`,
					'info'
				);
			}
			const oldId = session.session_id;
			void startOnRoom(session.room_id, ids, 0, 0, true).then((ok) => {
				if (!ok && controlling) {
					void stopSonos(oldId, false).catch(() => undefined);
					const fallbackItems = items.filter((item) => item.sourceType === 'local');
					session = null;
					clearControl('left');
					if (fallbackItems.length > 0) {
						playerStore.playQueue(fallbackItems, 0);
					}
				}
			});
			return true;
		},
		add(items: QueueItem[], next: boolean): void {
			if (!session) return;
			const { ids, skipped } = localTrackIdsFrom(items);
			if (ids.length === 0) {
				toastStore.notify('Sonos plays local library tracks only.', 'info');
				return;
			}
			if (skipped > 0) {
				toastStore.notify(
					`Skipped ${skipped} non-local ${skipped === 1 ? 'track' : 'tracks'}. Sonos plays local library tracks.`,
					'info'
				);
			}
			const existingUpcoming = session.tracks
				.slice(session.current_index + 1)
				.map((t) => t.track_id);
			const merged = next ? [...ids, ...existingUpcoming] : [...existingUpcoming, ...ids];
			void pushUpcoming(merged);
		},
		resume(): boolean {
			if (!session) return false;
			session = { ...session, playing: true };
			heldPlayer?.setPlaying?.(true);
			syncTicker();
			void runCommand({ action: 'play' });
			return true;
		},
		pause(): boolean {
			if (!session) return false;
			session = { ...session, playing: false };
			heldPlayer?.setPlaying?.(false);
			syncTicker();
			void runCommand({ action: 'pause' });
			return true;
		},
		next(): boolean {
			if (!session) return false;
			void runCommand({ action: 'next' });
			return true;
		},
		previous(): boolean {
			if (!session) return false;
			void runCommand({ action: 'previous' });
			return true;
		},
		seek(seconds: number): boolean {
			if (!session) return false;
			const ms = Math.max(0, Math.round(seconds * 1000));
			session = { ...session, position_ms: ms };
			heldPlayer?.spot(seconds);
			void runCommand({ action: 'seek', position_ms: ms });
			return true;
		},
		jumpTrack(index: number): boolean {
			if (!session || index < 0 || index >= session.tracks.length) return false;
			void runCommand({ action: 'jump', track_index: index });
			return true;
		},
		setVolume(level: number): boolean {
			if (!session) return false;
			const clamped = Math.max(0, Math.min(100, Math.round(level)));
			session = { ...session, volume: clamped, muted: false };
			if (volumeTimer !== null) clearTimeout(volumeTimer);
			volumeTimer = setTimeout(() => {
				volumeTimer = null;
				void runCommand({ action: 'set_volume', volume: clamped });
			}, 120);
			return true;
		},
		toggleMute(): boolean {
			if (!session) return false;
			const nextMuted = !session.muted;
			session = { ...session, muted: nextMuted };
			void runCommand({ action: 'set_mute', muted: nextMuted });
			return true;
		},
		close(): boolean {
			if (!session) return false;
			const id = session.session_id;
			session = null;
			clearControl('left');
			void stopSonos(id, false).catch(() => undefined);
			return true;
		}
	};

	async function startOnRoom(
		roomId: string,
		trackIds: string[],
		startIndex: number,
		positionMs: number,
		play: boolean
	): Promise<boolean> {
		busy = true;
		try {
			const started = await playSonos({
				room_id: roomId,
				track_ids: trackIds,
				start_index: startIndex,
				position_ms: positionMs,
				play
			});
			applySession(started, true);
			if (started.skipped_count > 0) {
				toastStore.notify(
					`Skipped ${started.skipped_count} ${started.skipped_count === 1 ? 'track' : 'tracks'} that cannot play on Sonos.`,
					'info'
				);
			}
			return true;
		} catch (error) {
			toastStore.fromError(error, 'Could not start playback on Sonos.');
			return false;
		} finally {
			busy = false;
		}
	}

	async function refreshStatus(): Promise<void> {
		const seq = ++statusSeq;
		try {
			const status = await fetchSonosStatus();
			if (seq !== statusSeq) return;
			canControlLocal = status.can_control_local;
			cloudEnabled = status.cloud_enabled;
			cloudLinked = status.cloud_linked;
			if (status.active_session) {
				session = status.active_session;
				if (controlling && heldPlayer) {
					renderIntoPlayer(status.active_session);
				}
			} else if (session) {
				session = null;
				clearControl('left');
			}
		} catch {
			// Ignore transient status failures on background load.
		}
	}

	async function refreshRooms(): Promise<void> {
		const seq = ++roomsSeq;
		loadingRooms = true;
		roomsError = null;
		try {
			const resp = await fetchSonosRooms();
			if (seq !== roomsSeq) return;
			rooms = resp.rooms;
			addressWarning = resp.address_warning ?? null;
		} catch (error) {
			if (seq !== roomsSeq) return;
			roomsError =
				error instanceof ApiError ? error.message : 'Could not load Sonos rooms on your network.';
		} finally {
			if (seq === roomsSeq) {
				loadingRooms = false;
			}
		}
	}

	async function playCurrentQueueOnRoom(roomId: string): Promise<boolean> {
		const queue = playerStore.queue;
		if (queue.length === 0) {
			toastStore.notify('Start playing a local track or album first.', 'info');
			return false;
		}
		const currentIdx = playerStore.currentIndex;
		const ids: string[] = [];
		let skipped = 0;
		let mappedStart = 0;
		let startMapped = false;

		for (let i = 0; i < queue.length; i += 1) {
			const item = queue[i];
			if (item.sourceType === 'local' && item.trackSourceId && !item.isPreview) {
				if (i >= currentIdx && !startMapped) {
					mappedStart = ids.length;
					startMapped = true;
				}
				ids.push(item.trackSourceId);
			} else {
				skipped += 1;
			}
		}
		if (ids.length === 0) {
			toastStore.notify('Sonos plays local library tracks only.', 'info');
			return false;
		}
		if (skipped > 0) {
			toastStore.notify(
				`Skipped ${skipped} non-local ${skipped === 1 ? 'track' : 'tracks'}. Sonos plays local library tracks.`,
				'info'
			);
		}
		const posMs = Math.max(0, Math.round(playerStore.currentPosition() * 1000));
		return startOnRoom(roomId, ids, mappedStart, posMs, true);
	}

	function attachActiveSession(): void {
		if (!session) return;
		applySession(session, true);
	}

	async function switchToBrowser(): Promise<void> {
		if (!session) return;
		const id = session.session_id;
		const items = session.tracks.map(trackToQueueItem);
		const idx = Math.max(0, Math.min(session.current_index, items.length - 1));
		session = null;
		clearControl('kept');
		void stopSonos(id, false).catch(() => undefined);
		if (items.length > 0) {
			playerStore.playQueue(items, idx);
		}
	}

	async function releaseControl(): Promise<void> {
		if (!session) return;
		const id = session.session_id;
		session = null;
		clearControl('left');
		try {
			await stopSonos(id, true);
		} catch (error) {
			toastStore.fromError(error, 'Could not release speaker control.');
		}
	}

	async function updateGroupMembers(memberIds: string[]): Promise<boolean> {
		if (!session) return false;
		busy = true;
		try {
			const updated = await setSonosGroup(session.session_id, { member_ids: memberIds });
			applySession(updated, false);
			await refreshRooms();
			return true;
		} catch (error) {
			toastStore.fromError(error, 'Could not update Sonos room group.');
			return false;
		} finally {
			busy = false;
		}
	}

	async function removeTrackAt(index: number): Promise<void> {
		if (!session || index <= session.current_index || index >= session.tracks.length) return;
		const remaining = session.tracks
			.filter((_, i) => i > session!.current_index && i !== index)
			.map((t) => t.track_id);
		await pushUpcoming(remaining);
	}

	async function moveTrack(from: number, to: number): Promise<void> {
		if (!session) return;
		const cur = session.current_index;
		if (from <= cur || to <= cur || from >= session.tracks.length || to >= session.tracks.length) {
			return;
		}
		const upcoming = session.tracks.slice(cur + 1).map((t) => t.track_id);
		const [moved] = upcoming.splice(from - cur - 1, 1);
		upcoming.splice(to - cur - 1, 0, moved);
		await pushUpcoming(upcoming);
	}

	function handleSonosChanged(data: ServerEventData<'sonos_changed'>): void {
		if (!session || session.session_id !== data.session_id) {
			void refreshStatus();
			return;
		}
		const indexChanged = session.current_index !== data.track_index;
		const queueChanged = session.queue_version !== data.queue_version;
		if (queueChanged) {
			void refreshStatus();
			return;
		}
		const nextSession: SonosSessionView = {
			...session,
			room_name: data.room_name,
			playing: data.playing,
			current_index: data.track_index,
			position_ms: data.position_ms,
			volume: data.volume,
			muted: data.muted,
			member_ids: data.member_ids ?? session.member_ids
		};
		session = nextSession;
		if (controlling && heldPlayer) {
			if (indexChanged) {
				renderIntoPlayer(nextSession);
			} else {
				heldPlayer.spot(data.position_ms / 1000);
				heldPlayer.setPlaying?.(data.playing);
				syncTicker();
			}
		}
	}

	function handleSonosEnd(data: ServerEventData<'sonos_end'>): void {
		if (!session || session.session_id !== data.session_id) return;
		const name = session.room_name;
		session = null;
		clearControl('left');
		if (data.reason === 'taken_over') {
			toastStore.notify(`${name} was taken over by another player.`, 'info');
		} else if (data.reason === 'disabled') {
			toastStore.notify('Sonos speaker playback was turned off.', 'info');
		}
	}

	function reset(): void {
		stopTicker();
		clearControl('left');
		if (stopEvents) {
			stopEvents();
			stopEvents = null;
		}
		feedRefCount = 0;
		rooms = [];
		loadingRooms = false;
		roomsError = null;
		addressWarning = null;
		canControlLocal = true;
		cloudEnabled = false;
		cloudLinked = false;
		session = null;
		busy = false;
		statusSeq += 1;
		roomsSeq += 1;
	}

	function startFeed(): () => void {
		feedRefCount += 1;
		if (feedRefCount === 1) {
			const offChanged = serverEvents.on('sonos_changed', handleSonosChanged);
			const offEnd = serverEvents.on('sonos_end', handleSonosEnd);
			const offReconnect = serverEvents.onReconnect(() => {
				void refreshStatus();
			});
			stopEvents = () => {
				offChanged();
				offEnd();
				offReconnect();
			};
			void refreshStatus();
		}
		return () => {
			feedRefCount = Math.max(0, feedRefCount - 1);
			if (feedRefCount === 0) {
				stopEvents?.();
				stopEvents = null;
			}
		};
	}

	return {
		get rooms() {
			return rooms;
		},
		get loadingRooms() {
			return loadingRooms;
		},
		get roomsError() {
			return roomsError;
		},
		get addressWarning() {
			return addressWarning;
		},
		get canControlLocal() {
			return canControlLocal;
		},
		get cloudEnabled() {
			return cloudEnabled;
		},
		get cloudLinked() {
			return cloudLinked;
		},
		get session() {
			return session;
		},
		get controlling() {
			return controlling;
		},
		get busy() {
			return busy;
		},
		get remoteOutput() {
			return remoteOutput;
		},
		refreshStatus,
		refreshRooms,
		playCurrentQueueOnRoom,
		attachActiveSession,
		switchToBrowser,
		releaseControl,
		updateGroupMembers,
		removeTrackAt,
		moveTrack,
		setVolume: (level: number) => void sharedQueue.setVolume?.(level),
		toggleMute: () => void sharedQueue.toggleMute?.(),
		jumpTo: (index: number) => void sharedQueue.jumpTrack?.(index),
		startFeed,
		reset
	};
}

export const speakersStore = createSpeakersStore();

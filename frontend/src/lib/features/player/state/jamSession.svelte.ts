/**
 * The Jam this person hosts or has joined, as `GET /api/v3/jams/mine` last
 * answered. While one is on, the player's queue methods act on it here and
 * the player's queue mirrors the Jam's queued songs. Only the host's device
 * plays; a member's player shows the Jam's song without playing it.
 *
 * Plain calls rather than mutations, like the playback gateway: the player
 * makes them from its own methods. Each one keeps the Jam it answers in the
 * query cache, so every view of the Jam moves with it.
 */
import { api } from '$lib/api/client';
import { getApiUrl } from '$lib/api/api-utils';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
import { normalizeDiscNumber } from '$lib/features/player/playback/queueHelpers';
import type { QueueItem } from '$lib/features/player/playback/types';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { JamQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';

export type JamView = components['schemas']['JamView'];
export type JamSong = components['schemas']['JamSong'];
export type MyJams = components['schemas']['MyJams'];
export type JamTimeline = components['schemas']['JamTimeline'];
export type JamControl = components['schemas']['JamControl'];

/** This device listens along to the Jam of this id, kept for the browser. */
const LISTEN_KEY = 'dn:jam-listen';

function readListening(): string | null {
	try {
		return localStorage.getItem(LISTEN_KEY);
	} catch {
		return null;
	}
}

function storeListening(jamId: string | null): void {
	try {
		if (jamId) localStorage.setItem(LISTEN_KEY, jamId);
		else localStorage.removeItem(LISTEN_KEY);
	} catch {
		// the switch still holds for this visit
	}
}

/** Where a timeline puts its song now, in seconds, by a clock `offsetMs` behind the server's. */
export function timelineSeconds(timeline: JamTimeline, offsetMs: number, nowMs: number): number {
	const ran = timeline.playing ? nowMs + offsetMs - timeline.at_ms : 0;
	return Math.max(0, timeline.position_ms + ran) / 1000;
}

/** How far the server's clock is ahead of this one, from the quickest of a few asks. */
async function measureOffset(): Promise<number> {
	let best = { trip: Infinity, offset: 0 };
	for (let ask = 0; ask < 5; ask++) {
		const sent = Date.now();
		try {
			const { now_ms } = await api.v3.GET(v3('/api/v3/jams/clock'));
			const back = Date.now();
			if (back - sent < best.trip) best = { trip: back - sent, offset: now_ms - (sent + back) / 2 };
		} catch {
			// the asks that answered are enough
		}
	}
	return best.offset;
}

/** A queue item that is a Jam song carries this before the song's place in the Jam. */
const KEY = 'jam:';

/** The Jam song a queue item is, or null for any other item. */
export function jamItemId(item: QueueItem | null | undefined): number | null {
	const key = item?.playlistTrackId;
	return key?.startsWith(KEY) ? Number(key.slice(KEY.length)) : null;
}

/** The queue item that plays one Jam song. */
export function jamQueueItem(song: JamSong): QueueItem {
	const cover = libraryCoverPath(song.album_id, song.art_missing);
	return {
		trackSourceId: song.track_id,
		trackName: song.title,
		artistName: song.artist ?? '',
		trackNumber: song.track_number,
		discNumber: normalizeDiscNumber(song.disc_number),
		albumId: song.album_id,
		albumName: song.album,
		coverUrl: cover ? getApiUrl(cover) : null,
		coverRemoteUrl: null,
		sourceType: 'local',
		artistId: song.artist_id ?? undefined,
		format: song.format.toLowerCase(),
		availableSources: ['local'],
		duration: song.duration_seconds ?? undefined,
		queueOrigin: 'manual',
		playlistTrackId: `${KEY}${song.item_id}`
	};
}

/** The Jam's queued songs as the player's queue, keeping the items it already has. */
export function jamQueue(view: JamView, current: readonly QueueItem[]): QueueItem[] {
	const kept = Object.fromEntries(current.map((item) => [item.playlistTrackId ?? '', item]));
	return view.songs
		.filter((song) => song.state === 'queued')
		.map((song) => kept[`${KEY}${song.item_id}`] ?? jamQueueItem(song));
}

/** The library songs among `items`, by track id: only those can join a Jam. */
export function libraryTrackIds(items: readonly QueueItem[]): string[] {
	return items
		.filter((item) => item.sourceType === 'local' && !item.isPreview && item.trackSourceId)
		.map((item) => item.trackSourceId);
}

function createJamSession() {
	let view = $state<JamView | null>(null);
	let timeline = $state<JamTimeline | null>(null);
	let listening = $state(false);
	let control = $state<JamControl | null>(null);
	let offsetMs = 0;

	return {
		/** The Jam, or null when this person is in none. */
		get view() {
			return view;
		},
		get active() {
			return view !== null;
		},
		get hosting() {
			return view?.you_host ?? false;
		},
		/** A member's device: the host's device plays the Jam and says what plays. */
		get remote() {
			return view !== null && !view.you_host;
		},
		/** A member whom the host lets skip and move songs. */
		get steers() {
			return view !== null && !view.you_host && view.members_control;
		},
		/** The last skip or seek a member asked of the host's device. */
		get control() {
			return control;
		},
		applyControl(next: JamControl) {
			if (view?.id === next.jam_id && view.you_host) control = next;
		},
		/** Where the Jam's song is, as the host's device last said. */
		get timeline() {
			return timeline;
		},
		/** This member's device plays the Jam, in time with the host's. */
		get listening() {
			return listening;
		},
		/** How far the server's clock is ahead of this device's, in milliseconds. */
		get offsetMs() {
			return offsetMs;
		},
		/** Turns Listen along on or off for this device, lining its clock up first. */
		async setListening(on: boolean) {
			if (!view || view.you_host) return;
			if (on) offsetMs = await measureOffset();
			listening = on;
			storeListening(on ? view.id : null);
		},
		applyTimeline(next: JamTimeline) {
			if (view?.id === next.jam_id) timeline = next;
		},
		/** Members' songs waiting for the host's OK. */
		get waiting(): JamSong[] {
			return view?.songs.filter((song) => song.state === 'suggested') ?? [];
		},
		/** Who added a song, by name, when it was someone other than this person. */
		addedBy(itemId: number | null): string | null {
			if (!view || itemId === null) return null;
			const song = view.songs.find((song) => song.item_id === itemId);
			if (song?.guest_name) return `${song.guest_name} (guest)`;
			const by = song?.added_by;
			if (!by || by === authStore.user?.id) return null;
			if (by === view.host.user_id) return view.host.display_name;
			return view.members.find((member) => member.user_id === by)?.display_name ?? null;
		},
		/** Whether this person may take this song out: the host any, a member their own. */
		mayRemove(itemId: number | null): boolean {
			if (!view) return true;
			if (view.you_host) return true;
			const by = view.songs.find((song) => song.item_id === itemId)?.added_by;
			return by === authStore.user?.id;
		},
		apply(next: JamView | null) {
			view = next;
			if (!next) {
				timeline = null;
				listening = false;
				return;
			}
			if (next.timeline) timeline = next.timeline;
			else if (timeline?.jam_id !== next.id) timeline = null;
			listening = !next.you_host && readListening() === next.id;
		}
	};
}

export const jamSession = createJamSession();

/** Keeps the Jam a call answered, or that the person is in none. */
export async function keepJam(jam: JamView | null): Promise<void> {
	jamSession.apply(jam);
	await setQueryDataWithPersister(
		JamQueryKeyFactory.mine(authStore.user?.id),
		(old: MyJams | undefined): MyJams => ({ jam, invites: old?.invites ?? [] })
	);
}

async function changed(call: () => Promise<JamView>, failed: string): Promise<JamView | null> {
	try {
		const jam = await call();
		await keepJam(jam);
		return jam;
	} catch (error) {
		toastStore.notify(error instanceof ApiError && error.message ? error.message : failed, 'error');
		return null;
	}
}

function jamId(): string | null {
	return jamSession.view?.id ?? null;
}

/** The queue's changes, sent to the Jam. Each answers the Jam after it, or null when it failed. */
export const jamQueueCalls = {
	/** Adds library songs at the end, or right after the song playing. */
	async add(items: readonly QueueItem[], next: boolean): Promise<JamView | null> {
		const jam_id = jamId();
		const track_ids = libraryTrackIds(items);
		if (!jam_id) return null;
		if (track_ids.length === 0) {
			toastStore.notify('Only songs in the library can join a Jam', 'warning');
			return null;
		}
		const jam = await changed(
			() =>
				api.v3.POST(v3('/api/v3/jams/{jam_id}/songs', { path: { jam_id } }), { track_ids, next }),
			'Could not add to the Jam'
		);
		if (jam) {
			const waits = !jam.you_host && jam.approval === 'host_approves';
			const songs = track_ids.length === 1 ? 'Song' : `${track_ids.length} songs`;
			toastStore.notify(
				waits ? `${songs} sent to the host for their OK` : `${songs} added to the Jam`,
				'success'
			);
		}
		return jam;
	},

	remove(itemId: number): Promise<JamView | null> {
		const jam_id = jamId();
		if (!jam_id) return Promise.resolve(null);
		return changed(
			() =>
				api.v3.DELETE(
					v3('/api/v3/jams/{jam_id}/songs/{item_id}', { path: { jam_id, item_id: itemId } })
				),
			'Could not take the song out'
		);
	},

	/** Moves a song to follow another, or to right after the song playing when `after` is null. */
	move(itemId: number, after: number | null): Promise<JamView | null> {
		const jam_id = jamId();
		if (!jam_id) return Promise.resolve(null);
		return changed(
			() =>
				api.v3.POST(
					v3('/api/v3/jams/{jam_id}/songs/{item_id}/move', { path: { jam_id, item_id: itemId } }),
					{ after_item_id: after }
				),
			'Could not move the song'
		);
	},

	clear(): Promise<JamView | null> {
		const jam_id = jamId();
		if (!jam_id) return Promise.resolve(null);
		return changed(
			() => api.v3.POST(v3('/api/v3/jams/{jam_id}/clear', { path: { jam_id } })),
			'Could not clear the Jam'
		);
	},

	/** Asks the host's device to skip or seek, as a member the host lets. */
	async control(action: JamControl['action'], positionMs?: number): Promise<void> {
		const jam_id = jamId();
		if (!jam_id) return;
		try {
			await api.v3.POST(v3('/api/v3/jams/{jam_id}/control', { path: { jam_id } }), {
				action,
				position_ms: positionMs ?? null
			});
		} catch (error) {
			toastStore.notify(
				error instanceof ApiError && error.message ? error.message : 'Could not reach the host',
				'error'
			);
		}
	},

	/** Tells the Jam which song the host's device plays. */
	playing(itemId: number): Promise<JamView | null> {
		const jam_id = jamId();
		if (!jam_id) return Promise.resolve(null);
		return changed(
			() =>
				api.v3.PUT(v3('/api/v3/jams/{jam_id}/playing', { path: { jam_id } }), {
					item_id: itemId
				}),
			'Could not tell the Jam what plays'
		);
	}
};

/** Joins a Jam this person is invited to. */
export function joinJam(jamId: string): Promise<JamView | null> {
	return changed(
		() => api.v3.POST(v3('/api/v3/jams/{jam_id}/join', { path: { jam_id: jamId } })),
		'Could not join the Jam'
	);
}

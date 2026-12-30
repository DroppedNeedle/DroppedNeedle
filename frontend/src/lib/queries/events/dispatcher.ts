import { goto } from '$app/navigation';
import type { components } from '$lib/api/v3/openapi';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { withBasePath } from '$lib/utils/basePath';
import { albumHref } from '$lib/utils/entityRoutes';
import {
	applyEffects,
	applyEffectsIn,
	autoDownloadApprovalsChanged,
	catalogChanged,
	concertsChanged,
	discoverPoolReady,
	downloadRequestsChanged,
	downloadsChanged,
	dropImportsChanged,
	favoritesChanged,
	followedArtistsChanged,
	jamChanged,
	layoutChanged,
	libraryActivityChanged,
	libraryModeChanged,
	libraryPlacesChanged,
	libraryOperationsChanged,
	localChanged,
	anyRequestChanged,
	newReleasesChanged,
	pendingApprovalsChanged,
	personalMixApprovalsChanged,
	personalizationChanged,
	playlistChanged,
	playlistRequestStatesChanged,
	playlistSyncApprovalsChanged,
	playlistSyncChanged,
	playlistsChanged,
	requestApprovalsChanged,
	requestsChanged,
	searchJobChanged,
	searchJobsChanged,
	spotifyPlaylistsChanged,
	wantedChanged,
	type Effect
} from '$lib/queries/effects';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import type { LibraryActivityResponse } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import { toastStore, type ToastAction } from '$lib/stores/toast';
import { muxEventStream, type MuxEventStream, type MuxUnsubscribe } from './MuxEventStream';

type StreamEvent = components['schemas']['StreamEvent'];

/** The names the server's event stream sends, from the API document. */
export type ServerEventName = StreamEvent['event'];
export type ServerEventData<N extends ServerEventName> = Extract<StreamEvent, { event: N }>['data'];

export interface EventSession {
	userId: string;
	isAdmin: boolean;
}

export interface EventToast {
	/** Shown once per id, even when the stream replays the event. */
	id: string;
	message: string;
	type: 'success' | 'info';
	/** One button, which keeps the toast long enough to press it. */
	action?: ToastAction;
}

interface EventContext {
	session: EventSession;
	activity: ActivityTracker;
}

export interface EventEntry<N extends ServerEventName> {
	/** What the event says changed. */
	effects?: (data: ServerEventData<N>, session: EventSession) => Effect[];
	/** Work beyond refreshing queries. */
	handle?: (data: ServerEventData<N>, context: EventContext) => void;
	toast?: (data: ServerEventData<N>) => EventToast | null;
}

const albumOr = (title: string | undefined, fallback: string) => title || fallback;

/**
 * Every server event and what the app does with it. Entries with nothing
 * here feed live views only, through `onServerEvent`: download progress,
 * search jobs, cache sync and now-playing.
 */
export const EVENT_TABLE: { [N in ServerEventName]: EventEntry<N> } = {
	'stream.hello': {},
	'activity.changed': {
		handle: (data, { activity }) => activity.receive(data)
	},
	snapshot: {},
	'downloads.changed': {
		effects: (_, { userId }) => [
			downloadsChanged(userId),
			downloadRequestsChanged(userId),
			playlistRequestStatesChanged()
		]
	},
	'cache.sync': {},
	// An admin changed who arranges what, or saved the house layout: the
	// board on screen may now be another one, or read-only.
	'layout.policy_changed': {
		effects: () => [personalizationChanged()]
	},
	'layout.shared_changed': {
		effects: (data, { userId }) => [layoutChanged(userId, data.page)]
	},
	'discover.pool_ready': {
		effects: (_, { userId }) => [discoverPoolReady(userId)]
	},
	'approvals.changed': {
		effects: (_, { userId, isAdmin }) =>
			isAdmin
				? [
						pendingApprovalsChanged(userId),
						requestApprovalsChanged(userId),
						autoDownloadApprovalsChanged(userId),
						playlistSyncApprovalsChanged(),
						personalMixApprovalsChanged()
					]
				: []
	},
	'requests.changed': {
		effects: (_, { userId }) => [requestsChanged(userId), playlistRequestStatesChanged()]
	},
	// Now Playing patches live sessions in place via `serverEvents.on(...)`;
	// playlists (and user directory) refresh here for shared owner labels.
	'profile.display_name_changed': {
		effects: (_, { userId }) => [playlistsChanged(userId)]
	},
	wanted_new_candidates: {
		effects: (_, { userId }) => [wantedChanged(userId)]
	},
	wanted_auto_dispatched: {
		effects: (_, { userId }) => [wantedChanged(userId)],
		toast: (data) => ({
			id: `wanted:${data.event_id}`,
			message: `Found a copy of ${albumOr(data.album_title, 'an album')} - downloading it now.`,
			type: 'success'
		})
	},
	wanted_fulfilled: {
		effects: (_, { userId }) => [wantedChanged(userId)],
		toast: (data) => ({
			id: `wanted:${data.event_id}`,
			message: `${albumOr(data.album_title, 'an album')} is now in your library.`,
			type: 'success'
		})
	},
	auto_download_enqueued: {
		effects: (_, { userId }) => [newReleasesChanged(userId)],
		toast: (data) => ({
			id: `auto-download:${data.task_id}`,
			message: `Auto-downloading new release: ${albumOr(data.title, 'a new release')}`,
			type: 'info'
		})
	},
	request_imported: {
		effects: (_, { userId }) => [requestsChanged(userId), playlistRequestStatesChanged()],
		toast: (data) => ({
			id: `request-imported:${data.event_id}`,
			message: `${albumOr(data.album_title, 'An album')} is now in your library.`,
			type: 'success'
		})
	},
	playlist_imported: {
		effects: (_, { userId }) => [playlistsChanged(userId)]
	},
	playlist_sync_changed: {
		effects: (data, { userId }) => [
			playlistSyncChanged(userId, data.playlist_id),
			playlistChanged(userId, data.playlist_id),
			anyRequestChanged(),
			pendingApprovalsChanged(userId)
		]
	},
	saved_albums_imported: {
		effects: (_, { userId }) => [
			spotifyPlaylistsChanged(userId),
			libraryPlacesChanged(userId),
			requestsChanged(userId),
			favoritesChanged(userId)
		],
		toast: (data) => ({
			id: `saved-albums:${data.event_id}`,
			message: savedAlbumsMessage(data),
			type:
				data.not_found_count > 0 || data.over_quota > 0 || data.storage_full > 0
					? 'info'
					: 'success'
		})
	},
	followed_artists_imported: {
		effects: (_, { userId }) => [spotifyPlaylistsChanged(userId), followedArtistsChanged(userId)],
		toast: (data) => ({
			id: `followed-artists:${data.event_id}`,
			message: followedArtistsMessage(data),
			type: data.not_found_count > 0 ? 'info' : 'success'
		})
	},
	drop_import_updated: {
		effects: (_, { userId }) => [dropImportsChanged(userId)]
	},
	personal_mix_refreshed: {
		effects: (_, { userId }) => [playlistsChanged(userId)],
		toast: (data) => ({
			id: `personal-mix:${data.event_id}`,
			message: mixMessage(data),
			type: data.skipped ? 'info' : 'success'
		})
	},
	concerts_new: {
		effects: (_, { userId }) => [concertsChanged(userId)]
	},
	download_progress: {},
	search_job_updated: {
		effects: (data, { userId }) => [searchJobChanged(userId, data.job_id)]
	},
	// The player follows it itself (`player/state/queueSync`).
	play_queue_changed: {},
	// The Jam's copy follows both itself (`jam/state/jamFeed`).
	jam_changed: {},
	jam_notice: {},
	// Speaker playback follows both itself (`speakers/state/speakers`).
	sonos_changed: {},
	sonos_end: {},
	requests_decided: {
		effects: (_, { userId }) => [requestsChanged(userId), playlistRequestStatesChanged()],
		toast: (data) => ({
			id: `requests-decided:${data.event_id}`,
			message: decidedMessage(data),
			type: data.approved > 0 ? 'success' : 'info'
		})
	},
	// An admin decided the person's asks, added albums for them, or changed
	// their library setting: their places change everywhere. A setting
	// change also changes whether their adds wait, so the session is read again.
	library_changed: {
		effects: (data, { userId }) =>
			data.reason === 'setting_changed'
				? [libraryModeChanged(userId, userId)]
				: [libraryPlacesChanged(userId), requestsChanged(userId)],
		handle: (data, { session }) => {
			if (data.reason !== 'setting_changed') return;
			// Loaded on use: a static import closes an import cycle back to this module.
			import('$lib/features/profile/queries/profile.svelte')
				.then(({ profileQueryOptions }) =>
					queryClient.fetchQuery(profileQueryOptions(session.userId))
				)
				.then(
					(user) => authStore.setUser(toAuthUser(user)),
					(error: unknown) => console.error('Reading the library setting again failed', error)
				);
		},
		toast: (data) => libraryChangedToast(data)
	}
};

function libraryChangedToast(data: ServerEventData<'library_changed'>): EventToast | null {
	const id = `library-changed:${data.event_id}`;
	if (data.added > 0) {
		const one = data.added === 1 && data.declined === 0 && data.album_title;
		const asked = data.added + data.declined;
		const albumId = data.album_id;
		return {
			id,
			message: one
				? `${data.album_title} is now in your library.`
				: data.declined > 0
					? `${data.added} of ${asked} albums added to your library.`
					: `${data.added} ${data.added === 1 ? 'album' : 'albums'} added to your library.`,
			type: 'success',
			action: {
				label: 'Open',
				run: () => goto(one && albumId ? albumHref(albumId) : withBasePath('/library/albums'))
			}
		};
	}
	if (data.declined > 0) {
		return {
			id,
			message:
				data.declined === 1 && data.album_title
					? `An admin declined ${data.album_title}.`
					: `An admin declined your ${data.declined} ${data.declined === 1 ? 'ask' : 'asks'}.`,
			type: 'info'
		};
	}
	return null;
}

function decidedMessage(data: ServerEventData<'requests_decided'>): string {
	const total = data.approved + data.rejected;
	const noun =
		data.request_kind === 'track'
			? total === 1
				? 'song'
				: 'songs'
			: total === 1
				? 'album'
				: 'albums';
	return `${data.name}: ${data.approved} of ${total} ${noun} approved.`;
}

/** What a saved-albums import did, naming up to three albums it couldn't find. */
export function savedAlbumsMessage(data: ServerEventData<'saved_albums_imported'>): string {
	const parts = [`${data.requested} requested`];
	if (data.in_library > 0 || data.waiting_approval === 0) {
		parts.push(`${data.in_library} already in your library`);
	}
	if (data.waiting_approval > 0) parts.push(`${data.waiting_approval} waiting for approval`);
	if (data.skipped > 0) parts.push(`${data.skipped} requested before`);
	if (data.over_quota > 0) parts.push(`${data.over_quota} over your request limit`);
	if (data.storage_full > 0) parts.push(`${data.storage_full} skipped because storage is full`);
	let message = `Saved albums: ${parts.join(', ')}.`;
	if (data.not_found_count > 0) {
		const sample = data.not_found.slice(0, 3);
		const extra = Math.max(0, data.not_found_count - sample.length);
		const more = extra > 0 ? ` and ${extra} more` : '';
		message += ` Not found on MusicBrainz: ${sample.join('; ')}${more}.`;
	}
	return message;
}

/** What a followed-artists import did, naming up to three artists it couldn't match. */
export function followedArtistsMessage(data: ServerEventData<'followed_artists_imported'>): string {
	let message = `Followed artists: ${data.followed} followed, ${data.already_following} already followed.`;
	if (data.not_found_count > 0) {
		const sample = data.not_found.slice(0, 3);
		const extra = Math.max(0, data.not_found_count - sample.length);
		if (sample.length > 0) {
			const more = extra > 0 ? ` and ${extra} more` : '';
			message += ` Not linked on MusicBrainz: ${sample.join('; ')}${more}.`;
		} else {
			message += ` ${data.not_found_count} not linked on MusicBrainz.`;
		}
	}
	return message;
}

function mixMessage(data: ServerEventData<'personal_mix_refreshed'>): string {
	if (data.skipped) {
		if (data.reason === 'no_tracks') {
			return "Couldn't build Your Weekly Mix yet - listen to a bit more first.";
		}
		if (data.reason === 'listenbrainz_off') {
			return 'ListenBrainz recommendations are turned off.';
		}
		if (data.reason === 'listenbrainz_unavailable') {
			return "ListenBrainz isn't answering right now. Try again in a few minutes.";
		}
		return "Couldn't refresh Your Weekly Mix.";
	}
	const requested = data.requested_albums
		? `, ${data.requested_albums} ${data.requested_albums === 1 ? 'album' : 'albums'} requested`
		: '';
	return `Your Weekly Mix updated: ${data.track_count} tracks${requested}.`;
}

/**
 * What a (re)connect refreshes. A hidden tab closes the stream, so notices
 * sent meanwhile never arrive; state events replay on their own.
 */
function reconnectEffects({ userId, isAdmin }: EventSession): Effect[] {
	const effects = [
		newReleasesChanged(userId),
		concertsChanged(userId),
		wantedChanged(userId),
		playlistsChanged(userId),
		dropImportsChanged(userId),
		searchJobsChanged(userId),
		downloadsChanged(userId),
		requestsChanged(userId),
		localChanged(),
		layoutChanged(userId, 'home'),
		jamChanged(userId)
	];
	if (isAdmin) {
		effects.push(
			libraryOperationsChanged(),
			personalizationChanged(),
			pendingApprovalsChanged(userId),
			requestApprovalsChanged(userId)
		);
	}
	return effects;
}

// The stream replays recent notices on every reconnect, so a toast is shown
// once per id, remembered for the browser session.
const SEEN_TOASTS_KEY = 'dn:event_toasts';
const MAX_SEEN_TOASTS = 200;
const ACTION_TOAST_MS = 15_000;

function loadSeenToasts(): string[] {
	try {
		const raw = sessionStorage.getItem(SEEN_TOASTS_KEY);
		return raw ? (JSON.parse(raw) as string[]) : [];
	} catch {
		return [];
	}
}

function saveSeenToasts(ids: string[]): void {
	try {
		sessionStorage.setItem(SEEN_TOASTS_KEY, JSON.stringify(ids));
	} catch {
		// no session storage: the de-dupe stays in memory
	}
}

const CATALOG_REFRESH_WINDOW_MS = 10_000;

interface ActivityTracker {
	receive: (data: ServerEventData<'activity.changed'>) => void;
	reset: () => void;
}

/**
 * Turns `activity.changed` revision sets into refreshes: the catalog when its
 * revision moved (at once, then at most once per window during a scan),
 * otherwise library activity, and the admin's runs and reviews.
 */
function createActivityTracker(getSession: () => EventSession | null): ActivityTracker {
	let revisions: Record<string, number> | null = null;
	let pendingInitial: Record<string, number> | null = null;
	let unsubscribeCache: (() => void) | null = null;
	let catalogTimer: ReturnType<typeof setTimeout> | null = null;
	let catalogPending = false;

	function refreshCatalog(): void {
		if (catalogTimer !== null) {
			catalogPending = true;
			return;
		}
		catalogTimer = setTimeout(endCatalogWindow, CATALOG_REFRESH_WINDOW_MS);
		void applyEffects(catalogChanged(getSession()?.userId));
	}

	function endCatalogWindow(): void {
		catalogTimer = null;
		if (!catalogPending) return;
		catalogPending = false;
		refreshCatalog();
	}

	function signature(set: Record<string, number>): string {
		return JSON.stringify(Object.entries(set).sort(([a], [b]) => a.localeCompare(b)));
	}

	function apply(previous: Record<string, number>, next: Record<string, number>): void {
		if (signature(previous) === signature(next)) return;
		if (next.catalog !== previous.catalog) {
			refreshCatalog();
			return;
		}
		const session = getSession();
		const effects = [libraryActivityChanged(session?.userId)];
		if (session?.isAdmin) effects.push(libraryOperationsChanged());
		void applyEffects(...effects);
	}

	function baseline(): Record<string, number> | undefined {
		const userId = getSession()?.userId;
		if (!userId) return undefined;
		return queryClient.getQueryData<LibraryActivityResponse>(
			LibraryQueryKeyFactory.activity(userId)
		)?.revisions;
	}

	// The first revision set is compared with the activity the page loaded;
	// until that loads, it waits.
	function reconcilePending(): void {
		if (!pendingInitial) return;
		const base = baseline();
		if (!base) return;
		const pending = pendingInitial;
		pendingInitial = null;
		unsubscribeCache?.();
		unsubscribeCache = null;
		apply(base, pending);
	}

	function parse(data: ServerEventData<'activity.changed'>): Record<string, number> | null {
		if (!data?.revisions || typeof data.revisions !== 'object') return null;
		const parsed: Record<string, number> = {};
		for (const [kind, revision] of Object.entries(data.revisions)) {
			if (typeof revision !== 'number' || !Number.isSafeInteger(revision) || revision < 0) {
				return null;
			}
			parsed[kind] = revision;
		}
		return parsed;
	}

	return {
		receive(data) {
			const next = parse(data);
			if (next === null) return;
			if (revisions === null) {
				revisions = next;
				const base = baseline();
				if (base) {
					apply(base, next);
				} else {
					pendingInitial = next;
					unsubscribeCache ??= queryClient.getQueryCache().subscribe(reconcilePending);
				}
				return;
			}
			const previous = revisions;
			revisions = next;
			apply(previous, next);
		},
		reset() {
			if (catalogTimer !== null) clearTimeout(catalogTimer);
			catalogTimer = null;
			catalogPending = false;
			revisions = null;
			pendingInitial = null;
			unsubscribeCache?.();
			unsubscribeCache = null;
		}
	};
}

/** `repeated`: the stream said it again as it opened, so a page has read what came of it. */
type LiveListener<N extends ServerEventName> = (
	data: ServerEventData<N>,
	repeated: boolean
) => void;

/**
 * The one way server events reach the app. Each event runs its table entry
 * (refreshes, handler, toast), then the live views listening for it.
 */
export function createEventDispatcher(mux: MuxEventStream = muxEventStream) {
	let session: EventSession | null = null;
	let unsubs: MuxUnsubscribe[] = [];
	let seenToasts: string[] = [];
	const live = new Map<ServerEventName, Set<(data: unknown, repeated: boolean) => void>>();
	const activity = createActivityTracker(() => session);

	function toastOnce({ id, ...toast }: EventToast): void {
		if (seenToasts.includes(id)) return;
		seenToasts = [...seenToasts, id].slice(-MAX_SEEN_TOASTS);
		saveSeenToasts(seenToasts);
		toastStore.show({ ...toast, duration: toast.action && ACTION_TOAST_MS });
	}

	function dispatch<N extends ServerEventName>(name: N, event: Event): void {
		let data: ServerEventData<N>;
		try {
			data = JSON.parse((event as MessageEvent<string>).data) as ServerEventData<N>;
		} catch {
			return;
		}
		if (data === null || typeof data !== 'object') return;
		const entry = EVENT_TABLE[name] as EventEntry<N>;
		if (session) {
			if (entry.effects) void applyEffects(...entry.effects(data, session));
			entry.handle?.(data, { session, activity });
			const toast = entry.toast?.(data);
			if (toast) toastOnce(toast);
		}
		for (const listener of [...(live.get(name) ?? [])]) listener(data, mux.isRepeat(event));
	}

	function reconnected(stale = true, connectStartedAt?: number): void {
		if (!session || !stale) return;
		const options =
			connectStartedAt !== undefined ? { updatedBefore: connectStartedAt } : undefined;
		void applyEffectsIn(undefined, reconnectEffects(session), options);
	}

	function stop(): void {
		for (const unsub of unsubs) unsub();
		unsubs = [];
		session = null;
		activity.reset();
	}

	return {
		/** Starts handling events for a signed-in session. */
		start(next: EventSession): void {
			stop();
			session = next;
			seenToasts = [...new Set([...loadSeenToasts(), ...seenToasts])].slice(-MAX_SEEN_TOASTS);
			const names = Object.keys(EVENT_TABLE) as ServerEventName[];
			unsubs = [
				...names.map((name) => mux.on(name, (event) => dispatch(name, event))),
				mux.onConnect(reconnected)
			];
			// Already connected: no first open will come to refresh.
			if (mux.isConnected) reconnected();
		},
		stop,
		/** Shows a toast about an event, once, whatever the stream replays. */
		toastOnce,
		/** Listens for one event's data while a live view is open. */
		on<N extends ServerEventName>(name: N, listener: LiveListener<N>): MuxUnsubscribe {
			let set = live.get(name);
			if (!set) live.set(name, (set = new Set()));
			const wrapped = listener as (data: unknown, repeated: boolean) => void;
			set.add(wrapped);
			return () => {
				set.delete(wrapped);
			};
		},
		/** Runs `listener` whenever the event stream reconnects after a drop. */
		onReconnect(listener: () => void): MuxUnsubscribe {
			return mux.onConnect((stale = true) => {
				if (stale) listener();
			});
		}
	};
}

export type EventDispatcher = ReturnType<typeof createEventDispatcher>;

export const serverEvents = createEventDispatcher();

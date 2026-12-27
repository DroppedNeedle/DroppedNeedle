import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({
	invalidate: vi.fn().mockResolvedValue(undefined),
	toast: vi.fn(),
	activity: undefined as { revisions: Record<string, number> } | undefined
}));

vi.mock('$lib/queries/QueryClient', () => ({
	invalidateQueriesWithPersister: h.invalidate,
	queryClient: {
		getQueryData: () => h.activity,
		getQueryCache: () => ({ subscribe: () => () => undefined })
	}
}));
vi.mock('$lib/stores/toast', () => ({ toastStore: { show: h.toast } }));

import type { MuxEventListener, MuxEventStream } from './MuxEventStream';
import { createEventDispatcher, EVENT_TABLE } from './dispatcher';
import { DiscoverQueryKeyFactory } from '$lib/features/discover/queries/DiscoverQueryKeyFactory';
import { FollowQueryKeyFactory } from '$lib/features/following/queries/FollowQueryKeyFactory';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { PlaylistQueryKeyFactory } from '$lib/features/playlists/queries/PlaylistQueryKeyFactory';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import { RequestQueryKeyFactory } from '$lib/features/requests/queries/RequestQueryKeyFactory';
import {
	CardQueryKeyFactory,
	HomeQueryKeyFactory,
	JamQueryKeyFactory,
	LayoutQueryKeyFactory,
	PlaylistSyncApprovalsQueryKeyFactory,
	ScrobblePreferencesQueryKeyFactory
} from '$lib/queries/featureKeys';

const here = dirname(fileURLToPath(import.meta.url));
const contract = JSON.parse(
	readFileSync(
		join(here, '..', '..', '..', '..', '..', 'server', 'openapi', 'openapi.json'),
		'utf8'
	)
) as {
	components: {
		schemas: { StreamEvent: { oneOf: { properties: { event: { enum: string[] } } }[] } };
	};
};

function fakeMux() {
	const listeners = new Map<string, Set<MuxEventListener>>();
	const connects = new Set<(stale: boolean, connectStartedAt?: number) => void>();
	const mux: MuxEventStream = {
		connect: () => undefined,
		disconnect: () => undefined,
		heartbeatAnswered: () => undefined,
		onMissed: () => () => undefined,
		serverBack: () => undefined,
		onBack: () => () => undefined,
		isRepeat: () => false,
		on(name, listener) {
			let set = listeners.get(name);
			if (!set) listeners.set(name, (set = new Set()));
			set.add(listener);
			return () => set.delete(listener);
		},
		onConnect(listener) {
			connects.add(listener);
			return () => connects.delete(listener);
		},
		hold: () => () => undefined,
		lostAt: null,
		isConnected: false
	};
	return {
		mux,
		emit(name: string, data: unknown) {
			const event = new MessageEvent(name, { data: JSON.stringify(data) });
			for (const listener of listeners.get(name) ?? []) listener(event);
		},
		open(stale = true, connectStartedAt?: number) {
			for (const listener of connects) listener(stale, connectStartedAt);
		}
	};
}

function swept(
	queryKey: readonly unknown[],
	options?: { dataUpdatedAt?: number; activeOnly?: boolean }
): boolean {
	return h.invalidate.mock.calls.some(([filter]) => {
		if (options?.activeOnly && filter.refetchType === 'none') return false;
		const keyMatches = filter.queryKey
			? (filter.queryKey as unknown[]).every(
					(part, i) => JSON.stringify(part) === JSON.stringify(queryKey[i])
				)
			: true;
		if (!keyMatches) return false;
		if (!filter.predicate) return Boolean(filter.queryKey);
		return filter.predicate({
			queryKey,
			state: options?.dataUpdatedAt !== undefined ? { dataUpdatedAt: options.dataUpdatedAt } : {}
		});
	});
}

const revisions = (catalog: number, operation = 1) => ({
	id: `activity:${catalog}-${operation}`,
	revisions: { scan: 1, identification: 1, operation, catalog }
});

beforeEach(() => {
	vi.clearAllMocks();
	h.activity = undefined;
});

afterEach(() => {
	vi.useRealTimers();
});

describe('event dispatcher', () => {
	it('handles exactly the events the server sends', () => {
		const sent = contract.components.schemas.StreamEvent.oneOf.flatMap(
			(member) => member.properties.event.enum
		);
		expect(Object.keys(EVENT_TABLE).sort()).toEqual([...new Set(sent)].sort());
	});

	it('refreshes the download and request queries on downloads.changed without actively refetching Home', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('downloads.changed', { id: 'downloads:1' });
		expect(swept(DownloadQueryKeyFactory.tasks('user-1'), { activeOnly: true })).toBe(true);
		expect(swept(DownloadQueryKeyFactory.activity('user-1'), { activeOnly: true })).toBe(true);
		expect(swept(RequestQueryKeyFactory.active('user-1'), { activeOnly: true })).toBe(true);
		// Slow Home/Discover views are marked stale rather than actively refetched on intermediate ticks.
		expect(swept(HomeQueryKeyFactory.home('user-1'))).toBe(true);
		expect(swept(HomeQueryKeyFactory.home('user-1'), { activeOnly: true })).toBe(false);
	});

	it("refreshes the caller's board and Home when an admin changes layouts", () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('layout.shared_changed', { page: 'home', revision: 3 });
		expect(swept(LayoutQueryKeyFactory.me('user-1', 'home'))).toBe(true);
		expect(swept(HomeQueryKeyFactory.home('user-1'))).toBe(true);

		h.invalidate.mockClear();
		emit('layout.policy_changed', { mode: 'force', code_cards_policy: 'admins_only' });
		expect(swept(LayoutQueryKeyFactory.me('user-1', 'home'))).toBe(true);
		expect(swept(LayoutQueryKeyFactory.personalization())).toBe(true);
		expect(swept(HomeQueryKeyFactory.home('user-1'))).toBe(true);
		expect(swept(CardQueryKeyFactory.settings())).toBe(true);
		expect(swept(CardQueryKeyFactory.list('user-1', 'all'))).toBe(true);
		expect(swept(CardQueryKeyFactory.usage())).toBe(true);
		expect(swept(CardQueryKeyFactory.detail('user-1', 'c1', 'hash1'))).toBe(false);
	});

	it('toasts once per id, through replays and restarts', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		const notice = { event_id: 'e1', album_title: 'Blue', artist_name: 'A' };
		events.start({ userId: 'user-1', isAdmin: false });
		emit('wanted_fulfilled', notice);
		emit('wanted_fulfilled', notice);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('wanted_fulfilled', notice);
		expect(h.toast).toHaveBeenCalledOnce();
		expect(h.toast).toHaveBeenCalledWith({
			message: 'Blue is now in your library.',
			type: 'success'
		});
		events.stop();
		emit('wanted_fulfilled', { ...notice, event_id: 'e2' });
		expect(h.toast).toHaveBeenCalledOnce();
	});

	it("refreshes only the person's library when an admin decides their asks, and says so", () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('library_changed', { event_id: 'l1', reason: 'asks_decided', added: 3, declined: 1 });
		expect(swept(LibraryQueryKeyFactory.catalog.root('user-1'))).toBe(true);
		expect(swept(LibraryQueryKeyFactory.catalog.root('user-2'))).toBe(false);
		expect(h.toast).toHaveBeenCalledWith(
			expect.objectContaining({ message: '3 of 4 albums added to your library.', type: 'success' })
		);
	});

	it('says what a saved-albums import did, refreshes library places, and handles waiting approval and storage full', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('saved_albums_imported', {
			event_id: 's1',
			requested: 2,
			favorited: 1,
			in_library: 3,
			waiting_approval: 0,
			skipped: 0,
			over_quota: 0,
			storage_full: 0,
			not_found: ['A - One', 'B - Two', 'C - Three'],
			not_found_count: 4
		});
		expect(swept(LibraryQueryKeyFactory.catalog.root('user-1'))).toBe(true);
		expect(h.toast).toHaveBeenCalledWith({
			message:
				'Saved albums: 2 requested, 3 already in your library. ' +
				'Not found on MusicBrainz: A - One; B - Two; C - Three and 1 more.',
			type: 'info'
		});

		emit('saved_albums_imported', {
			event_id: 's2',
			requested: 0,
			favorited: 0,
			in_library: 0,
			waiting_approval: 2,
			skipped: 0,
			over_quota: 0,
			storage_full: 1,
			not_found: [],
			not_found_count: 0
		});
		expect(h.toast).toHaveBeenLastCalledWith({
			message:
				'Saved albums: 0 requested, 2 waiting for approval, 1 skipped because storage is full.',
			type: 'info'
		});
		events.stop();
	});

	it('says what a followed-artists import did', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('followed_artists_imported', {
			event_id: 'f1',
			followed: 2,
			already_following: 1,
			not_found: ['Artist 901', 'Artist 902', 'Artist 903'],
			not_found_count: 5
		});
		expect(h.toast).toHaveBeenCalledWith({
			message:
				'Followed artists: 2 followed, 1 already followed. ' +
				'Not linked on MusicBrainz: Artist 901; Artist 902; Artist 903 and 2 more.',
			type: 'info'
		});
		events.stop();
	});

	it('refreshes library activity, and the admin views, when a revision moves', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('activity.changed', revisions(4, 3));
		h.invalidate.mockClear();
		emit('activity.changed', revisions(4, 4));
		expect(h.invalidate).toHaveBeenCalledOnce();
		expect(swept(LibraryQueryKeyFactory.activity('user-1'))).toBe(true);

		events.start({ userId: 'admin-1', isAdmin: true });
		emit('activity.changed', revisions(4, 4));
		h.invalidate.mockClear();
		emit('activity.changed', revisions(4, 5));
		expect(swept(LibraryQueryKeyFactory.activity('admin-1'))).toBe(true);
		expect(swept(LibraryQueryKeyFactory.currentRuns())).toBe(true);
		expect(swept(LibraryQueryKeyFactory.reviewsPrefix())).toBe(true);
		expect(swept(['admin', 'library-management', 'operations'])).toBe(true);
		expect(swept(['user:admin-1', 'artist'])).toBe(false);
	});

	it('refreshes the catalog at most once per 10 s window, with a trailing refresh', () => {
		vi.useFakeTimers();
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		const catalogSweeps = () =>
			h.invalidate.mock.calls.filter(([filter]) =>
				filter.predicate?.({ queryKey: ['user:user-1', 'local'] })
			).length;
		emit('activity.changed', revisions(1));
		emit('activity.changed', revisions(2));
		vi.advanceTimersByTime(1000);
		emit('activity.changed', revisions(3));
		expect(catalogSweeps()).toBe(1);
		expect(swept(['user:user-1', 'lyrics'])).toBe(false);
		expect(swept(['user:user-1', 'discover'])).toBe(false);
		vi.advanceTimersByTime(9000);
		expect(catalogSweeps()).toBe(2);

		emit('activity.changed', revisions(4));
		emit('activity.changed', revisions(5));
		events.stop();
		vi.advanceTimersByTime(60_000);
		expect(catalogSweeps()).toBe(2);
	});

	it('ignores malformed frames and still feeds live views', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		const live = vi.fn();
		events.on('download_progress', live);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('activity.changed', { id: 'a', revisions: { scan: 'one' } });
		emit('activity.changed', { id: 'b', revisions: { scan: 'two' } });
		expect(h.invalidate).not.toHaveBeenCalled();
		emit('download_progress', { task_id: 't1' });
		expect(live).toHaveBeenCalledWith({ task_id: 't1' }, false);
	});

	it("refreshes an admin's personalization mode and approval queues on a stale reconnect", () => {
		const { mux, open } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'admin-1', isAdmin: true });
		open(true);
		expect(swept(LayoutQueryKeyFactory.personalization())).toBe(true);
		expect(swept(FollowQueryKeyFactory.pendingApprovalCount('admin-1'))).toBe(true);
		expect(swept(RequestQueryKeyFactory.approvals('admin-1'))).toBe(true);
		expect(swept(RequestQueryKeyFactory.approvalBatches('admin-1'))).toBe(true);
	});

	it('refreshes what a hidden tab may have missed on stale reconnect, and skips when unchanged', () => {
		const { mux, open } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		expect(h.invalidate).not.toHaveBeenCalled();
		open(false);
		expect(h.invalidate).not.toHaveBeenCalled();
		open(true);
		expect(swept(['user:user-1', 'following', 'new-releases-unseen'])).toBe(true);
		expect(swept(['user:user-1', 'wanted', 'list'])).toBe(true);
		expect(swept(['user:user-1', 'playlists'])).toBe(true);
		expect(swept(JamQueryKeyFactory.mine('user-1'))).toBe(true);
		expect(swept(LayoutQueryKeyFactory.me('user-1', 'home'))).toBe(true);
		expect(swept(LayoutQueryKeyFactory.personalization())).toBe(false);
		expect(swept(DownloadQueryKeyFactory.searchJob('user-1', 'job-1'))).toBe(true);
		expect(swept(LibraryQueryKeyFactory.currentRuns())).toBe(false);

		// Queries updated at or after connectStartedAt are already fresher than the reconnect.
		h.invalidate.mockClear();
		open(true, 1000);
		expect(swept(['user:user-1', 'wanted', 'list'], { dataUpdatedAt: 999 })).toBe(true);
		expect(swept(['user:user-1', 'wanted', 'list'], { dataUpdatedAt: 1000 })).toBe(false);
		expect(swept(['user:user-1', 'wanted', 'list'], { dataUpdatedAt: 1500 })).toBe(false);
	});

	it('wordings for requests_decided follow album vs track request_kind and singular/plural', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });

		emit('requests_decided', {
			event_id: 'ev-track-many',
			batch_id: 'b-1',
			name: 'Late Night Drives',
			request_kind: 'track',
			approved: 2,
			rejected: 1
		});
		expect(h.toast).toHaveBeenLastCalledWith(
			expect.objectContaining({
				message: 'Late Night Drives: 2 of 3 songs approved.',
				type: 'success'
			})
		);

		emit('requests_decided', {
			event_id: 'ev-track-one',
			batch_id: 'b-2',
			name: 'Late Night Drives',
			request_kind: 'track',
			approved: 1,
			rejected: 0
		});
		expect(h.toast).toHaveBeenLastCalledWith(
			expect.objectContaining({
				message: 'Late Night Drives: 1 of 1 song approved.',
				type: 'success'
			})
		);

		emit('requests_decided', {
			event_id: 'ev-album-many',
			batch_id: 'b-3',
			name: 'Road Trip',
			request_kind: 'album',
			approved: 0,
			rejected: 2
		});
		expect(h.toast).toHaveBeenLastCalledWith(
			expect.objectContaining({
				message: 'Road Trip: 0 of 2 albums approved.',
				type: 'info'
			})
		);
	});

	it('refreshes Discover week, taste, and pick evidence on discover.pool_ready', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });

		emit('discover.pool_ready', { event_id: 'pool-1' });
		expect(swept(DiscoverQueryKeyFactory.v3.week('user-1'))).toBe(true);
		expect(swept(DiscoverQueryKeyFactory.v3.weekMore('user-1'))).toBe(true);
		expect(swept(DiscoverQueryKeyFactory.v3.taste('user-1'))).toBe(true);
		expect(swept(DiscoverQueryKeyFactory.v3.allPickEvidence('user-1'))).toBe(true);
	});

	it('refreshes approval badge and queues on approvals.changed for admins only', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });
		emit('approvals.changed', { event_id: 'approvals:1' });
		expect(h.invalidate).not.toHaveBeenCalled();

		events.start({ userId: 'admin-1', isAdmin: true });
		emit('approvals.changed', { event_id: 'approvals:2' });
		expect(swept(FollowQueryKeyFactory.pendingApprovalCount('admin-1'))).toBe(true);
		expect(swept(RequestQueryKeyFactory.approvals('admin-1'))).toBe(true);
		expect(swept(RequestQueryKeyFactory.approvalBatches('admin-1'))).toBe(true);
		expect(swept(FollowQueryKeyFactory.adminApprovals('admin-1'))).toBe(true);
		expect(swept(PlaylistSyncApprovalsQueryKeyFactory.list())).toBe(true);
		expect(swept(ScrobblePreferencesQueryKeyFactory.personalMixApprovals())).toBe(true);
	});

	it('refreshes caller requests on requests.changed and playlists on profile.display_name_changed', () => {
		const { mux, emit } = fakeMux();
		const events = createEventDispatcher(mux);
		events.start({ userId: 'user-1', isAdmin: false });

		emit('requests.changed', { event_id: 'req-1' });
		expect(swept(RequestQueryKeyFactory.active('user-1'))).toBe(true);
		expect(swept(PlaylistQueryKeyFactory.requestState('user-1', 'pl-1'))).toBe(true);

		h.invalidate.mockClear();
		emit('profile.display_name_changed', { user_id: 'user-2', display_name: 'New Name' });
		expect(swept(PlaylistQueryKeyFactory.list('user-1'))).toBe(true);
	});
});

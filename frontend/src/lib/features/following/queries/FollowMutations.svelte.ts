import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { captureUserContext, isSameUser } from '$lib/queries/userContext';
import { FollowQueryKeyFactory } from './FollowQueryKeyFactory';
import { toFollowStatus } from './FollowAdapters';
import type {
	AutoDownloadState,
	EventCitiesResponse,
	EventCity,
	FollowStatus,
	UnseenCountResponse
} from './types';
import {
	applyEffects,
	concertsChanged,
	createAppMutation,
	followedArtistsChanged
} from '$lib/queries/effects';

function errorMessage(err: unknown, fallback: string): string {
	return err instanceof Error && err.message ? err.message : fallback;
}

const NOT_FOLLOWING: FollowStatus = {
	followed: false,
	auto_download: false,
	auto_download_state: 'none'
};

type FollowStatusKey = ReturnType<typeof FollowQueryKeyFactory.status>;

interface OptimisticFollowContext {
	readonly userId: string | undefined;
	readonly mbid: string;
	readonly key: FollowStatusKey | null;
	readonly prev: FollowStatus;
	readonly applied: boolean;
}

// Per-execution snapshots keyed on TanStack's mutationFnContext so mutationFn
// uses the artist that was active when onMutate ran, even after await or scope queueing.
const followSnapshots = new WeakMap<object, { mbid: string; name: string }>();
const autoDownloadSnapshots = new WeakMap<object, { mbid: string }>();

// A follow carries the artist's name, which the server keeps for the
// followed list, new releases and gig searches.
export const createSetFollowMutation = (getMbid: () => string, getName: () => string) =>
	createAppMutation(() => ({
		mutationKey: ['follow', getMbid()],
		scope: { id: 'follow' },
		mutationFn: async (followed: boolean, mutationContext) => {
			const snapshot = followSnapshots.get(mutationContext);
			const mbid = snapshot?.mbid ?? getMbid();
			const name = snapshot?.name ?? getName();
			return toFollowStatus(
				await api.v3.PUT(
					v3('/api/v3/artists/{artist_mbid}/follow', { path: { artist_mbid: mbid } }),
					followed ? { followed, artist_name: name } : { followed }
				)
			);
		},
		onMutate: async (followed: boolean, mutationContext): Promise<OptimisticFollowContext> => {
			const { userId } = captureUserContext();
			const mbid = getMbid();
			const name = getName();
			followSnapshots.set(mutationContext, { mbid, name });
			if (!userId || !mbid) {
				return { userId, mbid, key: null, prev: NOT_FOLLOWING, applied: false };
			}
			const key = FollowQueryKeyFactory.status(userId, mbid);
			await queryClient.cancelQueries({ queryKey: key });
			if (!isSameUser(userId)) {
				return { userId, mbid, key, prev: NOT_FOLLOWING, applied: false };
			}
			const prev = queryClient.getQueryData<FollowStatus>(key) ?? NOT_FOLLOWING;
			// unfollowing also clears the auto-download intent
			const optimistic: FollowStatus = followed
				? { ...prev, followed: true }
				: { ...NOT_FOLLOWING };
			await setQueryDataWithPersister<FollowStatus>(key, optimistic);
			return { userId, mbid, key, prev, applied: true };
		},
		onError: (err, followed, ctx) => {
			if (!ctx || !isSameUser(ctx)) return;
			if (ctx.applied && ctx.key) {
				void setQueryDataWithPersister<FollowStatus>(ctx.key, ctx.prev);
			}
			void applyEffects(followedArtistsChanged(ctx.userId));
			toastStore.show({
				message: errorMessage(
					err,
					followed ? "Couldn't follow this artist" : "Couldn't unfollow this artist"
				),
				type: 'error'
			});
		},
		onSuccess: (data, _followed, ctx) => {
			if (!ctx || !isSameUser(ctx) || !ctx.key) return;
			void setQueryDataWithPersister<FollowStatus>(ctx.key, data);
		},
		effects: (_data, _followed, ctx) =>
			isSameUser(ctx) ? [followedArtistsChanged(ctx.userId)] : []
	}));

// fired on New Releases page mount; writes count 0 into the persisted cache
// so the badge clears without waiting for a refetch
export const createMarkNewReleasesSeenMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: () => api.v3.POST(v3('/api/v3/following/new-releases/seen')),
		onMutate: captureUserContext,
		onSuccess: (data, _vars, ctx) => {
			if (!ctx || !isSameUser(ctx)) return;
			void setQueryDataWithPersister<UnseenCountResponse>(
				FollowQueryKeyFactory.newReleasesUnseen(ctx.userId),
				data
			);
		}
	}));

// replace-all semantics: the city manager submits its full list in order
export const createReplaceEventCitiesMutation = () =>
	createAppMutation(() => ({
		mutationFn: (cities: EventCity[]) =>
			api.v3.PUT(v3('/api/v3/following/concerts/cities'), { items: cities }),
		onMutate: captureUserContext,
		onSuccess: (data, _vars, ctx) => {
			if (!ctx || !isSameUser(ctx)) return;
			void setQueryDataWithPersister<EventCitiesResponse>(
				FollowQueryKeyFactory.concertCities(ctx.userId),
				data
			);
		},
		// the city set changes what the concerts list and badge count contain
		effects: (_data, _vars, ctx) => (isSameUser(ctx) ? [concertsChanged(ctx.userId)] : []),
		onError: (_err, _vars, ctx) => {
			if (!isSameUser(ctx)) return;
			toastStore.show({ message: "Couldn't save your cities.", type: 'error' });
		}
	}));

// fired on Upcoming Events page mount; writes count 0 into the persisted
// cache so the badge clears without waiting for a refetch
export const createMarkConcertsSeenMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: () => api.v3.POST(v3('/api/v3/following/concerts/seen')),
		onMutate: captureUserContext,
		onSuccess: (data, _vars, ctx) => {
			if (!ctx || !isSameUser(ctx)) return;
			void setQueryDataWithPersister<UnseenCountResponse>(
				FollowQueryKeyFactory.concertsUnseen(ctx.userId),
				data
			);
		}
	}));

// mbid is the mutation variable so one instance serves every card in the hub
export const createUnfollowMutation = () =>
	createAppMutation(() => ({
		mutationFn: async (mbid: string) =>
			toFollowStatus(
				await api.v3.PUT(
					v3('/api/v3/artists/{artist_mbid}/follow', { path: { artist_mbid: mbid } }),
					{ followed: false }
				)
			),
		onMutate: captureUserContext,
		onSuccess: (data, mbid, ctx) => {
			if (!ctx || !isSameUser(ctx)) return;
			void setQueryDataWithPersister<FollowStatus>(
				FollowQueryKeyFactory.status(ctx.userId, mbid),
				data
			);
		},
		onError: (_err, _mbid, ctx) => {
			if (!ctx || !isSameUser(ctx)) return;
			void applyEffects(followedArtistsChanged(ctx.userId));
		},
		effects: (_data, _mbid, ctx) => (isSameUser(ctx) ? [followedArtistsChanged(ctx.userId)] : [])
	}));

export const createSetAutoDownloadMutation = (getMbid: () => string) =>
	createAppMutation(() => ({
		mutationKey: ['follow-auto-download', getMbid()],
		scope: { id: 'follow-auto-download' },
		mutationFn: async (enabled: boolean, mutationContext) => {
			const mbid = autoDownloadSnapshots.get(mutationContext)?.mbid ?? getMbid();
			return toFollowStatus(
				await api.v3.PUT(
					v3('/api/v3/artists/{artist_mbid}/auto-download', { path: { artist_mbid: mbid } }),
					{ enabled }
				)
			);
		},
		onMutate: async (enabled: boolean, mutationContext): Promise<OptimisticFollowContext> => {
			const { userId } = captureUserContext();
			const isAdmin = authStore.isAdmin;
			const mbid = getMbid();
			autoDownloadSnapshots.set(mutationContext, { mbid });
			if (!userId || !mbid) {
				return { userId, mbid, key: null, prev: NOT_FOLLOWING, applied: false };
			}
			const key = FollowQueryKeyFactory.status(userId, mbid);
			await queryClient.cancelQueries({ queryKey: key });
			if (!isSameUser(userId)) {
				return { userId, mbid, key, prev: NOT_FOLLOWING, applied: false };
			}
			const prev = queryClient.getQueryData<FollowStatus>(key) ?? NOT_FOLLOWING;
			// admins are approved immediately; everyone else enters a pending state
			const optimisticState: AutoDownloadState = enabled
				? isAdmin
					? 'approved'
					: 'pending'
				: 'none';
			await setQueryDataWithPersister<FollowStatus>(key, {
				...prev,
				auto_download: enabled,
				auto_download_state: optimisticState
			});
			return { userId, mbid, key, prev, applied: true };
		},
		onError: (_err, _enabled, ctx) => {
			if (!ctx || !isSameUser(ctx)) return;
			if (ctx.applied && ctx.key) {
				void setQueryDataWithPersister<FollowStatus>(ctx.key, ctx.prev);
			}
			void applyEffects(followedArtistsChanged(ctx.userId));
		},
		onSuccess: (data, enabled, ctx) => {
			if (!ctx || !isSameUser(ctx) || !ctx.key) return;
			void setQueryDataWithPersister<FollowStatus>(ctx.key, data);
			if (enabled && data.auto_download_state === 'pending') {
				toastStore.show({
					message: 'Request sent - an admin will approve auto-downloads for this artist.',
					type: 'info'
				});
			}
		},
		effects: (_data, _enabled, ctx) => (isSameUser(ctx) ? [followedArtistsChanged(ctx.userId)] : [])
	}));

import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { keepJam } from '$lib/features/player/state/jamSession.svelte';
import { createAppMutation, jamChanged, jamGuestLinkChanged } from '$lib/queries/effects';
import { JamQueryKeyFactory } from '$lib/queries/featureKeys';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';

export type JamApproval = components['schemas']['JamApproval'];
export type JamGuestLink = components['schemas']['JamGuestLink'];
export type GuestLink = components['schemas']['GuestLink'];

const changed = () => [jamChanged(authStore.user?.id)];

/** The Jam this person hosts or has joined, and the Jams they are invited to. */
export const getMyJamQuery = () =>
	createQuery(() => ({
		enabled: Boolean(authStore.user?.id),
		staleTime: STALE_LIVE,
		queryKey: JamQueryKeyFactory.mine(authStore.user?.id),
		queryFn: async ({ signal }: { signal?: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/jams/mine'), { signal })
	}));

/** Starts a Jam from the queue's library songs and invites people to it. */
export const createStartJamMutation = () =>
	createAppMutation(() => ({
		mutationFn: async (vars: { trackIds: string[]; playingIndex?: number; userIds: string[] }) => {
			const jam = await api.v3.POST(v3('/api/v3/jams'), {
				track_ids: vars.trackIds,
				playing_index: vars.playingIndex ?? null
			});
			await keepJam(jam);
			return api.v3.POST(v3('/api/v3/jams/{jam_id}/invites', { path: { jam_id: jam.id } }), {
				user_ids: vars.userIds
			});
		},
		onSuccess: (jam) => keepJam(jam),
		effects: changed
	}));

export const createInviteToJamMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { jamId: string; userIds: string[] }) =>
			api.v3.POST(v3('/api/v3/jams/{jam_id}/invites', { path: { jam_id: vars.jamId } }), {
				user_ids: vars.userIds
			}),
		onSuccess: (jam) => keepJam(jam),
		effects: changed
	}));

export const createJoinJamMutation = () =>
	createAppMutation(() => ({
		mutationFn: (jamId: string) =>
			api.v3.POST(v3('/api/v3/jams/{jam_id}/join', { path: { jam_id: jamId } })),
		onSuccess: (jam) => keepJam(jam),
		effects: changed
	}));

/** Leaves a Jam, or turns down an invite to one. */
export const createLeaveJamMutation = () =>
	createAppMutation(() => ({
		mutationFn: (jamId: string) =>
			api.v3.POST(v3('/api/v3/jams/{jam_id}/leave', { path: { jam_id: jamId } })),
		effects: changed
	}));

export const createEndJamMutation = () =>
	createAppMutation(() => ({
		mutationFn: (jamId: string) =>
			api.v3.POST(v3('/api/v3/jams/{jam_id}/end', { path: { jam_id: jamId } })),
		onSuccess: () => keepJam(null),
		effects: changed
	}));

export const createRemoveJamMemberMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { jamId: string; userId: string }) =>
			api.v3.DELETE(
				v3('/api/v3/jams/{jam_id}/members/{user_id}', {
					path: { jam_id: vars.jamId, user_id: vars.userId }
				})
			),
		onSuccess: (jam) => keepJam(jam),
		effects: changed
	}));

export const createJamSettingsMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { jamId: string; name: string; approval: JamApproval }) =>
			api.v3.PUT(v3('/api/v3/jams/{jam_id}/settings', { path: { jam_id: vars.jamId } }), {
				name: vars.name,
				approval: vars.approval
			}),
		onSuccess: (jam) => keepJam(jam),
		effects: changed
	}));

/** Lets a member's waiting song into the queue, or takes it out. */
export const createDecideJamSongMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { jamId: string; itemId: number; approve: boolean }) => {
			const path = { jam_id: vars.jamId, item_id: vars.itemId };
			return vars.approve
				? api.v3.POST(v3('/api/v3/jams/{jam_id}/songs/{item_id}/approve', { path }))
				: api.v3.DELETE(v3('/api/v3/jams/{jam_id}/songs/{item_id}', { path }));
		},
		onSuccess: (jam) => keepJam(jam),
		effects: changed
	}));

/**
 * The guest link of the Jam the caller hosts, and whether they may make one.
 * Read again every few seconds while `open`, so guests show as they join.
 */
export const getJamGuestLinkQuery = (jamId: () => string | null, open: () => boolean) =>
	createQuery(() => ({
		enabled: open() && Boolean(jamId()) && Boolean(authStore.user?.id),
		staleTime: STALE_LIVE,
		refetchInterval: open() ? 10_000 : false,
		queryKey: JamQueryKeyFactory.guestLink(authStore.user?.id, jamId() ?? ''),
		queryFn: async ({ signal }: { signal?: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/jams/{jam_id}/guest-link', { path: { jam_id: jamId() ?? '' } }), {
				signal
			})
	}));

const guestLinkChanged = (jamId: string) => [jamGuestLinkChanged(authStore.user?.id ?? '', jamId)];

/** Makes the Jam's guest link, with a new code, in place of the one it had. */
export const createMakeGuestLinkMutation = () =>
	createAppMutation(() => ({
		mutationFn: (jamId: string) =>
			api.v3.POST(v3('/api/v3/jams/{jam_id}/guest-link', { path: { jam_id: jamId } })),
		effects: (_link: GuestLink, jamId: string) => guestLinkChanged(jamId)
	}));

/** Turns the Jam's guest link off: its guests are cut off. */
export const createEndGuestLinkMutation = () =>
	createAppMutation(() => ({
		mutationFn: (jamId: string) =>
			api.v3.DELETE(v3('/api/v3/jams/{jam_id}/guest-link', { path: { jam_id: jamId } })),
		effects: (_done: unknown, jamId: string) => guestLinkChanged(jamId)
	}));

/** Takes one guest off the Jam's guest link. */
export const createRemoveGuestMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { jamId: string; guestId: number }) =>
			api.v3.DELETE(
				v3('/api/v3/jams/{jam_id}/guest-link/guests/{guest_id}', {
					path: { jam_id: vars.jamId, guest_id: vars.guestId }
				})
			),
		effects: (_done: unknown, vars: { jamId: string; guestId: number }) =>
			guestLinkChanged(vars.jamId)
	}));

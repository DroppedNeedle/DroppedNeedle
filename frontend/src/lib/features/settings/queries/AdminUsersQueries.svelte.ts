import { v3 } from '$lib/api/v3/endpoint';
import { createQuery, keepPreviousData } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import type { V3Body } from '$lib/api/v3/client';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import {
	apiKeysChanged,
	createAppMutation,
	libraryModeChanged,
	playlistsChanged,
	profileChanged,
	usersChanged
} from '$lib/queries/effects';
import { AuthQueryKeyFactory } from '$lib/features/auth/queries/AuthQueryKeyFactory';
import { toAuthUser } from '$lib/features/auth/queries/types';

export type AdminUser = components['schemas']['UserResponse'];
type CreateUserBody = V3Body<'/api/v3/admin/users', 'post'>;
type RoleBody = V3Body<'/api/v3/admin/users/{id}/role', 'put'>;

const refreshUsers = () => [usersChanged(authStore.user?.id)];

/** One page of the server's accounts, oldest first. */
export const getAdminUsersQuery = (getPage: Getter<{ limit: number; offset: number }>) =>
	createQuery(() => {
		const { limit, offset } = getPage();
		return {
			queryKey: AuthQueryKeyFactory.adminUsersPage(authStore.user?.id, limit, offset),
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(v3('/api/v3/admin/users', { query: { limit, offset } }), { signal }),
			placeholderData: keepPreviousData
		};
	});

export const createSetUserRoleMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ userId, role }: { userId: string; role: RoleBody['role'] }) =>
			api.v3.PUT(v3('/api/v3/admin/users/{id}/role', { path: { id: userId } }), { role }),
		// Demoting an admin revokes their API keys.
		effects: () => [...refreshUsers(), apiKeysChanged()]
	}));

export type AccountLibrary = components['schemas']['AccountLibraryUpdate'];

/** One account's library: whole or own, and whether its adds wait for an admin. */
export const createSetAccountLibraryMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ userId, library }: { userId: string; library: AccountLibrary }) =>
			api.v3.PUT(v3('/api/v3/admin/users/{id}/library', { path: { id: userId } }), library),
		// No event tells an admin of their own change: their session takes it here.
		onSuccess: (saved) => {
			const me = authStore.user;
			if (me && saved.user_id === me.id) {
				authStore.setUser({
					...me,
					library_mode: saved.library_mode,
					adds_need_approval: saved.adds_need_approval
				});
			}
		},
		effects: (_saved, { userId }) => [libraryModeChanged(authStore.user?.id, userId)]
	}));

/** Names another account; the name counts as one they chose. */
export const createSetUserDisplayNameMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ userId, displayName }: { userId: string; displayName: string }) =>
			api.v3.PUT(v3('/api/v3/admin/users/{id}/display-name', { path: { id: userId } }), {
				display_name: displayName
			}),
		// An admin renaming themselves changes their own name in the top bar.
		onSuccess: (user) => {
			if (user.id === authStore.user?.id) authStore.setUser(toAuthUser(user));
		},
		// The share list and shared playlists show the name.
		effects: (_user, { userId }) => {
			const self = authStore.user?.id;
			return [
				...refreshUsers(),
				playlistsChanged(self),
				...(self && userId === self ? [profileChanged(self)] : [])
			];
		}
	}));

/** Creates a local account; it always signs in with a username and password. */
export const createAdminUserMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: CreateUserBody) => api.v3.POST(v3('/api/v3/admin/users'), body),
		effects: refreshUsers
	}));

export const createDeleteUserMutation = () =>
	createAppMutation(() => ({
		mutationFn: (userId: string) =>
			api.v3.DELETE(v3('/api/v3/admin/users/{id}', { path: { id: userId } })),
		// Their playlists and admin API keys go with them.
		effects: () => [...refreshUsers(), playlistsChanged(authStore.user?.id), apiKeysChanged()]
	}));

/** Signs one account out of every browser and device. App passwords keep working. */
export const createRevokeUserSessionsMutation = () =>
	createAppMutation(() => ({
		mutationFn: (userId: string) =>
			api.v3.DELETE(v3('/api/v3/admin/users/{id}/sessions', { path: { id: userId } })),
		// The user list does not show sessions.
		effects: () => []
	}));

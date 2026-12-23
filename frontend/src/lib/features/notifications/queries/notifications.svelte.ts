// TanStack Query hooks and mutations for outbound notifications:
// Settings > Services (master/ntfy), Admin targets CRUD, and Profile > Linked accounts.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import {
	adminNotificationsChanged,
	createAppMutation,
	myNotificationsChanged,
	notificationSettingsSaved
} from '$lib/queries/effects';
import { NotificationQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';

type Schemas = components['schemas'];
export type NotificationSettings = Schemas['NotificationSettings'];
export type NotificationSettingsSaved = Schemas['NotificationSettingsSaved'];
export type TestNtfyServerRequest = Schemas['TestNtfyServerRequest'];
export type NotificationTestOutcome = Schemas['NotificationTestOutcome'];
export type AdminTargetView = Schemas['AdminTargetView'];
export type AdminTargetsResponse = Schemas['AdminTargetsResponse'];
export type AdminTargetInput = Schemas['AdminTargetInput'];
export type AdminEventsView = Schemas['AdminEventsView'];
export type UserNotificationsView = Schemas['UserNotificationsView'];
export type UserTargetView = Schemas['UserTargetView'];
export type UserEventsView = Schemas['UserEventsView'];
export type UserTargetKind = Schemas['UserTargetKind'];
export type PutUserTargetRequest = Schemas['PutUserTargetRequest'];
export type UserTestResponse = Schemas['UserTestResponse'];

const adminTargetEndpoint = (id: string) =>
	v3('/api/v3/admin/notifications/{id}', { path: { id } });
const adminTargetTestEndpoint = (id: string) =>
	v3('/api/v3/admin/notifications/test/{id}', { path: { id } });
const myTargetEndpoint = (kind: UserTargetKind) =>
	v3('/api/v3/me/notifications/targets/{kind}', { path: { kind } });
const myTargetReEnableEndpoint = (kind: UserTargetKind) =>
	v3('/api/v3/me/notifications/targets/{kind}/re-enable', { path: { kind } });

// --- Settings > Services (master switch + shared ntfy host) ---

export const getNotificationSettingsQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: NotificationQueryKeyFactory.settings(authStore.user?.id),
		enabled: getEnabled(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/settings/notifications'), { signal })
	}));

export const createSaveNotificationSettingsMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: NotificationSettings) =>
			api.v3.PUT(v3('/api/v3/settings/notifications'), body),
		effects: () => [notificationSettingsSaved()]
	}));

export const createTestNtfyServerMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: TestNtfyServerRequest) =>
			api.v3.POST(v3('/api/v3/settings/notifications/test'), body),
		effects: () => []
	}));

// --- Settings > Services > Admin notifications (up to 10 targets) ---

export const getAdminNotificationTargetsQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: NotificationQueryKeyFactory.adminTargets(),
		enabled: getEnabled(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/admin/notifications'), { signal })
	}));

export const createAdminNotificationTargetMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: AdminTargetInput) => api.v3.POST(v3('/api/v3/admin/notifications'), body),
		effects: () => [adminNotificationsChanged()]
	}));

export const createUpdateAdminNotificationTargetMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ id, body }: { id: string; body: AdminTargetInput }) =>
			api.v3.PUT(adminTargetEndpoint(id), body),
		effects: () => [adminNotificationsChanged()]
	}));

export const createDeleteAdminNotificationTargetMutation = () =>
	createAppMutation(() => ({
		mutationFn: (id: string) => api.v3.DELETE(adminTargetEndpoint(id)),
		effects: () => [adminNotificationsChanged()]
	}));

export const createTestAdminNotificationTargetMutation = () =>
	createAppMutation(() => ({
		mutationFn: (id: string) => api.v3.POST(adminTargetTestEndpoint(id)),
		effects: () => []
	}));

// --- Profile > Linked accounts > Notifications ---

export const getMyNotificationsQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: NotificationQueryKeyFactory.mine(authStore.user?.id),
		enabled: getEnabled() && authStore.isAuthenticated,
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/notifications'), { signal })
	}));

export const createPutMyNotificationTargetMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ kind, body }: { kind: UserTargetKind; body: PutUserTargetRequest }) =>
			api.v3.PUT(myTargetEndpoint(kind), body),
		effects: () => [myNotificationsChanged(authStore.user?.id)]
	}));

export const createPatchMyNotificationEventsMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: UserEventsView) => api.v3.PATCH(v3('/api/v3/me/notifications/events'), body),
		effects: () => [myNotificationsChanged(authStore.user?.id)]
	}));

export const createReEnableMyNotificationTargetMutation = () =>
	createAppMutation(() => ({
		mutationFn: (kind: UserTargetKind) => api.v3.POST(myTargetReEnableEndpoint(kind)),
		effects: () => [myNotificationsChanged(authStore.user?.id)]
	}));

export const createTestMyNotificationsMutation = () =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.POST(v3('/api/v3/me/notifications/test')),
		effects: () => []
	}));

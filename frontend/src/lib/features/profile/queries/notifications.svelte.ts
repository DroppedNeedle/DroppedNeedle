// Where the caller's notices go (an ntfy topic, a Discord webhook) and
// which ones they want, set in Profile.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { createAppMutation } from '$lib/queries/effects';
import { ProfileQueryKeyFactory } from '$lib/queries/featureKeys';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';

export type NotificationTargets = components['schemas']['NotificationTargetsView'];
export type TestSendResult = components['schemas']['TestSendResult'];

export const getMyNotificationsQuery = () =>
	createQuery(() => ({
		enabled: Boolean(authStore.user?.id),
		queryKey: ProfileQueryKeyFactory.notifications(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/notifications'), { signal })
	}));

// Saves the draft as the profile shows it (the server reads the fields it
// takes). The answer is the settings as saved, webhook masked: it replaces
// the cached copy.
export const createSaveMyNotificationsMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (body: NotificationTargets) => api.v3.PUT(v3('/api/v3/me/notifications'), body),
		onMutate: () => ({ userId: authStore.user?.id }),
		onSuccess: async (saved, _body, context) => {
			if (!context.userId || authStore.user?.id !== context.userId) return;
			await setQueryDataWithPersister(ProfileQueryKeyFactory.notifications(context.userId), saved);
		}
	}));

export const createTestMyNotificationsMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: () => api.v3.POST(v3('/api/v3/me/notifications/test'))
	}));

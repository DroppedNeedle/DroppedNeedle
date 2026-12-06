// Admin CRUD + test probe queries for named read-only card feeds, plus
// viewer/admin queries for card-callable plugin routes and visible feeds.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { cardFeedsChanged, createAppMutation } from '$lib/queries/effects';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';

type Schemas = components['schemas'];
export type CardFeedFormat = Schemas['CardFeedFormat'];
export type CardFeedAdminView = Schemas['CardFeedAdminView'];
export type CardFeedListResponse = Schemas['CardFeedListResponse'];
export type CreateCardFeedRequest = Schemas['CreateCardFeedRequest'];
export type UpdateCardFeedRequest = Schemas['UpdateCardFeedRequest'];
export type TestCardFeedRequest = Schemas['TestCardFeedRequest'];
export type TestCardFeedResponse = Schemas['TestCardFeedResponse'];
export type ViewerCardFeedItem = Schemas['ViewerCardFeedItem'];
export type ViewerCardFeedListResponse = Schemas['ViewerCardFeedListResponse'];
export type CardFeedRssItem = Schemas['CardFeedRssItem'];
export type CardFeedDataResponse = Schemas['CardFeedDataResponse'];
export type PluginCardRouteView = Schemas['PluginCardRouteView'];
export type PluginCardRoutesResponse = Schemas['PluginCardRoutesResponse'];

const userId = () => authStore.user?.id;

const adminCardFeedEndpoint = (slug: string) =>
	v3('/api/v3/admin/card-feeds/{slug}', { path: { slug } });

/** List card-callable plugin routes visible to the caller (all opted-in for admins, allowlisted user routes for members). */
export const getPluginCardRoutesQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => {
		const uid = userId();
		return {
			queryKey: CardQueryKeyFactory.pluginRoutes(uid),
			enabled: Boolean(uid) && getEnabled(),
			queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/plugins/card-routes'), { signal })
		};
	});

/** List viewer-safe named feeds available for `dn.feed(slug)` in cards. */
export const getViewerCardFeedsQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => {
		const uid = userId();
		return {
			queryKey: CardQueryKeyFactory.viewerFeeds(uid),
			enabled: Boolean(uid) && getEnabled(),
			queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/custom-cards/feeds'), { signal })
		};
	});

/** List all admin-configured named card feeds with masked secrets and live telemetry. */
export const getAdminCardFeedsQuery = (getEnabled: () => boolean) =>
	createQuery(() => ({
		queryKey: CardQueryKeyFactory.adminFeeds(),
		enabled: getEnabled(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/admin/card-feeds'), { signal })
	}));

export const createCreateCardFeedMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: CreateCardFeedRequest) => api.v3.POST(v3('/api/v3/admin/card-feeds'), body),
		effects: () => [cardFeedsChanged()]
	}));

export const createUpdateCardFeedMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ slug, body }: { slug: string; body: UpdateCardFeedRequest }) =>
			api.v3.PUT(adminCardFeedEndpoint(slug), body),
		effects: () => [cardFeedsChanged()]
	}));

export const createDeleteCardFeedMutation = () =>
	createAppMutation(() => ({
		mutationFn: (slug: string) => api.v3.DELETE(adminCardFeedEndpoint(slug)),
		effects: () => [cardFeedsChanged()]
	}));

export const createTestCardFeedMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: TestCardFeedRequest) =>
			api.v3.POST(v3('/api/v3/admin/card-feeds/test'), body),
		effects: () => []
	}));

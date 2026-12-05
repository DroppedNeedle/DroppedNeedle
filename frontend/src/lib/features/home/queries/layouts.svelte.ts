// A page's board: the caller's own layout (or the house layout or default it
// inherits), the house layout admins edit, and the admins' personalization
// mode. Each save or reset answers with the board as stored, and that answer
// replaces the cached copy before the effects refresh what reads it.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { createAppMutation, layoutChanged, personalizationChanged } from '$lib/queries/effects';
import { LayoutQueryKeyFactory } from '$lib/queries/featureKeys';
import { PERSIST } from '$lib/queries/persistedCache';
import { authStore } from '$lib/stores/authStore.svelte';

type Schemas = components['schemas'];
export type PageKey = Schemas['PageKey'];
export type PageLayoutResponse = Schemas['PageLayoutResponse'];
export type SharedPageLayoutResponse = Schemas['SharedPageLayoutResponse'];
export type PageLayoutDocument = Schemas['PageLayoutDocument'];
export type ResolvedBoardItem = Schemas['ResolvedBoardItem'];
export type ResolvedPageLayoutDocument = Schemas['ResolvedPageLayoutDocument'];
export type BoardItem = Schemas['BoardItem'];
export type BuiltinHomeWidget = Schemas['BuiltinHomeWidget'];
export type BuiltinWidgetInfo = Schemas['BuiltinWidgetInfo'];
export type CustomWidgetConfig = Schemas['CustomWidgetConfig'];
export type CustomWidgetKind = CustomWidgetConfig['widget'];
export type WidgetWidth = Schemas['WidgetWidth'];
export type UnavailableReason = Schemas['UnavailableReason'];
export type EditTarget = Schemas['EditTarget'];
export type Personalization = Schemas['Personalization'];
export type PersonalizationMode = Schemas['PersonalizationMode'];

const userId = () => authStore.user?.id;

const myLayout = (page: PageKey) => v3('/api/v3/me/layouts/{page}', { path: { page } });
const houseLayout = (page: PageKey) => v3('/api/v3/admin/layouts/{page}', { path: { page } });

/** A save: the document and the revision it was arranged from. */
export interface LayoutSave {
	document: PageLayoutDocument;
	expected_revision: number;
}

// Kept in the browser, beside Home's own saved answer, so a repeat visit
// paints the person's board on its first frame.
export const getMyLayoutQuery = (page: PageKey) =>
	createQuery(() => ({
		queryKey: LayoutQueryKeyFactory.me(userId(), page),
		enabled: Boolean(userId()),
		meta: PERSIST,
		queryFn: ({ signal }) => api.v3.GET(myLayout(page), { signal })
	}));

export const getAdminLayoutQuery = (page: PageKey, getEnabled: () => boolean) =>
	createQuery(() => ({
		queryKey: LayoutQueryKeyFactory.shared(page),
		enabled: getEnabled(),
		queryFn: ({ signal }) => api.v3.GET(houseLayout(page), { signal })
	}));

/** What the caller's board falls back to once their own is dropped, read fresh to arrange. */
export const fetchInheritedLayout = (page: PageKey) =>
	queryClient.fetchQuery({
		queryKey: LayoutQueryKeyFactory.inherited(userId(), page),
		staleTime: 0,
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/me/layouts/{page}/inherited', { path: { page } }), { signal })
	});

/** The house layout as stored now, read fresh for an admin about to arrange it. */
export const fetchHouseLayout = (page: PageKey) =>
	queryClient.fetchQuery({
		queryKey: LayoutQueryKeyFactory.shared(page),
		staleTime: 0,
		queryFn: ({ signal }) => api.v3.GET(houseLayout(page), { signal })
	});

export const getPersonalizationQuery = (getEnabled: () => boolean) =>
	createQuery(() => ({
		queryKey: LayoutQueryKeyFactory.personalization(),
		enabled: getEnabled(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/settings/personalization'), { signal })
	}));

const keepMine = (page: PageKey) => (saved: PageLayoutResponse) =>
	setQueryDataWithPersister(LayoutQueryKeyFactory.me(userId(), page), saved);

const keepHouse = (page: PageKey) => (saved: SharedPageLayoutResponse) =>
	setQueryDataWithPersister(LayoutQueryKeyFactory.shared(page), saved);

export const createSaveMyLayoutMutation = (page: PageKey) =>
	createAppMutation(() => ({
		mutationFn: (body: LayoutSave) => api.v3.PUT(myLayout(page), body),
		onSuccess: keepMine(page),
		effects: () => [layoutChanged(userId(), page)]
	}));

/** Drops the caller's own layout, so they follow the house layout or the default again. */
export const createResetMyLayoutMutation = (page: PageKey) =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.DELETE(myLayout(page)),
		onSuccess: keepMine(page),
		effects: () => [layoutChanged(userId(), page)]
	}));

export const createSaveHouseLayoutMutation = (page: PageKey) =>
	createAppMutation(() => ({
		mutationFn: (body: LayoutSave) => api.v3.PUT(houseLayout(page), body),
		onSuccess: keepHouse(page),
		effects: () => [layoutChanged(userId(), page)]
	}));

/** Puts the house layout back to the built-in default. */
export const createResetHouseLayoutMutation = (page: PageKey) =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.DELETE(houseLayout(page)),
		onSuccess: keepHouse(page),
		effects: () => [layoutChanged(userId(), page)]
	}));

/** Clears everyone's own layout for `page`, so they all start from the house layout. */
export const createResetEveryoneMutation = (page: PageKey) =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.POST(v3('/api/v3/admin/layouts/{page}/reset-all', { path: { page } })),
		effects: () => [layoutChanged(userId(), page)]
	}));

export const createSavePersonalizationMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: Personalization) => api.v3.PUT(v3('/api/v3/settings/personalization'), body),
		onSuccess: (saved: Personalization) =>
			setQueryDataWithPersister(LayoutQueryKeyFactory.personalization(), saved),
		effects: () => [personalizationChanged()]
	}));

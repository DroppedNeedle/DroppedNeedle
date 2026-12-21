import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { AppearanceQueryKeyFactory } from '$lib/queries/featureKeys';
import { createAppMutation, cssThemesChanged, myAppearanceChanged } from '$lib/queries/effects';
import { PERSIST } from '$lib/queries/persistedCache';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import type { TrackPopularityFlames } from '$lib/media/trackPopularity';

type Schemas = components['schemas'];
export type MyAppearance = Schemas['MyAppearance'];
export type AppearanceUpdate = Schemas['AppearanceUpdate'];
export type AppearanceImported = Schemas['AppearanceImported'];
export type CssSave = Schemas['CssSave'];
export type CssTheme = Schemas['CssTheme'];
export type CssThemeSummary = Schemas['CssThemeSummary'];
export type CssThemeCreate = Schemas['CssThemeCreate'];
export type CssThemeUpdate = Schemas['CssThemeUpdate'];
export type CssProblem = Schemas['CssProblem'];
export type ThemeChoice = Schemas['ThemeChoice'];

/** A GET answer that came from the server, not from the browser's saved copy. */
export interface FetchedAppearance {
	userId: string;
	answer: MyAppearance;
	fetchedAt: number;
}

let lastFetched: FetchedAppearance | null = null;

/**
 * The newest appearance the server answered on this page, once: taking it
 * clears it. A copy restored from the browser never runs the query function,
 * so it never lands here.
 */
export function takeFetchedAppearance(): FetchedAppearance | null {
	const fetched = lastFetched;
	lastFetched = null;
	return fetched;
}

// Saved in the browser, so a reload paints the account's sheet and theme at once.
export const getMyAppearanceQuery = () =>
	createQuery(() => {
		const userId = authStore.user?.id;
		return {
			queryKey: AppearanceQueryKeyFactory.mine(userId),
			queryFn: async ({ signal }) => {
				const answer = await api.v3.GET(v3('/api/v3/me/appearance'), { signal });
				if (userId) lastFetched = { userId, answer, fetchedAt: Date.now() };
				return answer;
			},
			enabled: Boolean(userId),
			meta: PERSIST
		};
	});

/**
 * Which flames album pages show. A copy saved in the browser before the
 * choice existed lacks it and reads as the default.
 */
export function trackPopularityFlames(appearance: MyAppearance | undefined): TrackPopularityFlames {
	return appearance?.track_popularity_flames ?? 'all';
}

export const getMyCssSavesQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: AppearanceQueryKeyFactory.cssSaves(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/appearance/css-saves'), { signal }),
		enabled: Boolean(authStore.user?.id) && enabled()
	}));

export const getMyCssThemesQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: AppearanceQueryKeyFactory.cssThemes(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/appearance/css-themes'), { signal }),
		enabled: Boolean(authStore.user?.id) && enabled()
	}));

async function keepAnswer(userId: string | undefined, answer: MyAppearance): Promise<void> {
	if (!userId || authStore.user?.id !== userId) return;
	const { theme, custom_css, sidebar_expanded, track_popularity_flames, site, stored } = answer;
	await setQueryDataWithPersister(AppearanceQueryKeyFactory.mine(userId), {
		theme,
		custom_css,
		sidebar_expanded,
		track_popularity_flames,
		site,
		stored
	});
}

/**
 * Save the caller's appearance. Send only the fields that changed. A save
 * first cancels the account's answer still on its way, so that answer cannot
 * land after the save. `timeoutMs` sets a deadline for the request.
 */
export const createSaveAppearanceMutation = (timeoutMs?: number) => {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: (update: AppearanceUpdate) =>
				api.v3.PUT(v3('/api/v3/me/appearance'), update, { timeoutMs }),
			onMutate: async () => {
				const userId = authStore.user?.id;
				if (userId) {
					await client.cancelQueries({
						queryKey: AppearanceQueryKeyFactory.mine(userId),
						exact: true
					});
				}
				return { userId };
			},
			onSuccess: (answer, _update, context) => keepAnswer(context.userId, answer),
			effects: (_answer, _update, context) => [myAppearanceChanged(context?.userId)]
		}),
		client
	);
};

/** Move what this browser kept to the account, once; an account that holds a row keeps it. */
export const createImportAppearanceMutation = () =>
	createAppMutation(() => ({
		mutationFn: (update: AppearanceUpdate) =>
			api.v3.POST(v3('/api/v3/me/appearance/import'), update),
		onMutate: () => ({ userId: authStore.user?.id }),
		onSuccess: (answer, _update, context) => keepAnswer(context.userId, answer),
		effects: (_answer, _update, context) => [myAppearanceChanged(context?.userId)]
	}));

/** Snapshot CSS as one of the caller's named themes. */
export const createCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: (create: CssThemeCreate) =>
			api.v3.POST(v3('/api/v3/me/appearance/css-themes'), create),
		onMutate: () => ({ userId: authStore.user?.id }),
		effects: (_answer, _create, context) => [cssThemesChanged(context?.userId)]
	}));

/** What one theme update sends: the theme and the fields that change. */
export interface UpdateCssThemeVariables {
	themeId: string;
	name?: string;
	css?: string;
}

/** Rename a theme, change its sheet, or both. A field left out keeps its value. */
export const createUpdateCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ themeId, name, css }: UpdateCssThemeVariables) => {
			const update: CssThemeUpdate = {};
			if (name !== undefined) update.name = name;
			if (css !== undefined) update.css = css;
			return api.v3.PUT(
				v3('/api/v3/me/appearance/css-themes/{theme_id}', { path: { theme_id: themeId } }),
				update
			);
		},
		onMutate: () => ({ userId: authStore.user?.id }),
		effects: (_answer, _update, context) => [cssThemesChanged(context?.userId)]
	}));

/** Delete one of the caller's themes. */
export const createDeleteCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: (themeId: string) =>
			api.v3.DELETE(
				v3('/api/v3/me/appearance/css-themes/{theme_id}', { path: { theme_id: themeId } })
			),
		onMutate: () => ({ userId: authStore.user?.id }),
		effects: (_answer, _themeId, context) => [cssThemesChanged(context?.userId)]
	}));

/**
 * Apply one of the caller's themes as their CSS. The answer is their
 * appearance, kept exactly as a save's answer is.
 */
export const createApplyCssThemeMutation = () => {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: (themeId: string) =>
				api.v3.POST(
					v3('/api/v3/me/appearance/css-themes/{theme_id}/apply', {
						path: { theme_id: themeId }
					})
				),
			onMutate: async () => {
				const userId = authStore.user?.id;
				if (userId) {
					await client.cancelQueries({
						queryKey: AppearanceQueryKeyFactory.mine(userId),
						exact: true
					});
				}
				return { userId };
			},
			onSuccess: (answer, _themeId, context) => keepAnswer(context.userId, answer),
			effects: (_answer, _themeId, context) => [
				myAppearanceChanged(context?.userId),
				cssThemesChanged(context?.userId)
			]
		}),
		client
	);
};

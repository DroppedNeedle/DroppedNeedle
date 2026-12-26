// Profile-only CSS theme queries and mutations. Kept apart from
// appearance.svelte.ts so the signed-in shell (which applies saved appearance
// on Home) never pulls theme CRUD into Home's initial bundle.
import {
	createQuery,
	queryOptions,
	useQueryClient,
	type QueryClient
} from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { createAppMutation, cssThemesChanged, myAppearanceChanged } from '$lib/queries/effects';
import { AppearanceQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { customCssRefusal } from '$lib/stores/customCss.svelte';
import { keepAnswer } from './appearance.svelte';

type Schemas = components['schemas'];
export type CssTheme = Schemas['CssTheme'];
export type CssThemeSummary = Schemas['CssThemeSummary'];
export type CssThemeCreate = Schemas['CssThemeCreate'];
export type CssThemeUpdate = Schemas['CssThemeUpdate'];
export type CssThemeVisibility = Schemas['CssThemeVisibility'];
export type SharedCssThemeSummary = Schemas['SharedCssThemeSummary'];
export type CssThemeFork = Schemas['CssThemeFork'];
export type CssThemePackage = Schemas['CssThemePackage'];

export const getMyCssThemesQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: AppearanceQueryKeyFactory.cssThemes(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/appearance/css-themes'), { signal }),
		enabled: Boolean(authStore.user?.id) && enabled()
	}));

/** Themes other people on this server have shared; the caller's own shared themes are in their own list, not here. */
export const getSharedCssThemesQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: AppearanceQueryKeyFactory.sharedCssThemes(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/appearance/shared-css-themes'), { signal }),
		enabled: Boolean(authStore.user?.id) && enabled()
	}));

/** One of the caller's themes in full, for export. Never mounted as a screen query: export reads it fresh through `fetchMyCssTheme`. */
const getMyCssThemeQueryOptions = (themeId: string) =>
	queryOptions({
		queryKey: AppearanceQueryKeyFactory.cssTheme(authStore.user?.id, themeId),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/me/appearance/css-themes/{theme_id}', { path: { theme_id: themeId } }),
				{
					signal
				}
			)
	});

/** Read one of the caller's themes in full, fresh from the server, for export. */
export async function fetchMyCssTheme(
	themeId: string,
	client: QueryClient = queryClient
): Promise<CssTheme> {
	return client.fetchQuery({ ...getMyCssThemeQueryOptions(themeId), staleTime: 0 });
}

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
	visibility?: CssThemeVisibility;
}

/** Import a portable theme package as a new private theme of the caller's. The server validates the package, then applies the usual create rules. */
export const createImportCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: (pkg: CssThemePackage) =>
			api.v3.POST(v3('/api/v3/me/appearance/css-themes/import'), pkg),
		onMutate: () => ({ userId: authStore.user?.id }),
		effects: (_answer, _pkg, context) => [cssThemesChanged(context?.userId)]
	}));

/** Rename a theme, change its sheet, share it, or any of those. A field left out keeps its value. */
export const createUpdateCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ themeId, name, css, visibility }: UpdateCssThemeVariables) => {
			const update: CssThemeUpdate = {};
			if (name !== undefined) update.name = name;
			if (css !== undefined) update.css = css;
			if (visibility !== undefined) update.visibility = visibility;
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
 * appearance, kept exactly as a save's answer is; theme rows are unchanged.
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
			effects: (_answer, _themeId, context) => [myAppearanceChanged(context?.userId)]
		}),
		client
	);
};

/**
 * Apply a shared theme as the caller's CSS, through the same save as their
 * own themes: the answer is their appearance, kept exactly as a save's
 * answer is. No theme list changes, so no theme sweep runs.
 */
export const createApplySharedCssThemeMutation = () => {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: (themeId: string) =>
				api.v3.POST(
					v3('/api/v3/me/appearance/shared-css-themes/{theme_id}/apply', {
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
			effects: (_answer, _themeId, context) => [myAppearanceChanged(context?.userId)]
		}),
		client
	);
};

/** What one fork sends: the shared theme and, unless it keeps the name, the new theme's name. */
export interface ForkSharedCssThemeVariables {
	themeId: string;
	name?: string;
}

/** Fork a shared theme as a new private theme of the caller's. */
export const createForkSharedCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ themeId, name }: ForkSharedCssThemeVariables) => {
			const fork: CssThemeFork = {};
			if (name !== undefined) fork.name = name;
			return api.v3.POST(
				v3('/api/v3/me/appearance/shared-css-themes/{theme_id}/fork', {
					path: { theme_id: themeId }
				}),
				fork
			);
		},
		onMutate: () => ({ userId: authStore.user?.id }),
		effects: (_answer, _fork, context) => [cssThemesChanged(context?.userId)]
	}));

/** Domain-specific refusal wording for CSS theme error codes, or undefined. */
export function cssThemeRefusal(error: unknown): string | undefined {
	if (!(error instanceof ApiError)) return undefined;
	if (error.code === 'CSS_THEME_NAME_INVALID') {
		return 'Use 1 to 64 visible characters with no control characters.';
	}
	if (error.code === 'CSS_THEME_NAME_TAKEN') {
		return 'You already have a theme with that name.';
	}
	if (error.code === 'CSS_THEME_LIMIT_REACHED') {
		return 'You already have 50 CSS themes. Delete one first.';
	}
	if (error.code === 'CSS_THEME_EMPTY') {
		return 'Your CSS is empty, so there is nothing to save as a theme.';
	}
	if (error.code === 'CSS_THEME_NOT_FOUND') {
		return 'That theme is not there any more.';
	}
	if (error.code === 'CSS_THEME_DISABLED') {
		return 'An admin has disabled that theme, so it cannot be shared again.';
	}
	if (error.code === 'CSS_THEME_PACKAGE_INVALID') {
		const field =
			error.details && typeof error.details === 'object'
				? (error.details as { field?: unknown }).field
				: undefined;
		if (field === 'schema_version') {
			return 'That CSS theme package uses a schema version this server does not understand.';
		}
		if (field === 'content_hash') {
			return "That CSS theme package's content hash does not match its CSS.";
		}
		if (field === 'id') {
			return 'That CSS theme package has no source theme id.';
		}
		if (field === 'revision') {
			return 'That CSS theme package has an invalid revision.';
		}
		return 'That CSS theme package is not valid.';
	}
	if (error.code.startsWith('CUSTOM_CSS_')) {
		return customCssRefusal(error);
	}
	return undefined;
}

/** A theme refusal worded for the screen, in a name field, dialog, or toast. */
export function cssThemeError(error: unknown): string {
	const specific = cssThemeRefusal(error);
	if (specific) return specific;
	if (error instanceof ApiError && error.message) return error.message;
	return 'Could not save the CSS theme. Try again.';
}

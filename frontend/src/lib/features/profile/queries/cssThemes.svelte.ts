// Profile-only CSS theme queries and mutations. Kept apart from
// appearance.svelte.ts so the signed-in shell (which applies saved appearance
// on Home) never pulls theme CRUD into Home's initial bundle.
import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { createAppMutation, cssThemesChanged, myAppearanceChanged } from '$lib/queries/effects';
import { AppearanceQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';
import { customCssSaveError } from '$lib/stores/customCss.svelte';
import { keepAnswer } from './appearance.svelte';

type Schemas = components['schemas'];
export type CssTheme = Schemas['CssTheme'];
export type CssThemeSummary = Schemas['CssThemeSummary'];
export type CssThemeCreate = Schemas['CssThemeCreate'];
export type CssThemeUpdate = Schemas['CssThemeUpdate'];

export const getMyCssThemesQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: AppearanceQueryKeyFactory.cssThemes(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/appearance/css-themes'), { signal }),
		enabled: Boolean(authStore.user?.id) && enabled()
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

/** A theme refusal worded for the screen, in a name field, dialog, or toast. */
export function cssThemeError(error: unknown): string {
	if (error instanceof ApiError) {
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
		if (error.code.startsWith('CUSTOM_CSS_')) {
			return customCssSaveError(error);
		}
		return error.message || 'Could not save the CSS theme. Try again.';
	}
	return 'Could not save the CSS theme. Try again.';
}

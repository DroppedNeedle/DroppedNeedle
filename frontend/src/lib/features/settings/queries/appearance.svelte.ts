// The site's CSS section, one person's custom CSS summary, and the shared
// CSS themes an admin moderates.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { AppearanceQueryKeyFactory } from '$lib/queries/featureKeys';
import {
	adminCssThemesChanged,
	createAppMutation,
	siteAppearanceChanged,
	userCustomCssChanged
} from '$lib/queries/effects';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';

type Schemas = components['schemas'];
export type SiteAppearanceSettings = Schemas['Appearance'];
export type CustomCssSummary = Schemas['CustomCssSummary'];
export type AdminCssThemeSummary = Schemas['AdminCssThemeSummary'];
export type AdminCssTheme = Schemas['AdminCssTheme'];

export const getSiteAppearanceQuery = () =>
	createQuery(() => ({
		queryKey: AppearanceQueryKeyFactory.site(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/settings/appearance'), { signal })
	}));

export const createSaveSiteAppearanceMutation = () =>
	createAppMutation(() => ({
		mutationFn: (settings: SiteAppearanceSettings) =>
			api.v3.PUT(v3('/api/v3/settings/appearance'), settings),
		onSuccess: (saved) => setQueryDataWithPersister(AppearanceQueryKeyFactory.site(), saved),
		effects: () => [siteAppearanceChanged()]
	}));

export const getUserCustomCssQuery = (accountId: () => string) =>
	createQuery(() => ({
		queryKey: AppearanceQueryKeyFactory.userCustomCss(accountId()),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/admin/users/{id}/custom-css', { path: { id: accountId() } }), {
				signal
			})
	}));

/** Every shared CSS theme, disabled ones included. Private themes never appear. */
export const getAdminCssThemesQuery = () =>
	createQuery(() => ({
		queryKey: AppearanceQueryKeyFactory.adminCssThemes(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/admin/css-themes'), { signal })
	}));

/** One shared theme in full, for review, while `themeId()` names one. */
export const getAdminCssThemeQuery = (themeId: () => string | null) =>
	createQuery(() => {
		const id = themeId();
		return {
			queryKey: AppearanceQueryKeyFactory.adminCssTheme(id ?? ''),
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/admin/css-themes/{theme_id}', { path: { theme_id: id ?? '' } }), {
					signal
				}),
			enabled: Boolean(id)
		};
	});

/** Disable a shared theme. Nobody's current CSS or saves change. */
export const createDisableAdminCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: (themeId: string) =>
			api.v3.POST(
				v3('/api/v3/admin/css-themes/{theme_id}/disable', { path: { theme_id: themeId } })
			),
		onMutate: () => ({ userId: authStore.user?.id }),
		onSuccess: (answer, themeId) =>
			setQueryDataWithPersister(AppearanceQueryKeyFactory.adminCssTheme(themeId), answer),
		effects: (_answer, _themeId, context) => [adminCssThemesChanged(context?.userId)]
	}));

/** Re-enable a disabled shared theme. Nobody's current CSS or saves change. */
export const createEnableAdminCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: (themeId: string) =>
			api.v3.POST(
				v3('/api/v3/admin/css-themes/{theme_id}/enable', { path: { theme_id: themeId } })
			),
		onMutate: () => ({ userId: authStore.user?.id }),
		onSuccess: (answer, themeId) =>
			setQueryDataWithPersister(AppearanceQueryKeyFactory.adminCssTheme(themeId), answer),
		effects: (_answer, _themeId, context) => [adminCssThemesChanged(context?.userId)]
	}));

/** Delete a shared theme. Nobody's current CSS or saves change. */
export const createDeleteAdminCssThemeMutation = () =>
	createAppMutation(() => ({
		mutationFn: (themeId: string) =>
			api.v3.DELETE(v3('/api/v3/admin/css-themes/{theme_id}', { path: { theme_id: themeId } })),
		onMutate: () => ({ userId: authStore.user?.id }),
		effects: (_answer, _themeId, context) => [adminCssThemesChanged(context?.userId)]
	}));

/** An admin theme refusal worded for the screen. */
export function adminCssThemeError(error: unknown): string {
	if (error instanceof ApiError) {
		if (error.code === 'CSS_THEME_NOT_FOUND') return 'That theme is not there any more.';
		return error.message || 'Could not moderate that CSS theme. Try again.';
	}
	return 'Could not moderate that CSS theme. Try again.';
}

export const createTurnOffUserCustomCssMutation = () =>
	createAppMutation(() => ({
		mutationFn: (accountId: string) =>
			api.v3.POST(v3('/api/v3/admin/users/{id}/custom-css/turn-off', { path: { id: accountId } })),
		onSuccess: (summary, accountId) =>
			setQueryDataWithPersister(AppearanceQueryKeyFactory.userCustomCss(accountId), summary),
		effects: (_summary, accountId) => [userCustomCssChanged(accountId)]
	}));

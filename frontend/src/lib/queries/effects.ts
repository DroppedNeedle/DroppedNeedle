/**
 * Centralized TanStack Query invalidation registry.
 *
 * Every `createAppMutation` declares named effects from here (`() => []` when
 * nothing cached changes); no other module invalidates queries directly.
 * Import key factories from `$lib/queries/featureKeys` (or dedicated key
 * factories) rather than feature hook modules to keep dependency boundaries
 * clean. Prefer narrow scoped keys over `.all()` / `everyScope` sweeps, and
 * preserve 7-day IndexedDB stale-while-revalidate by default (set `dropSaved:
 * true` on a `Sweep` only when a stale paint would be actively wrong, which
 * passes `removePersisted: true` to `invalidateQueriesWithPersister`).
 */
import {
	type Accessor,
	type CreateMutationOptions,
	createMutation,
	type DefaultError,
	type Query,
	type QueryClient
} from '@tanstack/svelte-query';

import { invalidateQueriesWithPersister } from '$lib/queries/QueryClient';
import { everyScope } from '$lib/queries/keys';
import { toastStore } from '$lib/stores/toast';
import { ACQUIRE_EFFECTS } from './effects/acquireEffects';
import { DISCOVER_AND_PLAYLIST_EFFECTS } from './effects/discoverAndPlaylistEffects';
import { LIBRARY_EFFECTS } from './effects/libraryEffects';
import {
	isFavoritesListQuery,
	isHistoryListQuery,
	isRatingListQuery
} from './effects/listPredicates';
import { LISTENING_EFFECTS } from './effects/listeningEffects';
import type { Sweep } from './effects/shared';
import { SHELL_AND_ADMIN_EFFECTS } from './effects/shellAndAdminEffects';

export type { Sweep };

/** A named fact about what changed, and the cached areas it refreshes. */
export interface Effect {
	readonly name: keyof typeof EFFECTS;
	readonly sweeps: readonly Sweep[];
}

/**
 * What can change, and what each change refreshes. Mutations and server
 * events name a fact here instead of listing keys themselves.
 */
export const EFFECTS = {
	...LISTENING_EFFECTS,
	...LIBRARY_EFFECTS,
	...ACQUIRE_EFFECTS,
	...DISCOVER_AND_PLAYLIST_EFFECTS,
	...SHELL_AND_ADMIN_EFFECTS
};

type Facts = typeof EFFECTS;

function fact<N extends keyof Facts>(name: N) {
	return (...args: Parameters<Facts[N]>): Effect => ({
		name,
		sweeps: (EFFECTS[name] as (...a: Parameters<Facts[N]>) => Sweep[])(...args)
	});
}

export const catalogChanged = fact('catalogChanged');
export const audioHealthChanged = fact('audioHealthChanged');
export const libraryActivityChanged = fact('libraryActivityChanged');
export const libraryOperationsChanged = fact('libraryOperationsChanged');
export const localChanged = fact('localChanged');
export const downloadsChanged = fact('downloadsChanged');
export const requestsChanged = fact('requestsChanged');
export const downloadRequestsChanged = fact('downloadRequestsChanged');
export const searchJobChanged = fact('searchJobChanged');
export const searchJobsChanged = fact('searchJobsChanged');
export const dropImportsChanged = fact('dropImportsChanged');
export const playlistsChanged = fact('playlistsChanged');
export const jamChanged = fact('jamChanged');
export const newReleasesChanged = fact('newReleasesChanged');
export const concertsChanged = fact('concertsChanged');
export const wantedChanged = fact('wantedChanged');
export const recommendationsChanged = fact('recommendationsChanged');
export const tuningsChanged = fact('tuningsChanged');
export const laterChanged = fact('laterChanged');
export const statedArtistsChanged = fact('statedArtistsChanged');
export const pickHeard = fact('pickHeard');
export const discoverPrefsChanged = fact('discoverPrefsChanged');
export const discoverPoolReady = fact('discoverPoolReady');
export const artistDuplicatesChanged = fact('artistDuplicatesChanged');
export const usersChanged = fact('usersChanged');
export const authProvidersChanged = fact('authProvidersChanged');
export const userImportCandidatesChanged = fact('userImportCandidatesChanged');
export const userQuotaChanged = fact('userQuotaChanged');
export const albumReread = fact('albumReread');
export const albumHeaderChanged = fact('albumHeaderChanged');
export const albumCoverRefreshed = fact('albumCoverRefreshed');
export const appPasswordsChanged = fact('appPasswordsChanged');
export const sharesChanged = fact('sharesChanged');
export const appPasswordRosterChanged = fact('appPasswordRosterChanged');
export const connectAppsSettingsChanged = fact('connectAppsSettingsChanged');
export const appConnectSettingsChanged = fact('appConnectSettingsChanged');
export const myConnectAppsChanged = fact('myConnectAppsChanged');
export const myAppearanceChanged = fact('myAppearanceChanged');
export const cssThemesChanged = fact('cssThemesChanged');
export const adminCssThemesChanged = fact('adminCssThemesChanged');
export const siteAppearanceChanged = fact('siteAppearanceChanged');
export const userCustomCssChanged = fact('userCustomCssChanged');
export const connectionsChanged = fact('connectionsChanged');
export const sonosSettingsChanged = fact('sonosSettingsChanged');
export const myScrobbleServersChanged = fact('myScrobbleServersChanged');
export const scrobbleServersChanged = fact('scrobbleServersChanged');
export const sourcePlaylistsChanged = fact('sourcePlaylistsChanged');
export const spotifyPlaylistsChanged = fact('spotifyPlaylistsChanged');
export const playlistSyncChanged = fact('playlistSyncChanged');
export const playlistSyncApprovalsChanged = fact('playlistSyncApprovalsChanged');
export const discoverHomeChanged = fact('discoverHomeChanged');
export const discoverHistoryForgotten = fact('discoverHistoryForgotten');
export const listeningHistoryChanged = fact('listeningHistoryChanged');
export const recommendationSourcesChanged = fact('recommendationSourcesChanged');
export const discoveryBatchesChanged = fact('discoveryBatchesChanged');
export const discoveryBatchChanged = fact('discoveryBatchChanged');
export const libraryCountsChanged = fact('libraryCountsChanged');
export const downloadReadinessChanged = fact('downloadReadinessChanged');
export const slskdSettingsChanged = fact('slskdSettingsChanged');
export const usenetSettingsChanged = fact('usenetSettingsChanged');
export const deemixSettingsChanged = fact('deemixSettingsChanged');
export const sourcePriorityChanged = fact('sourcePriorityChanged');
export const downloadPolicyChanged = fact('downloadPolicyChanged');
export const wantedSettingsChanged = fact('wantedSettingsChanged');
export const importFolderChanged = fact('importFolderChanged');
export const soundAnalysisChanged = fact('soundAnalysisChanged');
export const soundClockChanged = fact('soundClockChanged');
export const anyDownloadChanged = fact('anyDownloadChanged');
export const anyRequestChanged = fact('anyRequestChanged');
export const albumStatusChanged = fact('albumStatusChanged');
export const libraryChanged = fact('libraryChanged');
export const libraryPlacesChanged = fact('libraryPlacesChanged');
export const libraryAdminActed = fact('libraryAdminActed');
export const libraryModeChanged = fact('libraryModeChanged');
export const quarantineChanged = fact('quarantineChanged');
export const upgradesChanged = fact('upgradesChanged');
export const autoDownloadApprovalsChanged = fact('autoDownloadApprovalsChanged');
export const pendingApprovalsChanged = fact('pendingApprovalsChanged');
export const requestApprovalsChanged = fact('requestApprovalsChanged');
export const followedArtistsChanged = fact('followedArtistsChanged');
export const contributionsChanged = fact('contributionsChanged');
export const contributionChanged = fact('contributionChanged');
export const anyWantedChanged = fact('anyWantedChanged');
export const scanScheduleChanged = fact('scanScheduleChanged');
export const albumLocalCopyChanged = fact('albumLocalCopyChanged');
export const albumRemovalsChanged = fact('albumRemovalsChanged');
export const libraryPoliciesChanged = fact('libraryPoliciesChanged');
export const anyLibraryActivityChanged = fact('anyLibraryActivityChanged');
export const repairsChanged = fact('repairsChanged');
export const reviewsChanged = fact('reviewsChanged');
export const retagPairsChanged = fact('retagPairsChanged');
export const searchResultsChanged = fact('searchResultsChanged');
export const recycleBinChanged = fact('recycleBinChanged');
export const recycleBinStatusChanged = fact('recycleBinStatusChanged');
export const recycleBinFolderChanged = fact('recycleBinFolderChanged');
export const libraryPlacementChanged = fact('libraryPlacementChanged');
export const lidarrSettingsChanged = fact('lidarrSettingsChanged');
export const lidarrCandidatesChanged = fact('lidarrCandidatesChanged');
export const anyFollowChanged = fact('anyFollowChanged');
export const homeChanged = fact('homeChanged');
export const layoutChanged = fact('layoutChanged');
export const personalizationChanged = fact('personalizationChanged');
export const cardsChanged = fact('cardsChanged');
export const houseCardsChanged = fact('houseCardsChanged');
export const cardStateChanged = fact('cardStateChanged');
export const cardFeedsChanged = fact('cardFeedsChanged');
export const playlistListChanged = fact('playlistListChanged');
export const playlistFoldersChanged = fact('playlistFoldersChanged');
export const playlistRotationChanged = fact('playlistRotationChanged');
export const smartPlaylistChanged = fact('smartPlaylistChanged');
export const smartPlaylistRemoved = fact('smartPlaylistRemoved');
export const playlistChanged = fact('playlistChanged');
export const playlistRequestStatesChanged = fact('playlistRequestStatesChanged');
export const playlistDetailsChanged = fact('playlistDetailsChanged');
export const pluginsChanged = fact('pluginsChanged');
export const pluginFilesChanged = fact('pluginFilesChanged');
export const profileChanged = fact('profileChanged');
export const notificationSettingsSaved = fact('notificationSettingsSaved');
export const adminNotificationsChanged = fact('adminNotificationsChanged');
export const myNotificationsChanged = fact('myNotificationsChanged');
export const ratingsChanged = fact('ratingsChanged');
export const ratingSharingChanged = fact('ratingSharingChanged');
export const playbackRecorded = fact('playbackRecorded');
export const albumMatchesChanged = fact('albumMatchesChanged');
export const remoteSourceChanged = fact('remoteSourceChanged');
export const anyLibraryChanged = fact('anyLibraryChanged');
export const personalMixApprovalsChanged = fact('personalMixApprovalsChanged');
export const sessionsChanged = fact('sessionsChanged');
export const apiKeysChanged = fact('apiKeysChanged');
export const backupsChanged = fact('backupsChanged');
export const cacheStatsChanged = fact('cacheStatsChanged');
export const unheldPreviewChanged = fact('unheldPreviewChanged');
export const anyArtistChanged = fact('anyArtistChanged');
export const lyricsChanged = fact('lyricsChanged');
export const albumVideoChanged = fact('albumVideoChanged');
export const anyDiscoverChanged = fact('anyDiscoverChanged');
export const editionChanged = fact('editionChanged');
export const albumGroupChanged = fact('albumGroupChanged');
export const editionPlansChanged = fact('editionPlansChanged');
export const albumHistoryChanged = fact('albumHistoryChanged');
export const favoritesChanged = fact('favoritesChanged');
export const downloadTaskListChanged = fact('downloadTaskListChanged');
export const downloadActivityChanged = fact('downloadActivityChanged');
export const heldFilesChanged = fact('heldFilesChanged');
export const integrationStatusChanged = fact('integrationStatusChanged');
export const albumCopiesChanged = fact('albumCopiesChanged');
export const albumCopiesStale = fact('albumCopiesStale');
export const artistChanged = fact('artistChanged');
export const artistLinkChanged = fact('artistLinkChanged');
export const playlistSourcesDropped = fact('playlistSourcesDropped');
export const discoverRadioChanged = fact('discoverRadioChanged');
export const yearReviewListensChanged = fact('yearReviewListensChanged');

export interface ApplyEffectsOptions {
	/** Skip invalidating queries already updated at or after this epoch ms timestamp. */
	updatedBefore?: number;
}

function filterFor(sweep: Sweep, updatedBefore?: number) {
	const base =
		'everyScope' in sweep
			? {
					...everyScope(...sweep.everyScope),
					...(sweep.mark ? { refetchType: 'none' as const } : {})
				}
			: {
					queryKey: sweep.key,
					...(sweep.exact ? { exact: true } : {}),
					...(sweep.mark ? { refetchType: 'none' as const } : {}),
					...(sweep.favoritesLists ? { predicate: isFavoritesListQuery } : {}),
					...(sweep.ratingLists ? { predicate: isRatingListQuery } : {}),
					...(sweep.historyLists ? { predicate: isHistoryListQuery } : {})
				};
	if (updatedBefore === undefined) return base;
	const prevPredicate = 'predicate' in base ? base.predicate : undefined;
	return {
		...base,
		predicate: (query: Query) => {
			if (prevPredicate && !prevPredicate(query)) return false;
			const updatedAt = query.state?.dataUpdatedAt;
			return typeof updatedAt !== 'number' || updatedAt < updatedBefore;
		}
	};
}

function sweepIdentity(sweep: Sweep): string {
	if ('everyScope' in sweep) {
		return JSON.stringify({ everyScope: sweep.everyScope });
	}
	return JSON.stringify({
		key: sweep.key,
		...(sweep.exact ? { exact: true } : {}),
		...(sweep.favoritesLists ? { favoritesLists: true } : {}),
		...(sweep.ratingLists ? { ratingLists: true } : {}),
		...(sweep.historyLists ? { historyLists: true } : {})
	});
}

function mergeSweeps(prev: Sweep, next: Sweep): Sweep {
	const dropSaved = prev.dropSaved === true || next.dropSaved === true;
	const mark = prev.mark === true && next.mark === true;
	if ('everyScope' in next) {
		return {
			everyScope: next.everyScope,
			...(mark ? { mark: true } : {}),
			...(dropSaved ? { dropSaved: true } : {})
		};
	}
	return {
		key: next.key,
		...(next.exact ? { exact: true } : {}),
		...(next.favoritesLists ? { favoritesLists: true } : {}),
		...(next.ratingLists ? { ratingLists: true } : {}),
		...(next.historyLists ? { historyLists: true } : {}),
		...(mark ? { mark: true } : {}),
		...(dropSaved ? { dropSaved: true } : {})
	};
}

/**
 * Refreshes every area the given facts sweep, each area once, in `client`
 * when one is given (a page's own client from context), else the app's.
 * Collapses a `mark: true` sweep into an active sweep for the same target.
 */
export async function applyEffectsIn(
	client: QueryClient | undefined,
	effects: readonly Effect[],
	options?: ApplyEffectsOptions
): Promise<void> {
	const sweeps = new Map<string, Sweep>();
	for (const { sweeps: list } of effects) {
		for (const sweep of list) {
			const id = sweepIdentity(sweep);
			const prev = sweeps.get(id);
			sweeps.set(id, prev ? mergeSweeps(prev, sweep) : sweep);
		}
	}
	await Promise.all(
		[...sweeps.values()].map((sweep) => {
			const dropSaved = sweep.dropSaved === true;
			const filter = filterFor(sweep, options?.updatedBefore);
			if (!client && !dropSaved) return invalidateQueriesWithPersister(filter);
			return invalidateQueriesWithPersister(filter, undefined, {
				...(client ? { client } : {}),
				...(dropSaved ? { removePersisted: true } : {}),
				...(dropSaved && 'everyScope' in sweep
					? { persistedPredicate: everyScope(...sweep.everyScope).predicate }
					: {})
			});
		})
	);
}

/** Refreshes every area the given facts sweep, each area once. */
export function applyEffects(...effects: Effect[]): Promise<void> {
	return applyEffectsIn(undefined, effects);
}

/** A mutation's options, plus what a success changes. */
export type AppMutationOptions<TData, TError, TVariables, TOnMutateResult> = CreateMutationOptions<
	TData,
	TError,
	TVariables,
	TOnMutateResult
> & {
	/**
	 * The facts a success makes true, applied after `onSuccess`. A mutation
	 * that changes nothing cached says so with an empty list.
	 */
	effects: (data: TData, variables: TVariables, onMutateResult: TOnMutateResult) => Effect[];
	/**
	 * Default error toast fallback passed to `toastStore.fromError` when the
	 * mutation fails and no custom `onError` handler is provided.
	 */
	errorFallback?: string | ((variables: TVariables) => string);
};

/** Resolves `AppMutationOptions` into `CreateMutationOptions` with effects and `errorFallback`. */
export function buildAppMutationOptions<TData, TError, TVariables, TOnMutateResult>(
	options: AppMutationOptions<TData, TError, TVariables, TOnMutateResult>,
	client?: QueryClient
): CreateMutationOptions<TData, TError, TVariables, TOnMutateResult> {
	const { effects, errorFallback, onSuccess, onError, ...rest } = options;
	return {
		...rest,
		onSuccess: async (data, variables, onMutateResult, context) => {
			await onSuccess?.(data, variables, onMutateResult, context);
			// A refresh that fails leaves the change itself done.
			await applyEffectsIn(client, effects(data, variables, onMutateResult)).catch(
				(error: unknown) => console.error('Refreshing after a change failed', error)
			);
		},
		...(onError
			? { onError }
			: errorFallback
				? {
						onError: (error: TError, variables: TVariables) => {
							const fallback =
								typeof errorFallback === 'function' ? errorFallback(variables) : errorFallback;
							toastStore.fromError(error, fallback);
						}
					}
				: {})
	};
}

/**
 * A mutation that declares what it changes. On success it runs `onSuccess`,
 * then refreshes what `effects` names, in `client` when one is given.
 */
export function createAppMutation<
	TData = unknown,
	TError = DefaultError,
	TVariables = void,
	TOnMutateResult = unknown
>(
	options: Accessor<AppMutationOptions<TData, TError, TVariables, TOnMutateResult>>,
	client?: QueryClient
) {
	return createMutation<TData, TError, TVariables, TOnMutateResult>(
		() => buildAppMutationOptions(options(), client),
		client ? () => client : undefined
	);
}

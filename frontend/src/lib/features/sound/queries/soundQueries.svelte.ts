import { createQuery, keepPreviousData } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { getApiUrl } from '$lib/api/api-utils';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import {
	libraryAlbumBlockQueryOptions,
	libraryTrackBlockQueryOptions
} from '$lib/features/library/queries/LibraryQueries.svelte';
import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
import { createAppMutation, playlistListChanged } from '$lib/queries/effects';
import { SoundQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';

export type SoundStatusResponse = components['schemas']['SoundStatusResponse'];
export type SoundStatusState = components['schemas']['SoundStatusState'];
export type SoundViewScope = components['schemas']['SoundViewScope'];
export type SoundMapResponse = components['schemas']['SoundMapResponse'];
export type SoundMapRegion = components['schemas']['SoundMapRegion'];
export type SoundMapAlbumDetail = components['schemas']['SoundMapAlbumDetail'];
export type SoundMapAlbumTrackPoint = components['schemas']['SoundMapAlbumTrackPoint'];
export type SoundMapAlbumTracksResponse = components['schemas']['SoundMapAlbumTracksResponse'];
export type SoundTrackItem = components['schemas']['SoundTrackItem'];
export type JourneyResponse = components['schemas']['JourneyResponse'];
export type JourneyStepItem = components['schemas']['JourneyStepItem'];
export type JourneyBias = components['schemas']['JourneyBias'];
export type LockedJourneyHop = components['schemas']['LockedJourneyHop'];
export type RerollHopResponse = components['schemas']['RerollHopResponse'];
export type AlchemyNovelty = components['schemas']['AlchemyNovelty'];
export type AlchemyRequest = components['schemas']['AlchemyRequest'];
export type AlchemyTrackItem = components['schemas']['AlchemyTrackItem'];
export type AlchemyResponse = components['schemas']['AlchemyResponse'];
export type SoundClockResponse = components['schemas']['SoundClockResponse'];
export type SoundClockSlotView = components['schemas']['SoundClockSlotView'];
export type ClockTimeMixView = components['schemas']['ClockTimeMixView'];
export type ClockMixTrackView = components['schemas']['ClockMixTrackView'];
export type ClockRightNowResponse = components['schemas']['ClockRightNowResponse'];
export type TasteDriftResponse = components['schemas']['TasteDriftResponse'];
export type TasteDriftEra = components['schemas']['TasteDriftEra'];
export type ClockStatus = components['schemas']['ClockStatus'];
export type TimeSlot = components['schemas']['TimeSlot'];
export type SoundTagsResponse = components['schemas']['SoundTagsResponse'];
export type SoundTagSummary = components['schemas']['SoundTagSummary'];
export type SoundTagTracksResponse = components['schemas']['SoundTagTracksResponse'];
export type SoundTaggedTrackItem = components['schemas']['SoundTaggedTrackItem'];
export type CuratedSoundTag = components['schemas']['CuratedSoundTag'];
export type SimilarAlbumsByEarResponse = components['schemas']['SimilarAlbumsByEarResponse'];
export type SimilarAlbumByEarItem = components['schemas']['SimilarAlbumByEarItem'];
export type TrackInputV3 = components['schemas']['TrackInput'];

const INDEXING_POLL_MS = 5_000;

const retryNonClientErrors = (count: number, error: unknown) =>
	!(error instanceof ApiError && error.status < 500) && count < 2;

const userId = () => authStore.user?.id;

/** Sound engine readiness and counts; polls gently while indexing is running. */
export const getSoundStatusQuery = (getEnabled: Getter<boolean> = () => true) =>
	createQuery(() => ({
		enabled: getEnabled() && Boolean(userId()),
		queryKey: SoundQueryKeyFactory.status(userId()),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/sound/status'), { signal }),
		refetchInterval: (query) => (query.state.data?.is_indexing ? INDEXING_POLL_MS : false),
		retry: retryNonClientErrors
	}));

/** 2D Sound Map projection for the caller's library or whole server. */
export const getSoundMapQuery = (
	getView: Getter<SoundViewScope>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const view = getView();
		return {
			enabled: getEnabled() && Boolean(userId()),
			queryKey: SoundQueryKeyFactory.map(userId(), view),
			queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/sound/map', { query: { view } }), { signal }),
			placeholderData: keepPreviousData,
			retry: retryNonClientErrors
		};
	});

/** 2D local track constellation around one mapped album sleeve. */
export const getSoundMapAlbumTracksQuery = (
	getAlbumId: Getter<string>,
	getView: Getter<SoundViewScope>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const albumId = getAlbumId().trim();
		const view = getView();
		return {
			enabled: getEnabled() && Boolean(albumId) && Boolean(userId()),
			queryKey: SoundQueryKeyFactory.mapAlbumTracks(userId(), albumId, view),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/sound/map/album/{id}/tracks', { path: { id: albumId }, query: { view } }),
					{ signal }
				),
			retry: retryNonClientErrors
		};
	});

/** Inspect metadata for 1 to 20 album points on the 2D Sound Map (pure read). */
export const createInspectSoundMapMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (vars: { albumIds: string[]; view: SoundViewScope }) =>
			api.v3.POST(v3('/api/v3/sound/map/inspect'), {
				album_ids: vars.albumIds.slice(0, 20),
				view: vars.view
			})
	}));

/** Gather playable, skip-filtered tracks from 1 to 500 lassoed map albums (pure read). */
export const createFetchSoundMapTracksMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (vars: {
			albumIds: string[];
			view: SoundViewScope;
			limit?: number;
			shuffle?: boolean;
		}) =>
			api.v3.POST(v3('/api/v3/sound/map/tracks'), {
				album_ids: vars.albumIds.slice(0, 500),
				view: vars.view,
				limit: vars.limit ?? 50,
				shuffle: vars.shuffle ?? false
			})
	}));

/** Build a sculptable A-to-B sonic journey between analysed local tracks (pure read). */
export const createBuildSoundJourneyMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (vars: {
			fromTrackId: string;
			toTrackId: string;
			steps: number;
			view: SoundViewScope;
			viaTrackId?: string | null;
			lockedHops?: LockedJourneyHop[];
			bannedTrackIds?: string[];
			bias?: JourneyBias | null;
		}) =>
			api.v3.POST(v3('/api/v3/sound/journey'), {
				from_track_id: vars.fromTrackId,
				to_track_id: vars.toTrackId,
				steps: vars.steps,
				view: vars.view,
				...(vars.viaTrackId ? { via_track_id: vars.viaTrackId } : {}),
				...(vars.lockedHops && vars.lockedHops.length > 0 ? { locked_hops: vars.lockedHops } : {}),
				...(vars.bannedTrackIds && vars.bannedTrackIds.length > 0
					? { banned_track_ids: vars.bannedTrackIds.slice(0, 200) }
					: {}),
				...(vars.bias && vars.bias !== 'smoothest' ? { bias: vars.bias } : {})
			})
	}));

/** Swap a single interior hop in a Sculptable Journey with loudness continuity (pure read). */
export const createRerollJourneyHopMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (vars: {
			prevTrackId: string;
			nextTrackId: string;
			bannedTrackIds: string[];
			view: SoundViewScope;
		}) =>
			api.v3.POST(v3('/api/v3/sound/journey/reroll-hop'), {
				prev_track_id: vars.prevTrackId,
				next_track_id: vars.nextTrackId,
				banned_track_ids: vars.bannedTrackIds.slice(0, 200),
				view: vars.view
			})
	}));

/** 3-slot Sound Alchemy vector mixer (`A + w_b*B - w_c*C`, pure read). */
export const createSoundAlchemyMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (vars: {
			seedATrackId: string;
			seedBTrackId?: string | null;
			seedBWeight?: number;
			avoidCTrackId?: string | null;
			avoidCWeight?: number;
			novelty?: AlchemyNovelty;
			limit?: number;
			view?: SoundViewScope;
		}) =>
			api.v3.POST(v3('/api/v3/sound/alchemy'), {
				seed_a_track_id: vars.seedATrackId,
				seed_b_track_id: vars.seedBTrackId ?? null,
				seed_b_weight: vars.seedBTrackId ? (vars.seedBWeight ?? 0.7) : null,
				avoid_c_track_id: vars.avoidCTrackId ?? null,
				avoid_c_weight: vars.avoidCTrackId ? (vars.avoidCWeight ?? 0.6) : null,
				novelty: vars.novelty ?? 'balanced',
				limit: vars.limit ?? 20,
				view: vars.view ?? 'mine'
			})
	}));

/** Caller's strictly private 24h Listening Clock and Time-of-Day mixes. */
export const getSoundClockQuery = (
	getTz: Getter<string | null | undefined>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const tz = getTz()?.trim() || undefined;
		return {
			enabled: getEnabled() && Boolean(userId()),
			queryKey: SoundQueryKeyFactory.clock(userId(), tz ?? null),
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/sound/clock', tz ? { query: { tz } } : {}), { signal }),
			retry: retryNonClientErrors
		};
	});

/** Strictly private quarterly taste-drift eras projected onto the 2D Sound Map (`S2-5`). */
export const getSoundTasteDriftQuery = (
	getTz: Getter<string | null | undefined>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const tz = getTz()?.trim() || undefined;
		return {
			enabled: getEnabled() && Boolean(userId()),
			queryKey: SoundQueryKeyFactory.clockDrift(userId(), tz ?? null),
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/sound/clock/drift', tz ? { query: { tz } } : {}), { signal }),
			retry: retryNonClientErrors
		};
	});

/** Continuous circadian radio anchored on caller's exact current local hour (`S2-5`, pure read). */
export const createClockRightNowMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (vars: { tz?: string | null; limit?: number } = {}) =>
			api.v3.POST(v3('/api/v3/sound/clock/right-now'), {
				...(vars.tz ? { tz: vars.tz } : {}),
				...(vars.limit ? { limit: vars.limit } : {})
			})
	}));

/** Live co-occurrence counts across the 14 curated sound tags. */
export const getSoundTagsQuery = (
	getView: Getter<SoundViewScope>,
	getSelected: Getter<CuratedSoundTag[]>,
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const view = getView();
		const selected = getSelected();
		const selectedCsv = selected.length > 0 ? selected.join(',') : undefined;
		return {
			enabled: getEnabled() && Boolean(userId()),
			queryKey: SoundQueryKeyFactory.tags(userId(), view, selected),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/sound/tags', {
						query: { view, ...(selectedCsv ? { selected: selectedCsv } : {}) }
					}),
					{ signal }
				),
			placeholderData: keepPreviousData,
			retry: retryNonClientErrors
		};
	});

/** Playable tracks matching 1 to 3 curated sound tags, ranked by calibrated lift. */
export const getSoundTagTracksQuery = (
	getTags: Getter<CuratedSoundTag[]>,
	getView: Getter<SoundViewScope>,
	getEnabled: Getter<boolean> = () => true,
	limit = 60
) =>
	createQuery(() => {
		const tags = getTags();
		const view = getView();
		return {
			enabled: getEnabled() && tags.length > 0 && Boolean(userId()),
			queryKey: SoundQueryKeyFactory.tagTracks(userId(), tags, view, limit),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/sound/tags/tracks', {
						query: { tags: tags.join(','), view, limit }
					}),
					{ signal }
				),
			placeholderData: keepPreviousData,
			retry: retryNonClientErrors
		};
	});

/** Acoustically similar albums by ear (works for matched and unmatched local albums). */
export const getSimilarAlbumsByEarQuery = (
	getAlbumId: Getter<string>,
	getView: Getter<SoundViewScope> = () => 'mine',
	getEnabled: Getter<boolean> = () => true,
	limit = 10
) =>
	createQuery(() => {
		const albumId = getAlbumId().trim();
		const view = getView();
		return {
			enabled: getEnabled() && Boolean(albumId) && Boolean(userId()),
			queryKey: SoundQueryKeyFactory.similarAlbums(userId(), albumId, view),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/library/albums/{id}/similar-by-ear', {
						path: { id: albumId },
						query: { view, limit }
					}),
					{ signal }
				),
			retry: retryNonClientErrors
		};
	});

/** Search local library tracks for Sonic Journeys pickers; nothing under two letters. */
export const getSoundTrackSearchQuery = (
	getText: Getter<string>,
	getView: Getter<SoundViewScope>
) =>
	createQuery(() => {
		const q = getText().trim();
		const view = getView();
		return {
			...libraryTrackBlockQueryOptions(
				userId(),
				{ limit: 12, q, ...(view === 'server' ? { view: 'server' } : {}) },
				0
			),
			enabled: q.length >= 2 && Boolean(userId())
		};
	});

/** Search local library albums for the 2D Sound Map quick-jump; nothing under two letters. */
export const getSoundAlbumSearchQuery = (
	getText: Getter<string>,
	getView: Getter<SoundViewScope>
) =>
	createQuery(() => {
		const q = getText().trim();
		const view = getView();
		return {
			...libraryAlbumBlockQueryOptions(
				userId(),
				{ limit: 12, q, ...(view === 'server' ? { view: 'server' } : {}) },
				0
			),
			enabled: q.length >= 2 && Boolean(userId())
		};
	});

export type SoundPlayableTrack = Pick<
	SoundTrackItem,
	| 'track_id'
	| 'title'
	| 'artist_name'
	| 'artist_id'
	| 'album_id'
	| 'album_title'
	| 'art_missing'
	| 'disc_number'
	| 'track_number'
	| 'duration_seconds'
	| 'bit_depth'
	| 'bit_rate'
	| 'sample_rate'
	| 'channels'
> & {
	format?: string | null;
};

/** Convert any Sound Hub track item to a player QueueItem, honoring `art_missing`. */
export function soundTrackToQueueItem(track: SoundPlayableTrack): QueueItem {
	const coverPath = libraryCoverPath(track.album_id, track.art_missing);
	return {
		trackSourceId: track.track_id,
		trackName: track.title,
		artistName: track.artist_name,
		trackNumber: track.track_number ?? 0,
		discNumber: track.disc_number ?? 1,
		albumId: track.album_id,
		albumName: track.album_title ?? '',
		coverUrl: coverPath ? getApiUrl(coverPath) : null,
		coverRemoteUrl: null,
		sourceType: 'local',
		artistId: track.artist_id ?? undefined,
		availableSources: ['local'] as SourceType[],
		duration: track.duration_seconds ?? undefined,
		format: track.format || undefined,
		bitDepth: track.bit_depth ?? undefined,
		bitRate: track.bit_rate ?? undefined,
		sampleRate: track.sample_rate ?? undefined,
		audioChannels: track.channels ?? undefined,
		playedFrom: { kind: 'library' },
		localAlbumId: track.album_id,
		artMissing: track.art_missing
	};
}

/** Convert a Sound Hub track item into a v3 playlist TrackInput. */
export function soundTrackToPlaylistInput(track: SoundPlayableTrack): TrackInputV3 {
	const coverPath = libraryCoverPath(track.album_id, track.art_missing);
	return {
		track_name: track.title,
		artist_name: track.artist_name,
		album_name: track.album_title ?? '',
		album_id: track.album_id,
		artist_id: track.artist_id ?? null,
		track_source_id: track.track_id,
		source_type: 'local',
		available_sources: ['local'],
		disc_number: track.disc_number ?? null,
		track_number: track.track_number ?? null,
		duration: track.duration_seconds ?? null,
		cover_url: coverPath
	};
}

/**
 * Create a new playlist populated with Sound Hub tracks (Lasso, Journey, Clock, or Alchemy).
 * Rolls back the empty playlist if adding tracks fails so an error never leaves an orphan.
 */
export const createSaveSoundPlaylistMutation = () =>
	createAppMutation(() => ({
		effects: () => [playlistListChanged(userId())],
		mutationFn: async (vars: { name: string; tracks: SoundPlayableTrack[] }) => {
			const created = await api.v3.POST(v3('/api/v3/playlists'), { name: vars.name });
			if (vars.tracks.length > 0) {
				try {
					await api.v3.POST(
						v3('/api/v3/playlists/{playlist_id}/tracks', { path: { playlist_id: created.id } }),
						{
							tracks: vars.tracks.map(soundTrackToPlaylistInput)
						}
					);
				} catch (error) {
					await api.v3
						.DELETE(v3('/api/v3/playlists/{playlist_id}', { path: { playlist_id: created.id } }))
						.catch(() => {});
					throw error;
				}
			}
			return created;
		}
	}));

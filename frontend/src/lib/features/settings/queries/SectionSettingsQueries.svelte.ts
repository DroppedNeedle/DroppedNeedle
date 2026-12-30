import { v3 } from '$lib/api/v3/endpoint';
// Read and save hooks for the settings sections that are one form each.
// Every save answers with the section as stored, secrets masked, and that
// answer replaces the cached copy.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { readNow } from '$lib/queries/readNow';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { bumpCoverPreferenceEpoch } from '$lib/media/coverRefresh.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { SettingsQueryKeyFactory } from './SettingsQueryKeyFactory';
import {
	anyArtistChanged,
	authProvidersChanged,
	concertsChanged,
	createAppMutation,
	importFolderChanged,
	integrationStatusChanged,
	siteAppearanceChanged,
	sonosSettingsChanged,
	soundAnalysisChanged,
	unheldPreviewChanged,
	type Effect
} from '$lib/queries/effects';

type Schemas = components['schemas'];
export type AdvancedSettings = Schemas['AdvancedSettings'];
export type UnheldSongsPreview = Schemas['UnheldSongsPreviewResponse'];
export type EditionPreferences = Schemas['EditionPreferences'];
export type EventSource = Schemas['EventSource'];
export type EventsSettings = Schemas['EventsSettings'];
export type GetItSettings = Schemas['GetIt'];
export type ImportFolderSettings = Schemas['ImportFolder'];
export type ImportFolderStatus = Schemas['ImportFolderStatusResponse'];
export type LastFmSettings = Schemas['LastFmSettings'];
export type LibraryWatcherSettings = Schemas['FilesystemWatcher'];
export type NavidromeSettings = Schemas['NavidromeConnection'];
export type NewAccounts = Schemas['NewAccounts'];
export type OidcSettings = Schemas['OidcConnection'];
export type PlexSettings = Schemas['PlexConnection'];
export type ReleasePreferences = Schemas['UserPreferences'];
export type SecuritySettings = Schemas['SecuritySettings'];
export type SonosDiscoverResponse = Schemas['SonosDiscoverResponse'];
export type SonosSettings = Schemas['SonosSettings'];
export type SoundAnalysisSettings = Schemas['SoundAnalysisSettings'];
export type SoundAnalysisStatus = Schemas['SoundAnalysisStatus'];
export type SpotifySettings = Schemas['SpotifySettings'];
export type WrappedSettings = Schemas['WrappedSettings'];
export type YouTubeSettings = Schemas['YouTubeConnection'];

function section<T>(
	name: string,
	read: (signal: AbortSignal) => Promise<T>,
	write: (body: T) => Promise<T>,
	effects: () => Effect[] = () => [],
	onSaved?: (saved: T, previous: T | undefined) => void
) {
	const keys = {
		saved: (userId: string | null | undefined) => SettingsQueryKeyFactory.section(userId, name)
	};
	return {
		keys,
		query: (enabled: () => boolean = () => true) =>
			createQuery(() => ({
				queryKey: keys.saved(authStore.user?.id),
				queryFn: ({ signal }) => read(signal),
				enabled: enabled()
			})),
		save: () =>
			createAppMutation(() => ({
				mutationFn: write,
				onSuccess: (saved: T) => {
					const key = keys.saved(authStore.user?.id);
					const previous = queryClient.getQueryData<T>(key);
					setQueryDataWithPersister(key, saved);
					onSaved?.(saved, previous);
				},
				effects
			}))
	};
}

const advanced = section<AdvancedSettings>(
	'advanced',
	(signal) => api.v3.GET(v3('/api/v3/settings/advanced'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/advanced'), body),
	// every account's appearance carries the direct remote images choice, and
	// toggling unheld auto-recycle resets tracked clocks for the dry-run preview
	() => [siteAppearanceChanged(), unheldPreviewChanged(authStore.user?.id)],
	(saved, previous) => {
		if (saved.prefer_local_cover_art !== previous?.prefer_local_cover_art) {
			bumpCoverPreferenceEpoch();
		}
	}
);
export const getAdvancedSettingsQuery = advanced.query;
export const createSaveAdvancedSettingsMutation = advanced.save;

/** Dry-run preview of songs nobody holds anymore, for Retention settings. */
export const getUnheldSongsPreviewQuery = (
	days: () => number,
	enabled: () => boolean = () => true
) =>
	createQuery(() => ({
		queryKey: SettingsQueryKeyFactory.unheldPreview(authStore.user?.id, days()),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/settings/retention/unheld-preview', { query: { days: days() } }), {
				signal
			}),
		enabled: enabled(),
		staleTime: STALE_LIVE
	}));

/** Freshly fetch the dry-run preview before confirming a write-widening save. */
export const fetchUnheldSongsPreview = (days: number): Promise<UnheldSongsPreview> =>
	readNow(SettingsQueryKeyFactory.unheldPreview(authStore.user?.id, days), (signal) =>
		api.v3.GET(v3('/api/v3/settings/retention/unheld-preview', { query: { days } }), {
			signal
		})
	);

const editions = section<EditionPreferences>(
	'edition-preferences',
	(signal) => api.v3.GET(v3('/api/v3/settings/edition-preferences'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/edition-preferences'), body)
);
export const getEditionPreferencesQuery = editions.query;
export const createSaveEditionPreferencesMutation = editions.save;

// A save starts a fresh sweep and may change whether events are configured,
// so the Following page's concert lists are read again.
const events = section<EventsSettings>(
	'events',
	(signal) => api.v3.GET(v3('/api/v3/settings/events'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/events'), body),
	() => [concertsChanged(authStore.user?.id)]
);
export const getEventsSettingsQuery = events.query;
export const createSaveEventsSettingsMutation = events.save;

const getIt = section<GetItSettings>(
	'get-it',
	(signal) => api.v3.GET(v3('/api/v3/settings/get-it'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/get-it'), body)
);
export const getGetItSettingsQuery = getIt.query;
export const createSaveGetItSettingsMutation = getIt.save;

const lastfm = section<LastFmSettings>(
	'lastfm',
	(signal) => api.v3.GET(v3('/api/v3/settings/lastfm'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/lastfm'), body)
);
export const getLastFmSettingsQuery = lastfm.query;
export const createSaveLastFmSettingsMutation = lastfm.save;

// Read on the Library tab, which non-admins also open: pass `enabled`.
const libraryWatcher = section<LibraryWatcherSettings>(
	'library-watcher',
	(signal) => api.v3.GET(v3('/api/v3/settings/library/watcher'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/library/watcher'), body)
);
export const getLibraryWatcherSettingsQuery = libraryWatcher.query;
export const createSaveLibraryWatcherSettingsMutation = libraryWatcher.save;

// The folder DroppedNeedle imports from by itself; a save changes what its
// status says.
const importFolder = section<ImportFolderSettings>(
	'import-folder',
	(signal) => api.v3.GET(v3('/api/v3/settings/library/import-folder'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/library/import-folder'), body),
	() => [importFolderChanged(authStore.user?.id)]
);
export const getImportFolderSettingsQuery = importFolder.query;
export const createSaveImportFolderSettingsMutation = importFolder.save;

/** What the import folder is doing, read again every 15 seconds while shown. */
export const getImportFolderStatusQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: SettingsQueryKeyFactory.importFolderStatus(authStore.user?.id),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/settings/library/import-folder/status'), { signal }),
		enabled: enabled(),
		refetchInterval: 15_000
	}));

// Sound analysis's switch and pause; a save changes what its status says.
const soundAnalysis = section<SoundAnalysisSettings>(
	'sound-analysis',
	(signal) => api.v3.GET(v3('/api/v3/settings/library/sound-analysis'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/library/sound-analysis'), body),
	() => [soundAnalysisChanged(authStore.user?.id)]
);
export const getSoundAnalysisSettingsQuery = soundAnalysis.query;
export const createSaveSoundAnalysisSettingsMutation = soundAnalysis.save;

/**
 * What sound analysis is doing, read again every 15 seconds while shown and
 * switched on. Switched off it changes only with a save, which reads it again.
 */
export const getSoundAnalysisStatusQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: SettingsQueryKeyFactory.soundAnalysisStatus(authStore.user?.id),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/settings/library/sound-analysis/status'), { signal }),
		enabled: enabled(),
		refetchInterval: (query) => (query.state.data?.state === 'off' ? false : 15_000)
	}));

const navidrome = section<NavidromeSettings>(
	'navidrome',
	(signal) => api.v3.GET(v3('/api/v3/settings/navidrome'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/navidrome'), body)
);
export const getNavidromeSettingsQuery = navidrome.query;
export const createSaveNavidromeSettingsMutation = navidrome.save;

// What a new account starts with: its library, and whether its adds wait.
const newAccounts = section<NewAccounts>(
	'new-accounts',
	(signal) => api.v3.GET(v3('/api/v3/settings/new-accounts'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/new-accounts'), body)
);
export const getNewAccountsQuery = newAccounts.query;
export const createSaveNewAccountsMutation = newAccounts.save;

// Which release types artist pages and search show.
const releasePreferences = section<ReleasePreferences>(
	'preferences',
	(signal) => api.v3.GET(v3('/api/v3/settings/preferences'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/preferences'), body),
	() => [anyArtistChanged()]
);
export const getReleasePreferencesQuery = releasePreferences.query;
export const createSaveReleasePreferencesMutation = releasePreferences.save;

// Saving OIDC settings may change whether SSO is offered, auto-redirect,
// and custom sign-in page text published by GET /api/v3/auth/providers.
const oidc = section<OidcSettings>(
	'oidc',
	(signal) => api.v3.GET(v3('/api/v3/settings/oidc'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/oidc'), body),
	() => [authProvidersChanged()]
);
export const getOidcSettingsQuery = oidc.query;
export const createSaveOidcSettingsMutation = oidc.save;

const plex = section<PlexSettings>(
	'plex',
	(signal) => api.v3.GET(v3('/api/v3/settings/plex'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/plex'), body)
);
export const getPlexSettingsQuery = plex.query;
export const createSavePlexSettingsMutation = plex.save;

// Saving security settings may change the minimum password length
// published by GET /api/v3/auth/providers.
const security = section<SecuritySettings>(
	'security',
	(signal) => api.v3.GET(v3('/api/v3/settings/security'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/security'), body),
	() => [authProvidersChanged()]
);
export const getSecuritySettingsQuery = security.query;
export const createSaveSecuritySettingsMutation = security.save;

const spotify = section<SpotifySettings>(
	'spotify',
	(signal) => api.v3.GET(v3('/api/v3/acquire/spotify/settings'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/acquire/spotify/settings'), body)
);
export const getSpotifySettingsQuery = spotify.query;
export const createSaveSpotifySettingsMutation = spotify.save;

// Saving Sonos settings changes `integrationStatus.speakers` for the player bar
// and shell, and the caller's Sonos link status shown on Profile.
const sonos = section<SonosSettings>(
	'sonos',
	(signal) => api.v3.GET(v3('/api/v3/settings/sonos'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/sonos'), body),
	() => [integrationStatusChanged(authStore.user?.id), sonosSettingsChanged(authStore.user?.id)]
);
export const getSonosSettingsQuery = sonos.query;
export const createSaveSonosSettingsMutation = sonos.save;

export const createDiscoverSonosMutation = () =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.POST(v3('/api/v3/sonos/local/discover')),
		effects: () => []
	}));

const wrapped = section<WrappedSettings>(
	'wrapped',
	(signal) => api.v3.GET(v3('/api/v3/settings/wrapped'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/wrapped'), body)
);
export const getWrappedSettingsQuery = wrapped.query;
export const createSaveWrappedSettingsMutation = wrapped.save;

const youtube = section<YouTubeSettings>(
	'youtube',
	(signal) => api.v3.GET(v3('/api/v3/settings/youtube'), { signal }),
	(body) => api.v3.PUT(v3('/api/v3/settings/youtube'), body)
);
export const getYouTubeSettingsQuery = youtube.query;
export const createSaveYouTubeSettingsMutation = youtube.save;

/** Checks the entered connection without saving it. */
export const createVerifyNavidromeMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (body: NavidromeSettings) =>
			api.v3.POST(v3('/api/v3/settings/navidrome/verify'), body)
	}));

/** Checks the entered provider without saving it. */
export const createVerifyOidcMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (body: OidcSettings) => api.v3.POST(v3('/api/v3/settings/oidc/verify'), body)
	}));

/** Checks the entered connection and lists its libraries, without saving. */
export const createVerifyPlexMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (body: PlexSettings) => api.v3.POST(v3('/api/v3/settings/plex/verify'), body)
	}));

/** Checks the entered Last.fm key and shared secret without saving them. */
export const createVerifyLastFmMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (body: LastFmSettings) => api.v3.POST(v3('/api/v3/settings/lastfm/verify'), body)
	}));

/** Checks the entered API key without saving it. */
export const createVerifyYouTubeMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (body: YouTubeSettings) => api.v3.POST(v3('/api/v3/settings/youtube/verify'), body)
	}));

/** Checks the breached-password file without saving the section. */
export const createVerifyHibpMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (body: SecuritySettings) =>
			api.v3.POST(v3('/api/v3/settings/security/verify-hibp'), body)
	}));

/** Tries one events source's key without saving it. */
export const createTestEventsSourceMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: ({ source, body }: { source: EventSource; body: EventsSettings }) =>
			api.v3.POST(v3('/api/v3/settings/events/test/{source}', { path: { source } }), body)
	}));

/** Writes the playlists to Navidrome, from the saved settings. */
export const createNavidromePlaylistSyncMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: () => api.v3.POST(v3('/api/v3/settings/navidrome/playlist-sync'))
	}));

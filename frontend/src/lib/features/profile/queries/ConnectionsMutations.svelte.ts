import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import { outsideLink } from '$lib/ui/outsideLink';
import { pollPlexFlow, startPlexFlow } from '$lib/features/settings/queries/plex.svelte';
import type { PlexLinkPollResult } from '$lib/features/settings/queries/plex.svelte';
import {
	applyEffects,
	connectionsChanged,
	createAppMutation,
	listeningHistoryChanged,
	remoteSourceChanged,
	sourcePlaylistsChanged,
	spotifyPlaylistsChanged,
	type Effect
} from '$lib/queries/effects';
import type {
	LastFmAuthSessionResponse,
	LastFmAuthTokenResponse,
	ListenBrainzConnectVars,
	MediaServerConnectVars,
	PlexLinkPinResponse
} from './types';

type SourcePlaylistSource = components['schemas']['SourceName'];

const connections = (): Effect[] => [connectionsChanged(authStore.user?.id)];

/** Reads the caller's linked accounts again, after a link made outside the app. */
export const refreshConnections = () => applyEffects(...connections());

function isMediaSource(service: string): service is SourcePlaylistSource {
	return service === 'jellyfin' || service === 'navidrome' || service === 'plex';
}

function connectionAndPlaylists(service: string): Effect[] {
	const userId = authStore.user?.id;
	const effects = connections();
	// A new or removed link changes whose account the server is read as.
	if (isMediaSource(service))
		effects.push(sourcePlaylistsChanged(userId, service), remoteSourceChanged(userId, service));
	if (service === 'spotify') effects.push(spotifyPlaylistsChanged(userId));
	return effects;
}

// v3 keeps Last.fm app credentials per user: the user saves their own API
// key and shared secret before the OAuth steps below can run.
export const createSetLastFmCredentialsMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: components['schemas']['LastFmCredentialsSet']) =>
			api.v3.PUT(v3('/api/v3/me/connections/lastfm'), vars),
		effects: connections
	}));

// OAuth step 1: request a desktop token (no state change yet)
export const createLastFmRequestTokenMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (): Promise<LastFmAuthTokenResponse> =>
			api.v3.POST(v3('/api/v3/me/connections/lastfm/token'))
	}));

// OAuth step 2: exchange the approved token for a per-user session
export const createLastFmExchangeSessionMutation = () =>
	createAppMutation(() => ({
		mutationFn: (token: string): Promise<LastFmAuthSessionResponse> =>
			api.v3.POST(v3('/api/v3/me/connections/lastfm/session'), { token }),
		effects: connections
	}));

// Linking may start or clear a listening-history import, so refresh its status too.
export const createConnectListenBrainzMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: ListenBrainzConnectVars) =>
			api.v3.PUT(v3('/api/v3/me/connections/listenbrainz'), vars),
		effects: () => [...connections(), listeningHistoryChanged(authStore.user?.id)]
	}));

export const createDisconnectMutation = () =>
	createAppMutation(() => ({
		// One mutation fans out to several response shapes (plus a loud
		// rejection for a service with no unlink route); callers only await
		// settlement, so the result stays unknown.
		mutationFn: (service: string): Promise<unknown> => {
			if (isMediaSource(service)) {
				return api.v3.DELETE(
					v3('/api/v3/remotes/{source}/connection', { path: { source: service } })
				);
			}
			if (service === 'listenbrainz') {
				return api.v3.DELETE(v3('/api/v3/me/connections/listenbrainz'));
			}
			if (service === 'lastfm') {
				return api.v3.DELETE(v3('/api/v3/me/connections/lastfm'));
			}
			if (service === 'spotify') {
				return api.v3.DELETE(v3('/api/v3/me/connections/spotify'));
			}
			if (service === 'sonos') {
				return api.v3.DELETE(v3('/api/v3/sonos/link'));
			}
			// Anything else has no unlink route: fail loudly rather than
			// calling a route that does not exist.
			return Promise.reject(new Error(`Disconnect is not supported for ${service}`));
		},
		effects: (_data, service) => connectionAndPlaylists(service)
	}));

export const createConnectSpotifyMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: async () => {
			const data = await api.v3.POST(v3('/api/v3/acquire/spotify/auth/url'));
			const href = outsideLink(data.auth_url);
			if (!href) throw new Error('Spotify sign-in address refused.');
			window.location.href = href;
		}
	}));

export const createConnectSonosMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: async () => {
			const data = await api.v3.POST(v3('/api/v3/sonos/oauth/start'));
			const href = outsideLink(data.auth_url);
			if (!href) throw new Error('Sonos sign-in address refused.');
			window.location.href = href;
		}
	}));

// media-server account links (issue #138): credentials are validated live by the
// backend and never echoed back.
export const createConnectNavidromeMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: MediaServerConnectVars) =>
			api.v3.PUT(
				v3('/api/v3/remotes/{source}/connection', { path: { source: 'navidrome' } }),
				vars
			),
		effects: () => connectionAndPlaylists('navidrome')
	}));

export const createConnectJellyfinMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: MediaServerConnectVars) =>
			api.v3.PUT(v3('/api/v3/remotes/{source}/connection', { path: { source: 'jellyfin' } }), vars),
		effects: () => connectionAndPlaylists('jellyfin')
	}));

// Plex OAuth step 1: mint a pin + popup URL (no state change yet). The v3
// start body names the popup URL `authorize_url`; the account card reads
// `auth_url`, so the mutation maps once here.
export const createPlexLinkPinMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: async (): Promise<PlexLinkPinResponse> => {
			const started = await startPlexFlow('link');
			return { pin_id: started.pin_id, auth_url: started.authorize_url };
		}
	}));

// Plex OAuth step 2: poll the pin; the backend persists the link on completion
export const createPlexLinkPollMutation = () =>
	createAppMutation(() => ({
		mutationFn: (pinId: number) => pollPlexFlow('link', pinId),
		effects: (data: PlexLinkPollResult) => (data.completed ? connectionAndPlaylists('plex') : [])
	}));

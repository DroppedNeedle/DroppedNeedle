/**
 * Operations in the API document that the web app does not call, each with the
 * reason it stays. `route-coverage.spec.ts` checks every `(METHOD, path)` pair
 * against this list and fails if an entry disappears or gains a web caller.
 */
export const ROUTE_REASONS: readonly { method: string; path: string; reason: string }[] = [
	{ method: 'GET', path: '/health', reason: 'container health check' },
	{ method: 'GET', path: '/openapi.json', reason: 'the served API document' },
	{
		method: 'POST',
		path: '/api/v3/auth/device-sessions',
		reason: 'sign-in for devices and scripts'
	},
	{
		method: 'POST',
		path: '/api/v3/library/play-totals',
		reason: 'an admin music client can read aggregate counts for known library IDs'
	},
	{ method: 'GET', path: '/api/v3/wrapped/server', reason: 'key-gated API for outside tools' },
	{ method: 'GET', path: '/api/v3/wrapped/users', reason: 'key-gated API for outside tools' },
	{
		method: 'GET',
		path: '/api/v3/wrapped/user/{user_id}',
		reason: 'key-gated API for outside tools'
	},
	{
		method: 'GET',
		path: '/api/v3/library/contributions/musicbrainz/callback',
		reason: 'MusicBrainz sends the browser back here'
	},
	{
		method: 'POST',
		path: '/api/v3/auth/app-connect/token',
		reason: 'a native app trades its one-time code here'
	},
	{
		method: 'POST',
		path: '/api/v3/auth/app-connect/device',
		reason: 'a registered native client starts device authorization here'
	},
	{
		method: 'GET',
		path: '/api/v3/auth/oidc/callback',
		reason: 'the identity provider sends the browser back here'
	},
	{
		method: 'GET',
		path: '/api/v3/acquire/spotify/auth/callback',
		reason: 'Spotify sends the browser back here'
	},
	{
		method: 'GET',
		path: '/api/v3/stream/{source}/{*key}',
		reason: 'audio URL built by hand: a Plex key keeps its slashes'
	},
	{
		method: 'HEAD',
		path: '/api/v3/stream/{source}/{*key}',
		reason: 'audio URL built by hand: a Plex key keeps its slashes'
	},
	{
		method: 'GET',
		path: '/api/v3/users/{id}/avatar',
		reason: 'the server hands the browser this URL'
	},
	{
		method: 'GET',
		path: '/api/v3/library/albums/{id}/artwork',
		reason: 'API clients can ask for the local artwork directly'
	},
	{
		method: 'GET',
		path: '/api/v3/remotes/{source}/covers/playlists/{id}',
		reason: 'the server hands the browser this URL'
	},
	{
		method: 'GET',
		path: '/api/v3/admin/discover/health',
		reason: 'admin read with no screen yet'
	},
	{
		method: 'GET',
		path: '/api/v3/library/scan/runs/{id}/diagnostics',
		reason: 'admin API diagnostics export'
	},
	{
		method: 'POST',
		path: '/api/v3/library/albums/{album_id}/undo-automatic-edition',
		reason: 'kept while awaiting album-page undo UI so automatic scan editions stay undoable'
	},
	{ method: 'POST', path: '/api/v3/jams', reason: 'Jams have no web screen yet' },
	{ method: 'GET', path: '/api/v3/jams/mine', reason: 'Jams have no web screen yet' },
	{ method: 'GET', path: '/api/v3/jams/{jam_id}', reason: 'Jams have no web screen yet' },
	{ method: 'POST', path: '/api/v3/jams/{jam_id}/clear', reason: 'Jams have no web screen yet' },
	{ method: 'POST', path: '/api/v3/jams/{jam_id}/end', reason: 'Jams have no web screen yet' },
	{ method: 'POST', path: '/api/v3/jams/{jam_id}/invites', reason: 'Jams have no web screen yet' },
	{ method: 'POST', path: '/api/v3/jams/{jam_id}/join', reason: 'Jams have no web screen yet' },
	{ method: 'POST', path: '/api/v3/jams/{jam_id}/leave', reason: 'Jams have no web screen yet' },
	{
		method: 'DELETE',
		path: '/api/v3/jams/{jam_id}/members/{user_id}',
		reason: 'Jams have no web screen yet'
	},
	{ method: 'PUT', path: '/api/v3/jams/{jam_id}/playing', reason: 'Jams have no web screen yet' },
	{ method: 'PUT', path: '/api/v3/jams/{jam_id}/settings', reason: 'Jams have no web screen yet' },
	{ method: 'POST', path: '/api/v3/jams/{jam_id}/songs', reason: 'Jams have no web screen yet' },
	{
		method: 'DELETE',
		path: '/api/v3/jams/{jam_id}/songs/{item_id}',
		reason: 'Jams have no web screen yet'
	},
	{
		method: 'POST',
		path: '/api/v3/jams/{jam_id}/songs/{item_id}/approve',
		reason: 'Jams have no web screen yet'
	},
	{
		method: 'POST',
		path: '/api/v3/jams/{jam_id}/songs/{item_id}/move',
		reason: 'Jams have no web screen yet'
	}
];

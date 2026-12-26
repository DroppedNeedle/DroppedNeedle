<!--
	Profile > Linked accounts > Spotify: the person's Spotify link in one row.
	Closed, it says linked as whom, or that a link missing a newer scope
	needs one more sign-in. Open: Connect, Reconnect or Disconnect. Connect
	leaves for Spotify, which sends the person back to this row with what
	happened.
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import { getSpotifyLinkQuery } from '$lib/features/playlists/queries/spotify.svelte';
	import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
	import {
		createConnectSpotifyMutation,
		createDisconnectMutation
	} from '$lib/features/profile/queries/ConnectionsMutations.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import SpotifyIcon from '$lib/media/icons/SpotifyIcon.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	const connections = getConnectionsQuery();
	const spotify = $derived(
		connections.data?.connections.find((c) => c.service === 'spotify') ?? null
	);
	// A link missing library or followed-artists scope asks for one more sign-in.
	const linkQuery = getSpotifyLinkQuery();
	const missingLibrary = $derived(linkQuery.data?.liked_songs === 'needs_reconnect');
	const missingFollows = $derived(linkQuery.data?.followed_artists === 'needs_reconnect');
	const needsReconnect = $derived(Boolean(spotify) && (missingLibrary || missingFollows));
	const reconnectWhat = $derived(
		missingLibrary && missingFollows
			? 'Liked Songs, saved albums and followed artists'
			: missingFollows
				? 'followed artists'
				: 'Liked Songs and saved albums'
	);

	const connect = createConnectSpotifyMutation();
	const disconnect = createDisconnectMutation();
	let error = $state<string | null>(null);
	// A sign-in that could not start usually means Spotify is not set up here.
	let setUpHint = $state(false);

	async function start() {
		error = null;
		setUpHint = false;
		try {
			await connect.mutateAsync();
		} catch (err) {
			if (err instanceof ApiError && err.code === 'INVALID_INPUT' && err.message) {
				error = err.message;
			} else {
				error = 'Could not start Spotify sign-in.';
				setUpHint = true;
			}
		}
	}

	async function unlink() {
		error = null;
		setUpHint = false;
		try {
			await disconnect.mutateAsync('spotify');
		} catch {
			error = 'Could not disconnect Spotify. Try again.';
		}
	}

	const chip = $derived(
		!connections.data
			? null
			: needsReconnect
				? ({ label: 'Reconnect', tone: 'warning' } as const)
				: spotify
					? ({ label: 'Linked', tone: 'success' } as const)
					: ({ label: 'Not linked', tone: 'neutral' } as const)
	);
</script>

<SettingsRow block="my-spotify" {chip}>
	{#snippet value()}
		{#if !connections.data}
			<SettingsValue loading={!connections.isError} failed={connections.isError} />
		{:else if spotify}
			<SettingsValue
				text="@{spotify.username || 'linked'}"
				quiet={needsReconnect
					? `reconnect to import ${reconnectWhat}`
					: 'playlists, Liked Songs, saved albums and followed artists'}
			/>
		{:else}
			<SettingsValue
				quiet="Import your playlists, Liked Songs, saved albums and followed artists"
			/>
		{/if}
	{/snippet}
	{#if spotify}
		{#if needsReconnect}<p class="text-sm">
				Reconnect to import {reconnectWhat}.
			</p>{/if}
		<p class="text-sm text-muted">
			Import your playlists, Liked Songs, saved albums and followed artists, and keep playlists in
			sync, from
			<a href={withBasePath('/playlists')} class="link">Playlists</a>.
		</p>
		<div class="flex flex-wrap items-center gap-2">
			{#if needsReconnect}
				<Button variant="spotify" size="sm" loading={connect.isPending} onclick={start}>
					Reconnect
				</Button>
			{/if}
			<Button variant="outline" size="sm" loading={disconnect.isPending} onclick={unlink}>
				Disconnect
			</Button>
		</div>
	{:else}
		<p class="text-sm text-muted">
			Import your playlists, Liked Songs, saved albums and followed artists, and keep playlists in
			sync. Opens Spotify to approve it.
		</p>
		<div>
			<Button variant="spotify" size="sm" loading={connect.isPending} onclick={start}>
				{#if !connect.isPending}<SpotifyIcon class="size-4" />{/if}
				Connect Spotify
			</Button>
		</div>
	{/if}
	{#if error}
		<p class="text-sm text-error" role="alert">
			{error}
			{#if setUpHint && authStore.isAdmin}
				Check that Spotify is set up in <a class="link" href={settingsHref('spotify')}>Settings</a>.
			{:else if setUpHint}
				Ask an admin to set up Spotify.
			{/if}
		</p>
	{/if}
</SettingsRow>

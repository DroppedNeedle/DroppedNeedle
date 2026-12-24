<!--
	Profile > Linked accounts > Spotify: the person's Spotify link in one row.
	Closed, it says linked as whom, or that a link made before Liked Songs
	could be read needs one more sign-in. Open: Connect, Reconnect or
	Disconnect. Connect leaves for Spotify, which sends the person back to
	this row with what happened.
-->
<script lang="ts">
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
	// A link made before Liked Songs could be read asks for one more sign-in.
	const linkQuery = getSpotifyLinkQuery();
	const needsReconnect = $derived(
		Boolean(spotify) && linkQuery.data?.liked_songs === 'needs_reconnect'
	);

	const connect = createConnectSpotifyMutation();
	const disconnect = createDisconnectMutation();
	let error = $state<string | null>(null);
	// A sign-in that could not start usually means Spotify is not set up here.
	let setUpHint = $state(false);

	async function start() {
		error = null;
		try {
			await connect.mutateAsync();
		} catch {
			error = 'Could not start Spotify sign-in.';
			setUpHint = true;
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
					? 'reconnect to import Liked Songs and saved albums'
					: 'playlists, Liked Songs and saved albums'}
			/>
		{:else}
			<SettingsValue quiet="Import your playlists, Liked Songs and saved albums" />
		{/if}
	{/snippet}
	{#if spotify}
		{#if needsReconnect}<p class="text-sm">
				Reconnect to import Liked Songs and saved albums.
			</p>{/if}
		<p class="text-sm text-muted">
			Import your playlists, Liked Songs and saved albums, and keep playlists in sync, from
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
			Import your playlists, Liked Songs and saved albums, and keep playlists in sync. Opens Spotify
			to approve it.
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

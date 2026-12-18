<!--
	Profile > Linked accounts as folded rows: the person's own login on each
	media server, so plays count as them, then Spotify, then where their
	notices go. A person who is not an
	admin, on a server with no media server set up and no link left over,
	gets one line in place of three rows they could do nothing with.
-->
<script lang="ts">
	import { getRemoteConnectionQuery } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import MediaServerRow from './MediaServerRow.svelte';
	import NotificationsCard from './NotificationsCard.svelte';
	import SpotifyRow from './SpotifyRow.svelte';

	createProfileSection('accounts');

	const servers = [
		getRemoteConnectionQuery(() => 'navidrome'),
		getRemoteConnectionQuery(() => 'jellyfin'),
		getRemoteConnectionQuery(() => 'plex')
	];
	const noneSetUp = $derived(
		servers.every(
			(server) =>
				server.data !== undefined && !server.data.configured && server.data.link === 'none'
		)
	);
</script>

{#if noneSetUp && !authStore.isAdmin}
	<p class="text-sm text-muted">
		Link your own Navidrome, Jellyfin or Plex account here, so your plays count as you. An admin can
		connect one in Settings.
	</p>
{:else}
	<div class="dn-set-rows">
		<MediaServerRow source="navidrome" block="my-navidrome" />
		<MediaServerRow source="jellyfin" block="my-jellyfin" />
		<MediaServerRow source="plex" block="my-plex" />
	</div>
{/if}

<div class="dn-set-rows">
	<SpotifyRow />
	<SettingsRow block="my-notifications">
		<NotificationsCard />
	</SettingsRow>
</div>

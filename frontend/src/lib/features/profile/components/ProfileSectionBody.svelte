<!--
	The open Profile section's rows, under its paper head on the Profile page.
-->
<script lang="ts">
	import type { ProfileSectionId } from '$lib/features/settings/state/settingsPages';
	import {
		getRemoteConnectionQuery,
		getRemoteStatsQuery
	} from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { getLibraryStatsQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { formatBytes } from '$lib/utils/formatting';
	import type {
		ProfileLibraryStats,
		ProfileServiceConnection
	} from '$lib/features/profile/queries/profile.svelte';
	import ConnectedServicesGrid from './ConnectedServicesGrid.svelte';
	import LibraryStatsList from './LibraryStatsList.svelte';
	import MediaServerAccountsCard from './MediaServerAccountsCard.svelte';
	import NavidromeMusicFoldersCard from './NavidromeMusicFoldersCard.svelte';
	import ProfileAccount from './ProfileAccount.svelte';
	import ProfileAppearance from './ProfileAppearance.svelte';
	import ProfileConnectApps from './ProfileConnectApps.svelte';
	import ProfileHomeDiscover from './ProfileHomeDiscover.svelte';
	import ProfileShareLinks from './ProfileShareLinks.svelte';
	import RatingSharingSwitch from './RatingSharingSwitch.svelte';
	import ScrobblingDiscoveryCard from './ScrobblingDiscoveryCard.svelte';
	import SpotifyConnectionCard from './SpotifyConnectionCard.svelte';

	let { section }: { section: ProfileSectionId } = $props();

	const userId = authStore.user?.id ?? '';
	const navidromeConnection = getRemoteConnectionQuery(() => 'navidrome');
	const jellyfinConnection = getRemoteConnectionQuery(() => 'jellyfin');
	const plexConnection = getRemoteConnectionQuery(() => 'plex');
	const navidromeStats = getRemoteStatsQuery(
		() => 'navidrome',
		() => section === 'music' && Boolean(navidromeConnection.data?.connected)
	);
	const jellyfinStats = getRemoteStatsQuery(
		() => 'jellyfin',
		() => section === 'music' && Boolean(jellyfinConnection.data?.connected)
	);
	const plexStats = getRemoteStatsQuery(
		() => 'plex',
		() => section === 'music' && Boolean(plexConnection.data?.connected)
	);
	const libraryStatsQuery = getLibraryStatsQuery(() => section === 'music');
	// Counts are read only for Your music, and only from a server that is connected.

	// Each server counts as usable in either account mode; empty until the
	// reads settle, so nothing flashes red then green.
	const services = $derived.by<ProfileServiceConnection[]>(() => {
		if (navidromeConnection.isPending || jellyfinConnection.isPending || plexConnection.isPending)
			return [];
		return [
			{ name: 'Navidrome', status: navidromeConnection },
			{ name: 'Jellyfin', status: jellyfinConnection },
			{ name: 'Plex', status: plexConnection }
		].map(({ name, status }) => ({
			name,
			enabled: status.data?.connected ?? false,
			username: status.data?.account_label ?? '',
			url: status.data?.server_url ?? null
		}));
	});
	const navidromeEnabled = $derived(services.some((s) => s.name === 'Navidrome' && s.enabled));
	const mediaAccountsEnabled = $derived(services.some((service) => service.enabled));

	const libraryStats = $derived.by<ProfileLibraryStats[]>(() => {
		const rows: ProfileLibraryStats[] = [];
		const remotes = [
			{ source: 'Navidrome', status: navidromeConnection, stats: navidromeStats },
			{ source: 'Jellyfin', status: jellyfinConnection, stats: jellyfinStats },
			{ source: 'Plex', status: plexConnection, stats: plexStats }
		];
		for (const { source, status, stats } of remotes) {
			if (!status.data?.connected || stats.isPending || !stats.data) continue;
			rows.push({
				source,
				total_tracks: stats.data.total_tracks,
				total_albums: stats.data.total_albums,
				total_artists: stats.data.total_artists,
				total_size_bytes: null,
				total_size_human: null
			});
		}
		const global = libraryStatsQuery.data;
		if (global && global.total_tracks > 0) {
			rows.push({
				source: 'Local Files',
				total_tracks: global.total_tracks,
				total_albums: global.total_albums,
				total_artists: global.total_artists,
				total_size_bytes: global.total_size_bytes,
				total_size_human: formatBytes(global.total_size_bytes)
			});
		}
		return rows;
	});
</script>

{#if section === 'account'}
	<ProfileAccount />
{:else if section === 'appearance'}
	<ProfileAppearance />
{:else if section === 'discover'}
	<ProfileHomeDiscover />
{:else if section === 'scrobbling'}
	<ScrobblingDiscoveryCard {navidromeEnabled} />
{:else if section === 'accounts'}
	<ConnectedServicesGrid {services} />
	{#if mediaAccountsEnabled}<MediaServerAccountsCard {services} />{/if}
	{#if navidromeEnabled}<NavidromeMusicFoldersCard {userId} />{/if}
	<SpotifyConnectionCard />
{:else if section === 'apps'}
	<ProfileConnectApps />
	<ProfileShareLinks />
{:else}
	{#if libraryStats.length > 0}<LibraryStatsList {libraryStats} />{/if}
	<RatingSharingSwitch />
{/if}

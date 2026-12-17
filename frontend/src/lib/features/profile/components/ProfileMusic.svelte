<!--
	Profile > Your music as folded rows: what the person can play, source by
	source, and whether one rating follows a song to its other copies.
-->
<script lang="ts">
	import { getLibraryStatsQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import type { ProfileLibraryStats } from '$lib/features/profile/queries/profile.svelte';
	import {
		getRemoteConnectionQuery,
		getRemoteStatsQuery
	} from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import SettingsRow from '$lib/features/settings/components/SettingsRow.svelte';
	import SettingsValue from '$lib/features/settings/components/SettingsValue.svelte';
	import { formatBytes } from '$lib/utils/formatting';
	import LibraryStatsList from './LibraryStatsList.svelte';
	import RatingSharingSwitch from './RatingSharingSwitch.svelte';

	createProfileSection('music');

	// Counts are read only from a server that is connected.
	const remotes = (['navidrome', 'jellyfin', 'plex'] as const).map((source) => {
		const status = getRemoteConnectionQuery(() => source);
		const stats = getRemoteStatsQuery(
			() => source,
			() => Boolean(status.data?.connected)
		);
		return { source, status, stats };
	});
	const NAMES = { navidrome: 'Navidrome', jellyfin: 'Jellyfin', plex: 'Plex' };
	const local = getLibraryStatsQuery();

	const libraries = $derived.by<ProfileLibraryStats[]>(() => {
		const rows: ProfileLibraryStats[] = [];
		for (const { source, status, stats } of remotes) {
			if (!status.data?.connected || !stats.data) continue;
			rows.push({
				source: NAMES[source],
				total_tracks: stats.data.total_tracks,
				total_albums: stats.data.total_albums,
				total_artists: stats.data.total_artists,
				total_size_bytes: null,
				total_size_human: null
			});
		}
		const global = local.data;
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
	const loading = $derived(local.isPending || remotes.some((r) => r.status.isPending));
	const count = (n: number, one: string, many: string) =>
		`${n.toLocaleString()} ${n === 1 ? one : many}`;
</script>

<div class="dn-set-rows">
	<SettingsRow block="libraries">
		{#snippet value()}
			{#if loading}
				<SettingsValue loading />
			{:else if libraries.length === 0}
				<SettingsValue quiet="Nothing to play yet" />
			{:else if libraries.length === 1}
				<SettingsValue
					text={count(libraries[0].total_tracks, 'song', 'songs')}
					quiet="{count(libraries[0].total_albums, 'album', 'albums')}, {count(
						libraries[0].total_artists,
						'artist',
						'artists'
					)}"
				/>
			{:else}
				<SettingsValue
					text={count(libraries.length, 'library', 'libraries')}
					quiet={libraries.map((library) => library.source).join(', ')}
				/>
			{/if}
		{/snippet}
		{#if libraries.length > 0}
			<LibraryStatsList libraryStats={libraries} />
		{:else}
			<p class="text-sm text-muted">No music here yet.</p>
		{/if}
	</SettingsRow>
	<SettingsRow block="shared-ratings" note="Rate a song once and its verified copies follow.">
		{#snippet control()}
			<RatingSharingSwitch />
		{/snippet}
	</SettingsRow>
</div>

<p class="text-sm text-muted">Choices save by themselves, for you only.</p>

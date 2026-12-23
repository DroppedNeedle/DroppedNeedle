<!--
	Settings > Services as folded rows with one save for the page: the media
	servers, the listening services, live events and Lidarr import. Each row
	says whether it is set up and on, from the settings the page reads anyway
	(no outside call is made to say so); its body is drawn when it first
	opens, setup first.
-->
<script lang="ts">
	import { getJellyfinSettingsQuery } from '$lib/features/settings/queries/JellyfinSettingsQueries.svelte';
	import { getLidarrImportConfigQuery } from '$lib/features/settings/queries/lidarr-import.svelte';
	import {
		createSaveListenBrainzMutation,
		getListenBrainzSettingsQuery
	} from '$lib/features/settings/queries/listenbrainz.svelte';
	import { getAdminScrobbleServersQuery } from '$lib/features/settings/queries/scrobbleServers.svelte';
	import {
		getEventsSettingsQuery,
		getLastFmSettingsQuery,
		getNavidromeSettingsQuery,
		getPlexSettingsQuery,
		getSpotifySettingsQuery,
		getYouTubeSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import {
		getAdminNotificationTargetsQuery,
		getNotificationSettingsQuery
	} from '$lib/features/notifications/queries/notifications.svelte';
	import AdminNotificationTargetsCard from '$lib/features/notifications/components/AdminNotificationTargetsCard.svelte';
	import SettingsNotifications from '$lib/features/notifications/components/SettingsNotifications.svelte';
	import {
		displayHost,
		targetNeedsAttention
	} from '$lib/features/notifications/components/deliveryWords';
	import ScrobbleServersCard from './ScrobbleServersCard.svelte';
	import SettingsEvents from './SettingsEvents.svelte';
	import SettingsJellyfin from './SettingsJellyfin.svelte';
	import SettingsLastFmApp from './SettingsLastFmApp.svelte';
	import SettingsLidarrImport from './SettingsLidarrImport.svelte';
	import SettingsNavidrome from './SettingsNavidrome.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsPlex from './SettingsPlex.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsSpotify from './SettingsSpotify.svelte';
	import SettingsSwitch from './SettingsSwitch.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import SettingsYouTube from './SettingsYouTube.svelte';
	import { createSettingsPage } from './settingsPage.svelte';

	const page = createSettingsPage('services');
	const jellyfin = getJellyfinSettingsQuery();
	const navidrome = getNavidromeSettingsQuery();
	const plex = getPlexSettingsQuery();
	const youtube = getYouTubeSettingsQuery();
	const lastfm = getLastFmSettingsQuery();
	const scrobbleServers = getAdminScrobbleServersQuery();
	const spotify = getSpotifySettingsQuery();
	const events = getEventsSettingsQuery();
	const lidarr = getLidarrImportConfigQuery();
	const notifications = getNotificationSettingsQuery();
	const adminTargets = getAdminNotificationTargetsQuery();

	type Chip = { label: string; tone: 'success' | 'warning' | 'neutral' | 'error' };
	const NOT_SET_UP: Chip = { label: 'Not set up', tone: 'neutral' };
	const OFF: Chip = { label: 'Off', tone: 'neutral' };
	const ON: Chip = { label: 'On', tone: 'success' };
	const NOT_LOADED: Chip = { label: 'Not loaded', tone: 'error' };

	/** A connection's chip: set up once it has an address, then on or off. */
	function connection(
		query: { data?: unknown; isError: boolean },
		address: string | undefined,
		enabled: boolean | undefined
	): Chip | null {
		if (!query.data) return query.isError ? NOT_LOADED : null;
		if (!address?.trim()) return NOT_SET_UP;
		return enabled ? ON : OFF;
	}

	const plural = (count: number, one: string, many = `${one}s`) =>
		`${count.toLocaleString()} ${count === 1 ? one : many}`;
	const EVENT_SOURCES = { jambase: 'JamBase', ticketmaster: 'Ticketmaster', skiddle: 'Skiddle' };
	const serverCount = $derived(scrobbleServers.data?.length ?? 0);
	const serversOn = $derived(scrobbleServers.data?.filter((server) => server.enabled).length ?? 0);
	const serverNames = $derived(scrobbleServers.data?.map((server) => server.name).join(', ') ?? '');
	const adminTargetList = $derived(adminTargets.data?.targets ?? []);
	const adminTargetsOn = $derived(adminTargetList.filter((t) => t.enabled).length);
	const adminTargetsNeedAttention = $derived(
		adminTargetList.some((target) => targetNeedsAttention(target))
	);
	const adminTargetNames = $derived(adminTargetList.map((t) => t.name).join(', '));
	const adminTargetsChip = $derived.by((): Chip | null => {
		if (!adminTargets.data) return adminTargets.isError ? NOT_LOADED : null;
		if (adminTargetsNeedAttention) return { label: 'Needs you', tone: 'warning' };
		if (adminTargetsOn > 0) return { label: `${adminTargetsOn} on`, tone: 'success' };
		return null;
	});
	const ntfyHost = $derived(displayHost(notifications.data?.ntfy_server));
</script>

{#snippet line(query: { data?: unknown; isError: boolean }, text?: string, quiet?: string)}
	<SettingsValue
		loading={!query.data && !query.isError}
		failed={!query.data && query.isError}
		{text}
		{quiet}
	/>
{/snippet}

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="services" />

	<div class="dn-set-rows">
		<SettingsRow
			block="jellyfin"
			chip={connection(jellyfin, jellyfin.data?.jellyfin_url, jellyfin.data?.enabled)}
		>
			{#snippet value()}
				{@render line(
					jellyfin,
					'Recently played and favourites',
					jellyfin.data?.login_enabled ? 'sign-in on' : undefined
				)}
			{/snippet}
			<SettingsJellyfin />
		</SettingsRow>
		<SettingsRow
			block="navidrome"
			chip={connection(navidrome, navidrome.data?.navidrome_url, navidrome.data?.enabled)}
		>
			{#snippet value()}
				{@render line(
					navidrome,
					'Playback',
					navidrome.data?.playlist_sync_enabled ? 'exports playlists' : undefined
				)}
			{/snippet}
			<SettingsNavidrome />
		</SettingsRow>
		<SettingsRow block="plex" chip={connection(plex, plex.data?.plex_url, plex.data?.enabled)}>
			{#snippet value()}
				{@const libraries = plex.data?.music_library_ids?.length ?? 0}
				{@render line(
					plex,
					plex.data?.login_enabled ? 'Playback and sign-in' : 'Playback',
					libraries > 0 ? plural(libraries, 'library', 'libraries') : undefined
				)}
			{/snippet}
			<SettingsPlex />
		</SettingsRow>
		<SettingsRow
			block="youtube"
			chip={youtube.data ? (youtube.data.enabled ? ON : OFF) : youtube.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				{@render line(
					youtube,
					'Links and search',
					youtube.data?.enabled
						? youtube.data.api_enabled
							? 'finds links by itself'
							: 'no API key'
						: undefined
				)}
			{/snippet}
			<SettingsYouTube />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow block="lastfm" chip={!lastfm.data && lastfm.isError ? NOT_LOADED : null}>
			{#snippet value()}
				{@render line(
					lastfm,
					lastfm.data?.enabled ? 'Scrobbling on' : 'Scrobbling off',
					lastfm.data?.api_key ? 'shared key saved' : 'each person adds a key'
				)}
			{/snippet}
			<SettingsLastFmApp />
		</SettingsRow>
		<SettingsRow
			block="listenbrainz"
			note="Recommendations and popular lists. Scrobbling is not affected."
		>
			{#snippet control()}
				<SettingsSwitch
					read={getListenBrainzSettingsQuery}
					save={createSaveListenBrainzMutation}
					field="reads_enabled"
					label="ListenBrainz recommendations"
				/>
			{/snippet}
		</SettingsRow>
		<SettingsRow
			block="scrobble-servers"
			chip={scrobbleServers.data && serversOn > 0
				? { label: `${serversOn} on`, tone: 'success' }
				: null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!scrobbleServers.data && !scrobbleServers.isError}
					failed={!scrobbleServers.data && scrobbleServers.isError}
					text={scrobbleServers.data ? (serverCount ? `${serverCount} of 10` : 'None') : undefined}
					quiet={serverNames || undefined}
				/>
			{/snippet}
			<ScrobbleServersCard />
		</SettingsRow>
		<SettingsRow
			block="spotify"
			chip={connection(spotify, spotify.data?.client_id, spotify.data?.enabled)}
		>
			{#snippet value()}
				{@render line(spotify, 'Playlist import')}
			{/snippet}
			<SettingsSpotify />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow
			block="live-events"
			chip={events.data ? (events.data.enabled ? null : OFF) : events.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				{#if events.data?.enabled}
					<SettingsValue
						pills={events.data.source_order.map((source) => ({
							label: EVENT_SOURCES[source],
							on: Boolean(events.data?.[`${source}_enabled`] && events.data?.[`${source}_api_key`])
						}))}
					/>
				{:else}
					{@render line(events, 'Concerts for followed artists')}
				{/if}
			{/snippet}
			<SettingsEvents />
		</SettingsRow>
		<SettingsRow
			block="lidarr-import"
			chip={lidarr.data
				? lidarr.data.url.trim()
					? null
					: NOT_SET_UP
				: lidarr.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				{@render line(
					lidarr,
					'Copies monitored artists into follows',
					lidarr.data?.url.trim() || undefined
				)}
			{/snippet}
			<SettingsLidarrImport />
		</SettingsRow>
	</div>

	<div class="dn-set-rows">
		<SettingsRow
			block="notifications"
			chip={notifications.data
				? notifications.data.enabled
					? ON
					: OFF
				: notifications.isError
					? NOT_LOADED
					: null}
		>
			{#snippet value()}
				{@render line(
					notifications,
					notifications.data?.enabled ? 'Alerts on' : 'Alerts off',
					ntfyHost ? `ntfy: ${ntfyHost}` : 'no ntfy server'
				)}
			{/snippet}
			<SettingsNotifications />
		</SettingsRow>
		<SettingsRow block="admin-notifications" chip={adminTargetsChip}>
			{#snippet value()}
				<SettingsValue
					loading={!adminTargets.data && !adminTargets.isError}
					failed={!adminTargets.data && adminTargets.isError}
					text={adminTargets.data
						? adminTargetList.length
							? `${adminTargetList.length} of ${adminTargets.data.max_targets}`
							: 'None'
						: undefined}
					quiet={adminTargetsNeedAttention
						? 'check delivery status'
						: adminTargetNames || undefined}
				/>
			{/snippet}
			<AdminNotificationTargetsCard />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>

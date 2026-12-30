<!--
	Settings > Hardware as folded rows with one save for the page: local LAN
	speakers and audio devices DroppedNeedle plays to.
-->
<script lang="ts">
	import { getSonosSettingsQuery } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsSonos from './SettingsSonos.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';

	const page = createSettingsPage('hardware');
	const sonos = getSonosSettingsQuery();

	type Chip = { label: string; tone: 'success' | 'warning' | 'neutral' | 'error' };
	const NOT_SET_UP: Chip = { label: 'Not set up', tone: 'neutral' };
	const OFF: Chip = { label: 'Off', tone: 'neutral' };
	const LAN: Chip = { label: 'LAN', tone: 'success' };
	const CLOUD: Chip = { label: 'Cloud', tone: 'success' };
	const LAN_CLOUD: Chip = { label: 'LAN + Cloud', tone: 'success' };
	const INCOMPLETE: Chip = { label: 'Incomplete', tone: 'warning' };
	const NOT_LOADED: Chip = { label: 'Not loaded', tone: 'error' };

	const cloudReady = $derived.by(() => {
		const data = sonos.data;
		return Boolean(
			data?.cloud_enabled &&
			data.client_id.trim() &&
			data.client_secret.trim() &&
			data.speaker_address.trim()
		);
	});

	const sonosChip = $derived.by((): Chip | null => {
		const data = sonos.data;
		if (!data) return sonos.isError ? NOT_LOADED : null;
		if (data.local_enabled && cloudReady) return LAN_CLOUD;
		if (data.local_enabled) return LAN;
		if (cloudReady) return CLOUD;
		if (data.cloud_enabled) return INCOMPLETE;
		const hasOverrides =
			data.local_seed_ips.length > 0 ||
			data.local_server_url.trim().length > 0 ||
			data.client_id.trim().length > 0 ||
			data.client_secret.trim().length > 0 ||
			data.speaker_address.trim().length > 0;
		return hasOverrides ? OFF : NOT_SET_UP;
	});

	const sonosSummary = $derived.by(() => {
		const data = sonos.data;
		if (!data) return 'Play to Sonos speakers on your network';
		if (data.local_enabled && cloudReady) return 'Local network + Sonos Cloud';
		if (data.local_enabled && data.cloud_enabled) {
			return 'Local network speakers (Cloud setup incomplete)';
		}
		if (data.local_enabled) return 'Local network speakers';
		if (cloudReady) return 'Sonos Cloud';
		if (data.cloud_enabled) {
			return 'Sonos Cloud needs a client key, client secret, and speaker address';
		}
		return 'Play to Sonos speakers on your network';
	});
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="hardware" />

	<div class="dn-set-rows">
		<SettingsRow block="sonos" chip={sonosChip}>
			{#snippet value()}
				<SettingsValue
					loading={!sonos.data && !sonos.isError}
					failed={!sonos.data && sonos.isError}
					text={sonosSummary}
					quiet={sonos.data?.local_enabled
						? sonos.data.local_admin_only
							? 'admins and curators only'
							: 'everyone on this server'
						: cloudReady
							? 'listeners link their Sonos account in Profile'
							: undefined}
				/>
			{/snippet}
			<SettingsSonos />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>

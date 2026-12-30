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
	const NOT_LOADED: Chip = { label: 'Not loaded', tone: 'error' };

	const sonosChip = $derived.by((): Chip | null => {
		if (!sonos.data) return sonos.isError ? NOT_LOADED : null;
		if (sonos.data.local_enabled) return LAN;
		const hasOverrides =
			sonos.data.local_seed_ips.length > 0 || sonos.data.local_server_url.trim().length > 0;
		return hasOverrides ? OFF : NOT_SET_UP;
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
					text={sonos.data?.local_enabled
						? 'Local network speakers'
						: 'Play to Sonos speakers on your network'}
					quiet={sonos.data?.local_enabled
						? sonos.data.local_admin_only
							? 'admins and curators only'
							: 'everyone on this server'
						: undefined}
				/>
			{/snippet}
			<SettingsSonos />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>

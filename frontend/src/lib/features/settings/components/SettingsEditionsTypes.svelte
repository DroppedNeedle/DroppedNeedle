<!--
	Settings > Editions and types: which edition of an album to pick, and
	which release types to show and download. Two rows, so both open by
	themselves; one save for the page.
-->
<script lang="ts">
	import { getEditionPreferencesQuery } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { getReleasePreferencesQuery } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import SettingsEditions, { formatEntryLabel } from './SettingsEditions.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsPreferences, { PRIMARY_TYPES } from './SettingsPreferences.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';

	const page = createSettingsPage('editions');
	const editionsQuery = getEditionPreferencesQuery();
	const typesQuery = getReleasePreferencesQuery();

	const editions = $derived(editionsQuery.data);
	const formats = $derived(
		editions?.format_order.slice(0, 3).map((entry) => formatEntryLabel('format_order', entry)) ?? []
	);
	const NOT_LOADED = { label: 'Not loaded', tone: 'error' } as const;
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="editions" />

	<div class="dn-set-rows">
		<SettingsRow
			block="edition-choice"
			chip={!editions && editionsQuery.isError ? NOT_LOADED : null}
		>
			{#snippet value()}
				<SettingsValue
					loading={!editions}
					failed={!editions && editionsQuery.isError}
					text={editions?.status_order[0]
						? `${formatEntryLabel('status_order', editions.status_order[0])} first`
						: 'No preference'}
					quiet={formats.length > 0 ? `then ${formats.join(', ')}` : undefined}
				/>
			{/snippet}
			<SettingsEditions />
		</SettingsRow>
		<SettingsRow block="release-types">
			{#snippet value()}
				<SettingsValue
					loading={!typesQuery.data && !typesQuery.isError}
					pills={PRIMARY_TYPES.map((type) => ({
						label: type.title,
						on: (typesQuery.data?.primary_types ?? ['album', 'ep', 'single']).includes(type.id)
					}))}
				/>
			{/snippet}
			<SettingsPreferences />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>

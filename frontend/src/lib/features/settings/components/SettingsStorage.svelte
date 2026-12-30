<!--
	Settings > Storage and cache as two rows that open by themselves: what is
	cached on disk, with refreshing and clearing, and how long history,
	ignored albums and unheld songs are kept.
-->
<script lang="ts">
	import { getCacheStatsQuery } from '$lib/features/settings/queries/AdminCacheQueries.svelte';
	import { getAdvancedSettingsQuery } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import { formatBytes } from '$lib/utils/formatting';
	import SettingsCache from './SettingsCache.svelte';
	import SettingsPageBar from './SettingsPageBar.svelte';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import SettingsRetention from './SettingsRetention.svelte';
	import SettingsRow from './SettingsRow.svelte';
	import SettingsValue from './SettingsValue.svelte';
	import { createSettingsPage } from './settingsPage.svelte';

	const page = createSettingsPage('storage');
	const statsQuery = getCacheStatsQuery();
	const advancedQuery = getAdvancedSettingsQuery();

	const stats = $derived(statsQuery.data);
	const cachedBytes = $derived(
		stats
			? stats.sources.reduce((sum, source) => sum + source.bytes, 0) +
					stats.cover_bytes +
					stats.speaker_audio_bytes
			: 0
	);
	const advanced = $derived(advancedQuery.data);

	function daysLabel(count: number): string {
		return `${count} ${count === 1 ? 'day' : 'days'}`;
	}
</script>

<div class="flex flex-col gap-4">
	<SettingsPaneHeader page="storage" />

	<div class="dn-set-rows">
		<SettingsRow block="cached-data">
			{#snippet value()}
				<SettingsValue
					loading={!stats && !statsQuery.isError}
					failed={!stats && statsQuery.isError}
					text={stats ? `${formatBytes(cachedBytes)} cached` : ''}
					quiet={stats ? `database ${formatBytes(stats.database_bytes)}` : undefined}
				/>
			{/snippet}
			<SettingsCache />
		</SettingsRow>
		<SettingsRow block="retention">
			{#snippet value()}
				<SettingsValue
					loading={!advanced && !advancedQuery.isError}
					failed={!advanced && advancedQuery.isError}
					text={advanced
						? `History ${daysLabel(advanced.request_history_retention_days)}, ignored albums ${daysLabel(advanced.ignored_releases_retention_days)}, ${advanced.unheld_songs_auto_recycle_enabled ? `unheld songs after ${daysLabel(advanced.unheld_songs_retention_days)}` : 'unheld songs kept'}`
						: ''}
				/>
			{/snippet}
			<SettingsRetention />
		</SettingsRow>
	</div>

	<SettingsPageBar {page} />
</div>

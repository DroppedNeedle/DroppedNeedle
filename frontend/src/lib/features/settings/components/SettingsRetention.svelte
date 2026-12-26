<!--
	How long finished requests, ignored albums and songs nobody has are kept: the Retention row
	on Settings > Storage and cache. Its fields are part of the advanced
	record, whose artist image fields are on Metadata: a save sends only what
	changed here over the record read again.
-->
<script lang="ts">
	import {
		createSaveAdvancedSettingsMutation,
		getAdvancedSettingsQuery
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection, readAgain } from '$lib/ui/settingsSection.svelte';
	import type { AdvancedSettings } from './advanced-settings-types';

	const RETENTION_FIELDS: readonly (keyof AdvancedSettings)[] = [
		'request_history_retention_days',
		'ignored_releases_retention_days',
		'store_prune_interval_hours',
		'unheld_songs_retention_days'
	];

	const query = getAdvancedSettingsQuery();
	const section = createSettingsSection(query, createSaveAdvancedSettingsMutation(), {
		split: {
			owns: (field) => RETENTION_FIELDS.includes(field as keyof AdvancedSettings),
			read: () => readAgain(() => query.refetch())
		}
	});
</script>

<QueryBoundary query={section} what="the retention settings">
	{#snippet children(draft)}
		<div class="grid grid-cols-1 gap-x-6 gap-y-4 sm:grid-cols-2">
			<NumberField
				label="Request History (days)"
				help="Finished requests older than this are removed (default: 180)"
				bind:value={draft.request_history_retention_days}
				min={30}
				max={3650}
				error={section.fieldError('request_history_retention_days')}
			/>
			<NumberField
				label="Ignored Albums (days)"
				help="Ignored albums stay out of Discover this long (default: 365)"
				bind:value={draft.ignored_releases_retention_days}
				min={30}
				max={3650}
				error={section.fieldError('ignored_releases_retention_days')}
			/>
			<NumberField
				label="Clean-up Interval (hours)"
				help="How often the clean-up looks for them (default: 6)"
				bind:value={draft.store_prune_interval_hours}
				min={1}
				max={168}
				error={section.fieldError('store_prune_interval_hours')}
			/>
			<NumberField
				label="Songs Nobody Has (days)"
				help="Songs people removed, until nobody had them, go to the recycle bin after this long. 0 keeps them (default: 0)"
				bind:value={draft.unheld_songs_retention_days}
				min={0}
				max={3650}
				error={section.fieldError('unheld_songs_retention_days')}
			/>
		</div>
		<SaveBar {...section.bar} />
	{/snippet}
</QueryBoundary>

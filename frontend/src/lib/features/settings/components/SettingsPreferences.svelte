<script lang="ts">
	import { settingsBlock } from './settingsLanding';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';
	import {
		createSaveReleasePreferencesMutation,
		getReleasePreferencesQuery,
		type ReleasePreferences
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	interface ReleaseTypeOption {
		id: string;
		title: string;
		description: string;
	}

	const DEFAULT_PREFERENCES: ReleasePreferences = {
		primary_types: ['album', 'ep', 'single'],
		secondary_types: ['studio']
	};

	const preferencesQuery = getReleasePreferencesQuery();
	const saveMutation = createSaveReleasePreferencesMutation();

	// Ticks are sets: their order never makes a change.
	const sorted = (prefs: ReleasePreferences): ReleasePreferences => ({
		primary_types: [...prefs.primary_types].sort(),
		secondary_types: [...prefs.secondary_types].sort()
	});

	const section = createSettingsSection<ReleasePreferences>(
		{
			// The form starts from the defaults when the saved choices can't be read.
			get data() {
				return (
					preferencesQuery.data ?? (preferencesQuery.isError ? DEFAULT_PREFERENCES : undefined)
				);
			},
			get isPending() {
				return preferencesQuery.isPending;
			},
			isError: false,
			error: null,
			refetch: () => preferencesQuery.refetch()
		},
		{
			mutateAsync: async (prefs) => {
				const saved = await saveMutation.mutateAsync(prefs);
				// these prefs change which releases show on search; the save itself
				// refreshes artist pages
				window.dispatchEvent(new CustomEvent('search-refresh'));
				return saved;
			},
			get isPending() {
				return saveMutation.isPending;
			}
		},
		{
			normalize: sorted,
			savedMessage: 'Saved. Artist pages and search results will refresh automatically.'
		}
	);

	const primaryTypes: ReleaseTypeOption[] = [
		{ id: 'album', title: 'Album', description: 'Release groups MusicBrainz classifies as albums' },
		{ id: 'ep', title: 'EP', description: 'Release groups MusicBrainz classifies as EPs' },
		{
			id: 'single',
			title: 'Single',
			description: 'Release groups MusicBrainz classifies as singles'
		},
		{
			id: 'broadcast',
			title: 'Broadcast',
			description: 'Release groups MusicBrainz classifies as broadcasts'
		},
		{
			id: 'other',
			title: 'Other',
			description: 'Release groups MusicBrainz classifies as Other'
		}
	];

	const secondaryTypes: ReleaseTypeOption[] = [
		{ id: 'studio', title: 'Studio', description: 'Release groups with no listed secondary type' },
		{
			id: 'compilation',
			title: 'Compilation',
			description: 'Release groups tagged by MusicBrainz as compilations'
		},
		{
			id: 'soundtrack',
			title: 'Soundtrack',
			description: 'Release groups tagged by MusicBrainz as soundtracks'
		},
		{
			id: 'spokenword',
			title: 'Spoken Word',
			description: 'Release groups tagged by MusicBrainz as spoken word'
		},
		{
			id: 'interview',
			title: 'Interview',
			description: 'Release groups tagged by MusicBrainz as interviews'
		},
		{
			id: 'audio drama',
			title: 'Audio Drama',
			description: 'Release groups tagged by MusicBrainz as audio dramas'
		},
		{ id: 'live', title: 'Live', description: 'Release groups tagged by MusicBrainz as live' },
		{ id: 'remix', title: 'Remix', description: 'Release groups tagged by MusicBrainz as remixes' },
		{
			id: 'dj-mix',
			title: 'DJ-mix',
			description: 'Release groups tagged by MusicBrainz as DJ mixes'
		},
		{
			id: 'mixtape/street',
			title: 'Mixtape/Street',
			description: 'Release groups tagged by MusicBrainz as mixtape or street'
		},
		{ id: 'demo', title: 'Demo', description: 'Release groups tagged by MusicBrainz as demos' }
	];

	function toggleType(
		draft: ReleasePreferences,
		category: 'primary_types' | 'secondary_types',
		id: string
	) {
		draft[category] = draft[category].includes(id)
			? draft[category].filter((t) => t !== id)
			: [...draft[category], id];
	}
</script>

{#snippet typeTable(
	draft: ReleasePreferences,
	types: ReleaseTypeOption[],
	category: 'primary_types' | 'secondary_types'
)}
	<div class="overflow-x-auto">
		<table class="table">
			<thead>
				<tr>
					<th class="w-12 text-center">
						<span class="text-xs opacity-60">Show</span>
					</th>
					<th>Type</th>
					<th class="hidden sm:table-cell">Description</th>
				</tr>
			</thead>
			<tbody>
				{#each types as type (type.id)}
					{@const msEnabled = draft[category].includes(type.id)}
					<tr>
						<td class="w-12 text-center">
							<input
								type="checkbox"
								class="checkbox checkbox-sm"
								aria-label="Show {type.title}"
								checked={msEnabled}
								onchange={() => toggleType(draft, category, type.id)}
							/>
						</td>
						<td class="font-medium">{type.title}</td>
						<td class="text-muted hidden sm:table-cell">{type.description}</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/snippet}

<div class="space-y-5">
	<SettingsPaneHeader
		title="Release Types"
		description="Choose which release types appear on artist pages and in new releases. The same choices apply to automatic downloads for followed artists. Saving a different selection starts a new baseline, so releases already present are not queued."
	/>
	<QueryBoundary query={section} what="the release types">
		{#snippet children(draft)}
			<Card {@attach settingsBlock('release-types')}>
				<div class="mb-8">
					<h3 class="text-xl font-semibold mb-1">Primary Types</h3>
					<p class="text-muted mb-4 text-sm">
						Choose the main MusicBrainz release formats to include.
					</p>
					{@render typeTable(draft, primaryTypes, 'primary_types')}
				</div>

				<div class="mb-8">
					<h3 class="text-xl font-semibold mb-1">Secondary Types</h3>
					<p class="text-muted mb-4 text-sm">
						Choose which additional release classifications to include. Search shows them all.
					</p>
					{@render typeTable(draft, secondaryTypes, 'secondary_types')}
				</div>

				<!-- choices that can't be read are saved again as they show here -->
				<SaveBar {...section.bar} dirty={section.dirty || preferencesQuery.isError} />
			</Card>
		{/snippet}
	</QueryBoundary>
</div>

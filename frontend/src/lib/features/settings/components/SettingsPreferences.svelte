<!--
	Which release types artist pages show and followed artists download: the
	Release types row on Settings > Editions and types. Choices that can't be
	read are saved again as they show here.
-->
<script lang="ts" module>
	export interface ReleaseTypeOption {
		id: string;
		title: string;
		/** Said only where the name alone does not. */
		note?: string;
	}

	export const PRIMARY_TYPES: ReleaseTypeOption[] = [
		{ id: 'album', title: 'Album' },
		{ id: 'ep', title: 'EP' },
		{ id: 'single', title: 'Single' },
		{ id: 'broadcast', title: 'Broadcast', note: 'Radio and TV sessions' },
		{ id: 'other', title: 'Other', note: "MusicBrainz's Other type" }
	];

	export const SECONDARY_TYPES: ReleaseTypeOption[] = [
		{ id: 'studio', title: 'Studio', note: 'No other type listed' },
		{ id: 'compilation', title: 'Compilation' },
		{ id: 'soundtrack', title: 'Soundtrack' },
		{ id: 'spokenword', title: 'Spoken Word' },
		{ id: 'interview', title: 'Interview' },
		{ id: 'audio drama', title: 'Audio Drama' },
		{ id: 'live', title: 'Live' },
		{ id: 'remix', title: 'Remix' },
		{ id: 'dj-mix', title: 'DJ-mix' },
		{ id: 'mixtape/street', title: 'Mixtape/Street' },
		{ id: 'demo', title: 'Demo' }
	];
</script>

<script lang="ts">
	import {
		createSaveReleasePreferencesMutation,
		getReleasePreferencesQuery,
		type ReleasePreferences
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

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
			extraDirty: () => preferencesQuery.isError,
			savedMessage: 'Saved. Artist pages and search results will refresh automatically.'
		}
	);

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

{#snippet types(
	draft: ReleasePreferences,
	legend: string,
	options: ReleaseTypeOption[],
	category: 'primary_types' | 'secondary_types'
)}
	<fieldset>
		<legend class="mb-2 text-sm font-semibold">{legend}</legend>
		<div class="grid grid-cols-2 gap-2 sm:grid-cols-3">
			{#each options as type (type.id)}
				<label
					class="flex min-h-11 cursor-pointer items-center gap-2.5 rounded-field border border-line px-3 py-2"
				>
					<input
						type="checkbox"
						class="checkbox checkbox-sm"
						aria-label="Show {type.title}"
						checked={draft[category].includes(type.id)}
						onchange={() => toggleType(draft, category, type.id)}
					/>
					<span class="min-w-0 text-sm leading-tight">
						{type.title}
						{#if type.note}<span class="block text-xs text-muted">{type.note}</span>{/if}
					</span>
				</label>
			{/each}
		</div>
	</fieldset>
{/snippet}

<QueryBoundary query={section} what="the release types">
	{#snippet children(draft)}
		<p class="text-sm text-muted">
			What artist pages show and followed artists download. Search shows every type. Saving starts
			afresh: releases already out are not queued.
		</p>
		{@render types(draft, 'Primary types', PRIMARY_TYPES, 'primary_types')}
		{@render types(draft, 'Secondary types', SECONDARY_TYPES, 'secondary_types')}
		<SaveBar {...section.bar} />
	{/snippet}
</QueryBoundary>

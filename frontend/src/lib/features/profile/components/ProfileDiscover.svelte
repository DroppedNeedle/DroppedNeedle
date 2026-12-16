<!--
	Your Discover: the day your weekly set comes out and the sections Discover
	shows you. The Discover section on Profile; each change saves at once.
-->
<script lang="ts">
	import {
		createSaveDiscoverPrefsMutation,
		getDiscoverPrefsQuery,
		type SetDay
	} from '$lib/features/discover/queries/week.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import SectionPrefsManager from './SectionPrefsManager.svelte';

	const prefsQuery = getDiscoverPrefsQuery();
	const save = createSaveDiscoverPrefsMutation();

	const DAYS: { value: SetDay; label: string }[] = [
		{ value: 'monday', label: 'Monday' },
		{ value: 'tuesday', label: 'Tuesday' },
		{ value: 'wednesday', label: 'Wednesday' },
		{ value: 'thursday', label: 'Thursday' },
		{ value: 'friday', label: 'Friday' },
		{ value: 'saturday', label: 'Saturday' },
		{ value: 'sunday', label: 'Sunday' }
	];

	// the day just chosen shows while it saves
	let chosen = $state<SetDay | null>(null);
	const setDay = $derived(chosen ?? prefsQuery.data?.set_day ?? 'friday');

	function choose(day: SetDay) {
		const prefs = prefsQuery.data;
		if (!prefs) return;
		chosen = day;
		save.mutate({ ...prefs, set_day: day }, { onSettled: () => (chosen = null) });
	}
</script>

<div class="flex flex-col gap-5">
	<div class="max-w-xs">
		<SelectField
			label="New set on"
			help="The day your weekly set comes out. This week's set stays as it is."
			options={DAYS}
			disabled={!prefsQuery.data}
			bind:value={() => setDay, choose}
		/>
	</div>
	<SectionPrefsManager page="discover" />
</div>

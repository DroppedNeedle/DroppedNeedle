<script lang="ts">
	import {
		createRecordingRatingsMutation,
		getRecordingRatingsQuery
	} from '../queries/recordingRatings.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	const preference = getRecordingRatingsQuery();
	const save = createRecordingRatingsMutation();

	function change(enabled: boolean) {
		const user = authStore.user?.id;
		if (user && !save.isPending) save.mutate({ enabled, user });
	}
</script>

<div class="mt-4 border-t border-line pt-4">
	<ToggleRow
		label="Share my ratings across recording copies"
		description="Start with your highest rating for each verified recording. Future edits apply to all of its copies."
		bind:checked={() => preference.data?.enabled ?? false, change}
		disabled={save.isPending || !preference.isSuccess}
	/>
	{#if save.isError}
		<p role="alert" class="mt-2 text-sm text-error">
			Couldn't save your recording rating preference.
		</p>
	{:else if preference.isError}
		<p role="alert" class="mt-2 text-sm text-error">
			Couldn't load your recording rating preference.
		</p>
	{/if}
</div>

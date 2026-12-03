<script lang="ts">
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { toastStore } from '$lib/stores/toast';
	import {
		createSaveAppearanceMutation,
		getMyAppearanceQuery,
		type TrackPopularityAppearance
	} from '../queries/appearance.svelte';

	const MAX_LISTENERS = 4_294_967_295;
	const appearance = getMyAppearanceQuery();
	const saveAppearance = createSaveAppearanceMutation();
	let draft = $state<TrackPopularityAppearance | null>(null);
	const saved = $derived(appearance.data?.track_popularity);
	const choice = $derived(draft ?? saved);
	const valid = $derived(
		choice &&
			Number.isInteger(choice.red_flame_min_listeners) &&
			choice.red_flame_min_listeners >= 1 &&
			choice.red_flame_min_listeners <= MAX_LISTENERS
	);
	const dirty = $derived(
		draft !== null &&
			(draft.red_flames_enabled !== saved?.red_flames_enabled ||
				draft.red_flame_min_listeners !== saved?.red_flame_min_listeners)
	);

	function change(update: Partial<TrackPopularityAppearance>) {
		if (choice) draft = { ...choice, ...update };
	}

	async function save() {
		if (!draft || !valid) return;
		try {
			await saveAppearance.mutateAsync({ track_popularity: draft });
			draft = null;
			toastStore.show({ message: 'Track popularity saved.', type: 'success' });
		} catch {
			toastStore.show({ message: 'Could not save track popularity.', type: 'error' });
		}
	}
</script>

{#if choice}
	<Card variant="bordered">
		<div class="space-y-4">
			<CardTitle as="h3">Track popularity</CardTitle>
			<ToggleRow
				label="Red flames"
				description="Mark widely played tracks in album view. Amber flames are still shown when this is off."
				bind:checked={
					() => choice.red_flames_enabled, (value) => change({ red_flames_enabled: value })
				}
				disabled={saveAppearance.isPending}
			/>
			<NumberField
				label="Red flame listener threshold"
				help="Minimum distinct ListenBrainz listeners for a red flame."
				min={1}
				max={MAX_LISTENERS}
				bind:value={
					() => choice.red_flame_min_listeners,
					(value) => change({ red_flame_min_listeners: value })
				}
				disabled={!choice.red_flames_enabled || saveAppearance.isPending}
			/>
			<SaveBar
				saveLabel="Save track popularity"
				{dirty}
				saving={saveAppearance.isPending}
				disabled={!valid}
				onsave={save}
				ondiscard={() => (draft = null)}
			/>
		</div>
	</Card>
{/if}

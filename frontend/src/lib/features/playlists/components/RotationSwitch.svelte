<!--
	The person's switches for lists on rotation, each on its row in Profile:
	lists on rotation, or with `taste` whether the lists drawn from the
	whole library start with their artists. Off deletes the lists; on, or a
	change of taste, makes them again within a minute or so.
-->
<script lang="ts">
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import {
		createSetRotationMutation,
		getRotationQuery
	} from '$lib/features/playlists/queries/rotation.svelte';

	let { taste = false }: { taste?: boolean } = $props();

	const rotationQuery = getRotationQuery(() => authStore.isAuthenticated);
	const setRotation = createSetRotationMutation();

	async function save(body: { enabled?: boolean; follow_taste?: boolean }) {
		try {
			await setRotation.mutateAsync(body);
		} catch (error) {
			toastStore.fromError(error, "Couldn't change lists on rotation");
		}
	}
</script>

{#if rotationQuery.data}
	{#if taste}
		<ToggleRow
			bare
			label="Lists follow my taste"
			disabled={setRotation.isPending || !rotationQuery.data.enabled}
			bind:checked={
				() => rotationQuery.data?.follow_taste ?? true, (on) => void save({ follow_taste: on })
			}
		/>
	{:else}
		<ToggleRow
			bare
			label="Lists on rotation"
			disabled={setRotation.isPending}
			bind:checked={() => rotationQuery.data?.enabled ?? true, (on) => void save({ enabled: on })}
		/>
	{/if}
{/if}

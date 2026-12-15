<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import {
		assignPreset,
		targetKey,
		useEqualizerPresets,
		type EqualizerTarget
	} from '../queries/equalizer.svelte';

	let { name, target, onclose }: { name: string; target: EqualizerTarget; onclose: () => void } =
		$props();
	const { query, save } = useEqualizerPresets();
	const presets = $derived(query.data?.presets ?? []);
	const assigned = $derived(
		presets.find((preset) => preset.targets?.some((rule) => targetKey(rule) === targetKey(target)))
			?.id ?? ''
	);
	let picked = $state<string>();
	let saving = $state(false);
	let error = $state('');
	const selected = $derived(picked ?? assigned);
	const options = $derived([
		{ value: '', label: 'No preset assigned' },
		...presets.map(({ id, name }) => ({ value: id, label: name }))
	]);

	async function apply(event: SubmitEvent) {
		event.preventDefault();
		if (saving || !query.isSuccess || selected === assigned) return;
		const userId = authStore.user?.id;
		saving = true;
		error = '';
		try {
			await save(assignPreset(presets, target, selected));
			if (userId === authStore.user?.id) onclose();
		} catch (cause) {
			if (userId === authStore.user?.id)
				error =
					cause instanceof ApiError && [400, 409].includes(cause.status)
						? cause.message
						: "Couldn't save the equalizer assignment.";
		} finally {
			saving = false;
		}
	}
</script>

<Modal open title="Assign equalizer preset" description={name} dismissible={!saving} {onclose}>
	<form class="space-y-3" onsubmit={apply}>
		{#if query.isError}
			<p role="alert" class="text-sm text-error">Couldn't load saved equalizer presets.</p>
			<Button size="sm" type="button" onclick={() => void query.refetch()}>Retry</Button>
		{:else if query.isSuccess && presets.length === 0}
			<p class="text-sm text-muted">Save a preset in the player's Sound panel first.</p>
		{:else}
			<SelectField
				label="Saved preset"
				{options}
				bind:value={() => selected, (value) => (picked = value)}
				disabled={saving || query.isPending}
			/>
		{/if}
		{#if error}<p role="alert" class="text-sm text-error">{error}</p>{/if}
		<div class="flex justify-end gap-2">
			<Button variant="ghost" disabled={saving} onclick={onclose}>Cancel</Button>
			<Button
				type="submit"
				variant="primary"
				disabled={!query.isSuccess || selected === assigned}
				loading={saving}
			>
				Save assignment
			</Button>
		</div>
	</form>
</Modal>

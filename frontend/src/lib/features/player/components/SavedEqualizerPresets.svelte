<script lang="ts">
	import { createUuid } from '$lib/utils/uuid';
	import { useEqualizerPresets, type Preset } from '../queries/equalizer.svelte';
	import { eqStore } from '../state/eq.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';

	let { locked }: { locked: boolean } = $props();
	const { query, save } = useEqualizerPresets();
	const presets = $derived(query.data?.presets ?? []);
	let name = $state('');
	let selected = $state('');
	const presetOptions = $derived([
		{ value: '', label: 'Saved presets' },
		...presets.map(({ id, name }) => ({ value: id, label: name }))
	]);
	let pending = $state(false);
	let error = $state('');

	async function write(curves: Preset[], id: string) {
		const user = authStore.user?.id;
		pending = true;
		error = '';
		try {
			await save(curves);
			if (authStore.user?.id === user) {
				selected = id;
				name = '';
			}
		} catch (cause) {
			if (authStore.user?.id === user)
				error = cause instanceof Error ? cause.message : 'Could not save equalizer presets.';
		} finally {
			pending = false;
		}
	}

	function add() {
		const id = createUuid();
		void write([...presets, { id, name: name.trim(), gains_db: [...eqStore.gains] }], id);
	}
</script>

{#if authStore.user && query.isError}
	<Button size="sm" onclick={() => void query.refetch()}>Retry saved presets</Button>
{:else if authStore.user && query.data}
	<div class="space-y-2">
		{#if presets.length}
			<div class="flex flex-wrap items-center gap-2">
				<SelectField
					bare
					label="Saved equalizer preset"
					size="sm"
					class="min-w-0 flex-1"
					options={presetOptions}
					bind:value={selected}
				/>
				<Button
					size="sm"
					disabled={locked || !presets.some((preset) => preset.id === selected)}
					onclick={() => {
						const curve = presets.find((preset) => preset.id === selected);
						if (curve) eqStore.applyGains(curve.gains_db);
					}}
				>
					Apply
				</Button>
				<Button
					size="sm"
					disabled={pending || !presets.some((preset) => preset.id === selected)}
					onclick={() =>
						void write(
							presets.filter((preset) => preset.id !== selected),
							''
						)}
				>
					Remove
				</Button>
			</div>
		{/if}
		<form
			class="flex flex-wrap items-center gap-2"
			onsubmit={(event) => {
				event.preventDefault();
				add();
			}}
		>
			<Input
				label="New equalizer preset name"
				placeholder="Preset name"
				class="min-w-0 flex-1"
				maxlength={64}
				bind:value={name}
			/>
			<Button type="submit" size="sm" disabled={pending || !name.trim() || presets.length >= 32}>
				Save current curve
			</Button>
		</form>
		{#if error}<p class="text-sm text-error" role="alert">{error}</p>{/if}
	</div>
{/if}

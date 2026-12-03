<script lang="ts">
	import TextField from './TextField.svelte';
	import ToggleSection from './ToggleSection.svelte';

	interface Props {
		initialChecked?: boolean;
		disabled?: boolean;
		disabledReason?: string;
		error?: string | null;
		fix?: { label: string; href: string };
	}

	let {
		initialChecked = false,
		disabled = false,
		disabledReason,
		error = null,
		fix
	}: Props = $props();

	const startOn = () => initialChecked;
	let checked = $state(startOn());
	let schedule = $state('02:00');
	let changes = $state(0);
</script>

<div class="w-96">
	<ToggleSection
		title="Nightly scan"
		summary={checked ? `Every night at ${schedule}` : 'Off. Scans run when you ask.'}
		{disabled}
		{disabledReason}
		{error}
		{fix}
		bind:checked
		onchange={() => (changes += 1)}
	>
		<TextField label="Scan time" bind:value={schedule} />
	</ToggleSection>
	<p data-testid="changes">{changes}</p>
</div>

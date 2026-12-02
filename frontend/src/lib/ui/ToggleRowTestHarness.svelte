<script lang="ts">
	import SelectField from './SelectField.svelte';
	import ToggleRow from './ToggleRow.svelte';

	interface Props {
		reserveControl?: boolean;
		extraNote?: boolean;
	}

	let { reserveControl = false, extraNote = false }: Props = $props();

	let checked = $state(false);
	let policy = $state<'never' | 'missing'>('missing');

	const options: { value: 'never' | 'missing'; label: string }[] = [
		{ value: 'missing', label: 'Fill missing only' },
		{ value: 'never', label: 'Keep existing tags' }
	];
</script>

<div class="w-80 space-y-3" data-testid="toggle-host">
	<ToggleRow
		label="Write metadata tags"
		description="Apply accepted MusicBrainz tags to audio files."
		bind:checked
		{reserveControl}
	>
		{#snippet control()}
			{#if checked}
				<SelectField bare size="sm" label="Tag policy" {options} bind:value={policy} />
			{/if}
			{#if extraNote}
				<span class="text-xs text-muted">Note</span>
			{/if}
		{/snippet}
	</ToggleRow>
	<p data-testid="following-row">Next setting row</p>
</div>

<!--
	Customize sheet > Tag rules > Lyrics and ReplayGain enrichment card.
-->
<script lang="ts">
	import type { EnrichmentManagementSettings } from '$lib/features/library-management/queries/types';
	import Card from '$lib/ui/Card.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	interface Props {
		enrichment: EnrichmentManagementSettings;
	}

	let { enrichment = $bindable() }: Props = $props();
</script>

<Card as="section" variant="bordered" padding="md">
	<h3 class="text-sm font-semibold">Lyrics and ReplayGain</h3>
	<div class="mt-3 grid gap-4 sm:grid-cols-2">
		<div class="space-y-3">
			<ToggleRow label="Write plain lyrics" bind:checked={enrichment.lyrics.write_plain} />
			<ToggleRow label="Write synced lyrics (.lrc)" bind:checked={enrichment.lyrics.write_synced} />
			<ToggleRow
				label="Preserve existing lyrics"
				bind:checked={enrichment.lyrics.preserve_existing}
			/>
			<ToggleRow
				label="Require lyrics"
				description="Hold the album if LRCLIB has no exact match."
				bind:checked={enrichment.lyrics.required}
			/>
		</div>
		<div class="space-y-3">
			<SelectField
				label="ReplayGain mode"
				options={[
					{ value: 'preserve', label: 'Preserve' },
					{ value: 'fill_missing', label: 'Fill missing' },
					{ value: 'replace', label: 'Replace' }
				]}
				bind:value={enrichment.replaygain.mode}
			/>
			<ToggleRow
				label="Album-aware loudness"
				description="Write both track and album gain/peak tags."
				bind:checked={enrichment.replaygain.album_aware}
			/>
			<ToggleRow
				label="Require ReplayGain"
				description="Hold the album if loudness cannot be measured."
				bind:checked={enrichment.replaygain.required}
			/>
		</div>
	</div>
</Card>

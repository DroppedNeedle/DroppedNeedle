<!--
	Artist images from TheAudioDB: the Artist images row on Settings >
	Metadata. Its fields are part of the advanced record, whose form the page
	holds and shares with Local covers first.
-->
<script lang="ts">
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import type { SettingsSection } from '$lib/ui/settingsSection.svelte';
	import type { AdvancedSettings } from './advanced-settings-types';

	let { section }: { section: SettingsSection<AdvancedSettings> } = $props();
</script>

<QueryBoundary query={section} what="the artist image settings">
	{#snippet children(draft)}
		<div class="flex flex-col gap-4">
			<ToggleRow label="Use TheAudioDB" bind:checked={draft.audiodb_enabled} />
			{#if draft.audiodb_enabled}
				<div class="flex flex-col gap-4 border-t border-line pt-4">
					<SecretField
						label="TheAudioDB key"
						mask={SECRET_MASK}
						placeholder="Empty uses the free key"
						help="The free key allows 30 lookups a minute. A paid key lifts that."
						bind:value={draft.audiodb_api_key}
						error={section.fieldError('audiodb_api_key', 'TheAudioDB key')}
					/>
					<ToggleRow
						label="Search by name when the ID finds nothing"
						bind:checked={draft.audiodb_name_search_fallback}
					/>
					<ToggleRow
						label="Load images straight from TheAudioDB"
						description="Faster. Off sends them through DroppedNeedle, which is more private."
						bind:checked={draft.direct_remote_images_enabled}
					/>
				</div>
			{:else if section.fieldError('audiodb_api_key', 'TheAudioDB key')}
				<p class="text-sm text-error" role="alert">
					{section.fieldError('audiodb_api_key', 'TheAudioDB key')}
				</p>
			{/if}
		</div>
	{/snippet}
</QueryBoundary>

<!--
	The one key another service (a newsletterr instance, say) uses to read
	people's year in review: the Wrapped API row on Settings > Apps and keys.
	A new key stays shown until saved, so it can be copied.
-->
<script lang="ts">
	import { SECRET_MASK } from '$lib/ui/secretMask';
	import {
		createSaveWrappedSettingsMutation,
		getWrappedSettingsQuery,
		type WrappedSettings
	} from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import SecretField from '$lib/ui/SecretField.svelte';
	import { createSettingsSection } from '$lib/ui/settingsSection.svelte';

	const section = createSettingsSection(
		getWrappedSettingsQuery(),
		createSaveWrappedSettingsMutation()
	);

	let keyShown = $state(false);

	// A new key is shown, since it has to be copied into the other service.
	function generateKey(draft: WrappedSettings) {
		keyShown = true;
		const bytes = crypto.getRandomValues(new Uint8Array(32));
		draft.api_key = Array.from(bytes)
			.map((b) => b.toString(16).padStart(2, '0'))
			.join('');
	}
</script>

<p class="text-sm text-muted">
	Paste this key into the other service. It is sent as <code>X-Wrapped-Api-Key</code>; the Wrapped
	API is off while it is empty.
</p>
<QueryBoundary query={section} what="the Wrapped API key">
	{#snippet children(draft)}
		<SecretField
			label="API key"
			mask={SECRET_MASK}
			placeholder="No key set"
			bind:value={draft.api_key}
			bind:revealed={keyShown}
			error={section.fieldError('api_key', 'API key')}
		/>
		<div>
			<Button variant="outline" size="sm" onclick={() => generateKey(draft)}>
				Generate new key
			</Button>
		</div>
		<SaveBar {...section.bar} saveLabel="Save key" />
	{/snippet}
</QueryBoundary>

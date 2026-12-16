<!--
	The storage cap on Settings > Library. It is one field of the download
	policy: a save reads the policy again and sends it with only the cap
	changed.
-->
<script lang="ts">
	import {
		createSaveDownloadPolicyMutation,
		getDownloadPolicyQuery
	} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection, readAgain } from '$lib/ui/settingsSection.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';

	const policyQuery = getDownloadPolicyQuery(() => authStore.isAdmin);
	const cap = createSettingsSection(policyQuery, createSaveDownloadPolicyMutation(), {
		split: {
			owns: (field) => field === 'max_library_size_gb',
			read: () => readAgain(() => policyQuery.refetch())
		},
		// A cleared field is no cap.
		normalize: (policy) => ({ ...policy, max_library_size_gb: policy.max_library_size_gb ?? 0 })
	});
</script>

<QueryBoundary query={cap} what="the storage cap">
	{#snippet children(draft)}
		<div class="max-w-xs">
			<NumberField
				label="Maximum library size (GB)"
				size="sm"
				min={0}
				max={1000000}
				help="0 means no cap. Blocks new downloads, deletes nothing. Upgrades still run."
				bind:value={
					() => draft.max_library_size_gb ?? 0, (next) => (draft.max_library_size_gb = next)
				}
				error={cap.fieldError('max_library_size_gb', 'Maximum library size')}
			/>
		</div>
		<SaveBar {...cap.bar} />
	{/snippet}
</QueryBoundary>

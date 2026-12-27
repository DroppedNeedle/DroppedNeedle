<!--
	The review list's narrowing controls: folder, policy, identification,
	filing dates, order and the two toggles. Each writes straight into the
	shared filters.
-->
<script lang="ts">
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { REVIEW_SORTS, type ReviewFilters } from './reviewFilters.svelte';

	interface Props {
		filters: ReviewFilters;
		roots: { id: string; label: string }[];
	}

	let { filters, roots }: Props = $props();

	const rootOptions = $derived([
		{ value: '', label: 'All folders' },
		...roots.map((root) => ({ value: root.id, label: root.label }))
	]);

	const policyOptions = [
		{ value: '', label: 'Any' },
		{ value: 'automatic', label: 'Automatic' },
		{ value: 'local_metadata', label: 'Local metadata' },
		{ value: 'excluded', label: 'Excluded' }
	];

	const jobStateOptions = [
		{ value: '', label: 'Any' },
		{ value: 'queued', label: 'Queued' },
		{ value: 'running', label: 'Running' },
		{ value: 'deferred', label: 'Waiting to retry' },
		{ value: 'failed', label: 'Failed' },
		{ value: 'attention', label: 'Needs attention' },
		{ value: 'succeeded', label: 'Finished' }
	];
</script>

<div class="flex flex-wrap items-end gap-2 text-sm">
	<SelectField label="Order" size="sm" options={[...REVIEW_SORTS]} bind:value={filters.sort} />
	{#if authStore.isAdmin && roots.length > 1}
		<SelectField label="Folder" size="sm" options={rootOptions} bind:value={filters.rootId} />
	{/if}
	<SelectField
		label="Folder policy"
		size="sm"
		options={policyOptions}
		bind:value={filters.policy}
	/>
	<SelectField
		label="Identification"
		size="sm"
		options={jobStateOptions}
		bind:value={filters.jobState}
	/>
	<label class="grid gap-1 text-xs">
		<span>Filed from</span>
		<Input type="date" size="sm" label="Filed from" bind:value={filters.filedFrom} />
	</label>
	<label class="grid gap-1 text-xs">
		<span>Filed to</span>
		<Input type="date" size="sm" label="Filed to" bind:value={filters.filedTo} />
	</label>
	<label class="label cursor-pointer gap-2 pb-1 text-xs">
		<input type="checkbox" class="checkbox checkbox-sm" bind:checked={filters.withCandidates} />
		Only with candidates
	</label>
	<label class="label cursor-pointer gap-2 pb-1 text-xs">
		<input type="checkbox" class="checkbox checkbox-sm" bind:checked={filters.hideActiveJobs} />
		Hide albums still being matched
	</label>
</div>

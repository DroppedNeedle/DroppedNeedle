<script lang="ts">
	import { serviceStatusStore } from '$lib/stores/serviceStatus';
	import { fromStore } from 'svelte/store';
	import { TriangleAlert, X } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { PROVIDER_NAMES } from '$lib/utils/serviceError';

	const status = fromStore(serviceStatusStore);

	let dismissed = $state(false);

	const degradedSources = $derived(Object.keys(status.current));
	const hasDegradation = $derived(degradedSources.length > 0 && !dismissed);

	const sourceLabel = $derived(degradedSources.map((s) => PROVIDER_NAMES[s] ?? s).join(', '));

	const verb = $derived(degradedSources.length > 1 ? 'are' : 'is');

	$effect(() => {
		if (degradedSources.length > 0) dismissed = false;
	});
</script>

{#if hasDegradation}
	<div
		class="shrink-0 border-b border-edge bg-base-200 px-4 py-2 text-sm sm:px-6 lg:px-8"
		role="status"
	>
		<div class="mx-auto flex max-w-7xl items-center gap-2.5">
			<TriangleAlert class="h-4 w-4 shrink-0 text-warning" aria-hidden="true" />
			<span class="min-w-0 flex-1">
				{sourceLabel}
				{verb} unavailable, so some results may be missing
			</span>
			<IconButton
				size="xs"
				class="[@media(pointer:coarse)]:size-11"
				icon={X}
				label="Dismiss"
				onclick={() => (dismissed = true)}
			/>
		</div>
	</div>
{/if}

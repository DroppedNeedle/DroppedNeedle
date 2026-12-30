<!--
	Paper ledger loading placeholder while a Sonic Journey route is being computed.
-->
<script lang="ts">
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
</script>

<div role="status" aria-busy="true" aria-label="Charting sonic journey">
	<PaperPanel>
		{#snippet head()}
			<div class="dn-journey-skeleton__head">
				<div class="flex flex-wrap gap-6">
					<div class="space-y-1.5">
						<div class="skeleton h-6 w-12 rounded"></div>
						<div class="skeleton h-3 w-10 rounded"></div>
					</div>
					<div class="space-y-1.5">
						<div class="skeleton h-6 w-12 rounded"></div>
						<div class="skeleton h-3 w-10 rounded"></div>
					</div>
					<div class="space-y-1.5">
						<div class="skeleton h-6 w-14 rounded"></div>
						<div class="skeleton h-3 w-16 rounded"></div>
					</div>
				</div>
				<div class="flex gap-2">
					<div class="skeleton h-8 w-28 rounded-btn"></div>
					<div class="skeleton h-8 w-28 rounded-btn"></div>
				</div>
			</div>
		{/snippet}
		<div class="divide-y divide-paper-border">
			{#each Array(5) as _, i (i)}
				<div class="flex items-center gap-3 px-5 py-3">
					<div class="skeleton h-3 w-6 rounded"></div>
					<div class="skeleton size-11 shrink-0 rounded-none"></div>
					<div class="min-w-0 flex-1 space-y-1.5">
						<div class="skeleton h-4 w-44 max-w-full rounded"></div>
						<div class="skeleton h-3 w-28 max-w-full rounded"></div>
					</div>
					<div class="skeleton h-3 w-10 rounded"></div>
				</div>
			{/each}
		</div>
	</PaperPanel>
	<span class="sr-only">Charting stepping stones across your library</span>
</div>

<style>
	.dn-journey-skeleton__head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.875rem;
		padding: 0.75rem 1.25rem;
		border-bottom: 1px solid var(--dn-paper-border);
	}
</style>

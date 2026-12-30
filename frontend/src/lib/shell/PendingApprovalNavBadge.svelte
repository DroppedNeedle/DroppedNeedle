<script lang="ts">
	import { getPendingApprovalCountQuery } from '$lib/features/following/queries/AdminApprovalsQueries.svelte';

	const query = getPendingApprovalCountQuery(() => true);
	const count = $derived(query.data?.count ?? 0);
</script>

{#if count > 0}
	<span
		class="pointer-events-none absolute -top-2 -right-2 inline-flex h-[1.125rem] min-w-[1.125rem] items-center justify-center rounded-full bg-info px-1 text-xs leading-none font-bold text-info-content tabular-nums"
		aria-label="{count} pending approvals"
	>
		{count > 9 ? '9+' : count}
	</span>
{/if}

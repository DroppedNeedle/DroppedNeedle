<script lang="ts">
	// separate component, not layout-script state: createQuery needs the
	// QueryProvider context, which the layout itself renders. Sits as the
	// right-hand circle of the overlapping badge pair on the Following link
	// (left = new releases, right = concerts).
	import { getUnseenConcertsCountQuery } from '$lib/features/following/queries/FollowBadgeQueries.svelte';

	const query = getUnseenConcertsCountQuery();
	const count = $derived(query.data?.count ?? 0);
</script>

{#if count > 0}
	<span
		class="pointer-events-none absolute -top-2 -right-2 inline-flex h-[1.125rem] min-w-[1.125rem] translate-x-[85%] items-center justify-center rounded-full bg-info px-1 text-xs leading-none font-bold text-info-content tabular-nums"
		aria-label="{count} upcoming concerts from followed artists"
	>
		{count > 9 ? '9+' : count}
	</span>
{/if}

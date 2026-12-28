<script lang="ts">
	// separate component, not layout-script state: createQuery needs the
	// QueryProvider context, which the layout itself renders
	import { getUnseenNewReleasesCountQuery } from '$lib/features/following/queries/FollowBadgeQueries.svelte';

	const query = getUnseenNewReleasesCountQuery();
	const count = $derived(query.data?.count ?? 0);
</script>

{#if count > 0}
	<span
		class="pointer-events-none absolute -top-2 -right-2 inline-flex h-[1.125rem] min-w-[1.125rem] items-center justify-center rounded-full bg-action px-1 text-xs leading-none font-bold text-action-content tabular-nums"
		aria-label="{count} new releases from followed artists"
	>
		{count > 9 ? '9+' : count}
	</span>
{/if}

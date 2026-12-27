<!-- A destination's live badge, drawn in the style of the nav it sits in. -->
<script lang="ts">
	import { CircleArrowUp } from 'lucide-svelte';
	import { syncStatus } from '$lib/stores/syncStatus.svelte';
	import ConcertsNavBadge from '$lib/shell/ConcertsNavBadge.svelte';
	import DownloadsNavBadge from '$lib/shell/DownloadsNavBadge.svelte';
	import NewReleasesNavBadge from '$lib/shell/NewReleasesNavBadge.svelte';
	import PendingApprovalNavBadge from '$lib/shell/PendingApprovalNavBadge.svelte';
	import CheckAlbumsNavBadge from '$lib/shell/CheckAlbumsNavBadge.svelte';
	import type { NavBadge } from './navItems';

	interface Props {
		badge: NavBadge;
		place: 'sidebar' | 'bottom' | 'more';
		updateAvailable: boolean;
	}

	let { badge, place, updateAvailable }: Props = $props();
</script>

{#if badge === 'library-sync'}
	{#if syncStatus.isActive}
		{#if place === 'bottom'}
			<span
				class="droppedneedle-bottom-nav__dot droppedneedle-bottom-nav__dot--action"
				aria-label="Library sync in progress"
			></span>
		{:else}
			<span
				class="pointer-events-none absolute -top-1 -right-1 size-2.5 rounded-full bg-action ring-2 ring-base-100"
				aria-label="Library sync in progress"
			></span>
		{/if}
	{/if}
{:else if badge === 'downloads'}
	<DownloadsNavBadge />
{:else if badge === 'following'}
	<!-- an overlapping pair: new releases left, concerts right -->
	<ConcertsNavBadge />
	<NewReleasesNavBadge />
{:else if badge === 'approvals'}
	<PendingApprovalNavBadge />
{:else if badge === 'check-albums'}
	<CheckAlbumsNavBadge />
{:else if badge === 'update' && updateAvailable}
	{#if place === 'bottom'}
		<span
			class="droppedneedle-bottom-nav__dot droppedneedle-bottom-nav__dot--info"
			aria-label="Update available"
		></span>
	{:else}
		<span
			class="pointer-events-none absolute -top-1.5 -right-1.5 flex h-4 w-4 items-center justify-center rounded-full bg-info text-info-content ring-1 ring-base-100"
			aria-label="Update available"
		>
			<CircleArrowUp class="h-3 w-3" aria-hidden="true" />
		</span>
	{/if}
{/if}

<style>
	.droppedneedle-bottom-nav__dot {
		pointer-events: none;
		position: absolute;
		top: -0.2rem;
		right: -0.35rem;
		width: 0.625rem;
		height: 0.625rem;
		border: 2px solid var(--color-base-100);
		border-radius: 9999px;
	}
	.droppedneedle-bottom-nav__dot--action {
		background: var(--dn-action);
	}
	.droppedneedle-bottom-nav__dot--info {
		background: var(--color-info);
	}
</style>

<script lang="ts">
	import type { HistoryRequester } from '$lib/features/requests/queries/historyQuery';
	import { goto } from '$app/navigation';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import { page } from '$app/state';
	import { Bell, Download, History, Radar, Search, ShieldCheck, TrendingUp } from 'lucide-svelte';
	import {
		getActiveRequestCountQuery,
		getActiveRequestsQuery
	} from '$lib/features/requests/queries/RequestQueries.svelte';
	import { liveRequestStatus } from '$lib/features/requests/queries/liveStatus';
	import { authStore } from '$lib/stores/authStore.svelte';
	import ActiveTab from '$lib/features/requests/components/ActiveTab.svelte';
	import ApprovalsTab from '$lib/features/requests/components/ApprovalsTab.svelte';
	import AutoDownloadTab from '$lib/features/requests/components/AutoDownloadTab.svelte';
	import HistoryTab from '$lib/features/requests/components/HistoryTab.svelte';
	import UpgradesTab from '$lib/features/requests/components/UpgradesTab.svelte';
	import WantedTab from '$lib/features/requests/components/WantedTab.svelte';
	import type { RequestsTab } from '$lib/features/requests/components/requestItems';

	function tabFromUrl(param: string | null): RequestsTab {
		switch (param) {
			case 'history':
			case 'wanted':
				return param;
			case 'approvals':
			case 'auto-download':
				return authStore.isAdmin ? param : 'active';
			case 'upgrades':
				return authStore.isTrusted ? param : 'active';
			default:
				return 'active';
		}
	}

	// The URL names the open tab, so a sidebar link or a reload lands on it.
	// A click switches at once and rewrites the URL to match, through `goto`:
	// `replaceState` leaves `page.url` behind, and the sidebar highlights from it.
	let activeTab = $derived(tabFromUrl(page.url.searchParams.get('tab')));

	function switchTab(tab: RequestsTab) {
		activeTab = tab;
		const url = new URL(page.url);
		url.searchParams.set('tab', tab);
		void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
	}

	// Active and History share the requester filter; History starts over on each pick.
	let requester = $state<HistoryRequester | ''>('');
	let requesterPicks = $state(0);
	function pickRequester(value: HistoryRequester | '') {
		requester = value;
		requesterPicks += 1;
	}

	// The header's counts show on every tab, so the page reads the list itself.
	const activeListQuery = getActiveRequestsQuery(() => !!authStore.user?.id);
	const activeSummary = $derived.by(() => {
		const items = activeListQuery.data?.items ?? [];
		return {
			count: activeListQuery.data?.count ?? items.length,
			downloading: items.filter((i) => liveRequestStatus(i) === 'downloading').length,
			searching: items.filter((i) => {
				if (i.waiting_reason) return false;
				const status = liveRequestStatus(i);
				return status === 'pending' || status === 'queued';
			}).length,
			fetching: activeListQuery.isFetching
		};
	});
	let counts = $state({ history: 0, wanted: 0, approvals: 0, auto: 0, upgrades: 0 });

	// The badge reads the cheap count endpoint and falls back to the list while it loads.
	const activeCountQuery = getActiveRequestCountQuery(() => !!authStore.user?.id);
	const activeBadgeCount = $derived(activeCountQuery.data?.count ?? activeSummary.count);

	interface TabEntry extends TabItem<RequestsTab> {
		show: boolean;
	}

	const tabs = $derived<TabItem<RequestsTab>[]>(
		(
			[
				{
					id: 'active',
					label: 'Active',
					icon: Download,
					count: activeBadgeCount > 0 ? activeBadgeCount : null,
					show: true
				},
				{
					id: 'history',
					label: 'History',
					icon: History,
					count: counts.history > 0 ? counts.history : null,
					show: true
				},
				{
					id: 'wanted',
					label: 'Wanted',
					icon: Radar,
					count: counts.wanted > 0 ? counts.wanted : null,
					show: true
				},
				{
					id: 'approvals',
					label: 'Approvals',
					icon: ShieldCheck,
					count: counts.approvals > 0 ? counts.approvals : null,
					show: authStore.isAdmin
				},
				{
					id: 'auto-download',
					label: 'Auto-downloads',
					icon: Bell,
					count: counts.auto > 0 ? counts.auto : null,
					show: authStore.isAdmin
				},
				{
					id: 'upgrades',
					label: 'Upgrades',
					icon: TrendingUp,
					count: counts.upgrades > 0 ? counts.upgrades : null,
					show: authStore.isTrusted
				}
			] satisfies TabEntry[]
		).filter((tab) => tab.show)
	);
</script>

<svelte:head>
	<title>Requests - DroppedNeedle</title>
</svelte:head>

<div class="min-h-[calc(100vh-200px)]">
	<ListPageHeader
		title="Requests"
		lede="What you've asked for and where each one stands"
		ticket="DN / CC 3.2"
		stroke
		actions={activeSummary.downloading + activeSummary.searching > 0 ? inFlight : undefined}
	/>

	<div class="px-4 pb-12 sm:px-6 lg:px-8">
		<Tabs
			{tabs}
			selected={activeTab}
			onselect={switchTab}
			label="Requests"
			idPrefix="requests"
			look="caps"
			scroll
			class="mb-7 w-full border-b border-line scrollbar-hide"
		>
			{#snippet tab(item, open)}
				{#if item.icon}<item.icon class="size-4 shrink-0" aria-hidden="true" />{/if}
				{item.label}
				{#if item.count != null}
					<span class="font-mono text-xs tabular-nums opacity-80">
						{item.count.toLocaleString()}
					</span>
				{/if}
				{#if item.id === 'active' && open && activeSummary.fetching}
					<span class="rq-tab__dot" aria-hidden="true"></span>
				{/if}
			{/snippet}

			<ActiveTab bind:requester={() => requester, pickRequester} active={activeTab === 'active'} />
			<HistoryTab
				bind:requester={() => requester, pickRequester}
				{requesterPicks}
				active={activeTab === 'history'}
				oncount={(n) => (counts.history = n)}
			/>
			<WantedTab active={activeTab === 'wanted'} oncount={(n) => (counts.wanted = n)} />
			{#if authStore.isAdmin}
				<ApprovalsTab
					active={activeTab === 'approvals'}
					oncount={(n) => (counts.approvals = n)}
					autoCount={counts.auto}
					onopenauto={() => switchTab('auto-download')}
				/>
				<AutoDownloadTab
					active={activeTab === 'auto-download'}
					oncount={(n) => (counts.auto = n)}
				/>
			{/if}
			{#if authStore.isTrusted}
				<UpgradesTab active={activeTab === 'upgrades'} oncount={(n) => (counts.upgrades = n)} />
			{/if}
		</Tabs>
	</div>
</div>

{#snippet inFlight()}
	<span class="rq-flight">
		<Download class="size-5" aria-hidden="true" />
		{activeSummary.downloading} downloading
	</span>
	<span class="rq-flight" class:rq-flight--warning={activeSummary.searching > 0}>
		<Search class="size-5" aria-hidden="true" />
		{activeSummary.searching} searching
	</span>
{/snippet}

<style>
	/* the in-flight counts: plain status in the header buttons' shape */
	.rq-flight {
		display: inline-flex;
		align-items: center;
		gap: 0.625rem;
		height: 2.875rem;
		padding-inline: 1.125rem;
		border: 2px solid var(--color-base-content);
		border-radius: 0.625rem;
		font-family: var(--font-display);
		font-size: 1.1875rem;
		letter-spacing: 0.04em;
		text-transform: uppercase;
		white-space: nowrap;
		color: var(--color-base-content);
		font-synthesis: none;
	}
	.rq-flight--warning {
		border-color: var(--color-warning);
		color: var(--color-warning);
	}

	.rq-tab__dot {
		width: 6px;
		height: 6px;
		border-radius: 50%;
		background-color: var(--dn-title);
		animation: rq-pulse 1.5s ease-in-out infinite;
	}
	@keyframes rq-pulse {
		0%,
		100% {
			opacity: 0.3;
			transform: scale(0.8);
		}
		50% {
			opacity: 1;
			transform: scale(1.2);
		}
	}

	@media (max-width: 767px) {
		.rq-flight {
			height: 2.25rem;
			justify-content: center;
			gap: 0.375rem;
			padding-inline: 0.5rem;
			font-size: 0.9375rem;
		}
		.rq-flight :global(svg) {
			width: 1rem;
			height: 1rem;
		}
	}
</style>

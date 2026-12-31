<script lang="ts">
	import { settingsPagePath } from '$lib/features/settings/state/settingsPages';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';

	import { Download, PackageOpen } from 'lucide-svelte';

	import DownloadQueue from '$lib/features/downloads/components/DownloadQueue.svelte';
	import DiscoveryBatchList from '$lib/features/discover/components/DiscoveryBatchList.svelte';
	import DropImportJobList from '$lib/features/downloads/components/DropImportJobList.svelte';
	import DropImportZone from '$lib/features/downloads/components/DropImportZone.svelte';
	import HeldSection from '$lib/features/downloads/components/HeldSection.svelte';
	import { parseHeldEntryId } from '$lib/features/downloads/queries/heldFilters';
	import { getHeldEntriesInfiniteQuery } from '$lib/features/downloads/queries/HeldQueries.svelte';
	import { dedupeById } from '$lib/utils/dedupe';
	import ImportFolderLine from '$lib/features/settings/components/ImportFolderLine.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { getIntegrationStatusQuery } from '$lib/features/home/queries/home.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';

	type Tab = 'queue' | 'import';

	const integrationStatus = getIntegrationStatusQuery();

	const isAdmin = $derived(authStore.isAdmin);
	const canImport = $derived(authStore.isTrusted);
	const loaded = $derived(!integrationStatus.isLoading);
	const configured = $derived(integrationStatus.data?.download_client ?? false);
	// Files kept for a decision stay reachable while no download source is on;
	// with one on, the queue lists them. A ?held=<id> deep link narrows to it.
	const heldEntryId = $derived(parseHeldEntryId(page.url.searchParams.get('held')));
	const heldQuery = getHeldEntriesInfiniteQuery(
		() => ({ all: isAdmin, entryId: heldEntryId }),
		() => loaded && !configured
	);
	const heldPages = $derived(heldQuery.data?.pages ?? []);
	const held = $derived(dedupeById(heldPages.flatMap((page) => page.items)));
	const heldTotal = $derived(heldPages[0]?.total ?? held.length);
	const heldLoading = $derived(heldQuery.isPending);

	const activeTab = $derived<Tab>(
		page.url.searchParams.get('tab') === 'import' ? 'import' : 'queue'
	);
	let showAllImports = $state(false);

	const tabs: TabItem<Tab>[] = [
		{ id: 'queue', label: 'Queue', icon: Download },
		{ id: 'import', label: 'Import', icon: PackageOpen }
	];

	function switchTab(id: Tab) {
		const url = new URL(page.url);
		if (id === 'import') url.searchParams.set('tab', 'import');
		else url.searchParams.delete('tab');
		if (url.href !== page.url.href) {
			void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
		}
	}

	function clearHeldFilter() {
		const url = new URL(page.url);
		url.searchParams.delete('held');
		if (url.href !== page.url.href) {
			void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
		}
	}
</script>

<svelte:head>
	<title>Downloads - DroppedNeedle</title>
</svelte:head>

{#snippet panelBody()}
	{#if activeTab === 'import' && canImport}
		<div class="space-y-6">
			<DropImportZone />
			<ImportFolderLine />
			{#if isAdmin}
				<div class="dl-everyone">
					<ToggleRow label="Show everyone's imports" bind:checked={showAllImports} />
				</div>
			{/if}
			<DropImportJobList showAll={showAllImports} />
		</div>
	{:else if !loaded}
		<div class="space-y-4" role="status" aria-busy="true" aria-label="Loading downloads">
			<div class="skeleton h-5 w-80 max-w-full rounded"></div>
			<div class="skeleton h-40 w-full rounded-box"></div>
			<div class="skeleton h-24 w-full rounded-box"></div>
		</div>
	{:else if !configured}
		<div class="space-y-9">
			{#if isAdmin}
				<EmptyState
					icon={Download}
					title="Download client not configured"
					description="Connect a download client to request albums."
					ctaLabel="Set up a download source"
					ctaHref={settingsPagePath('sources')}
				/>
			{:else}
				<EmptyState
					icon={Download}
					title="Download client not configured"
					description="Contact your admin to configure the download client."
				/>
			{/if}
			{#if held.length > 0 || heldEntryId != null || heldLoading || heldQuery.isError}
				<HeldSection
					id="queue-to-decide"
					entries={held}
					total={heldTotal}
					hasMore={heldQuery.hasNextPage}
					loadingMore={heldQuery.isFetchingNextPage}
					loadMoreError={heldQuery.isFetchNextPageError}
					onloadmore={() => void heldQuery.fetchNextPage()}
					{heldEntryId}
					loading={heldLoading}
					error={heldQuery.isError}
					onretry={() => void heldQuery.refetch()}
					onshowall={clearHeldFilter}
				/>
			{/if}
		</div>
	{:else}
		<DownloadQueue />
		<DiscoveryBatchList />
	{/if}
{/snippet}

<div class="min-h-[calc(100vh-200px)]">
	<ListPageHeader title="Downloads" compact snugTitle />

	<div class="px-4 pb-10 sm:px-6 lg:px-8">
		{#if canImport}
			<Tabs
				{tabs}
				selected={activeTab}
				onselect={switchTab}
				label="Downloads"
				idPrefix="downloads"
				look="caps"
				scroll
				class="mb-6 w-full border-b border-line"
			>
				{@render panelBody()}
			</Tabs>
		{:else}
			{@render panelBody()}
		{/if}
	</div>
</div>

<style>
	.dl-everyone {
		max-width: 17rem;
		margin-left: auto;
	}
</style>

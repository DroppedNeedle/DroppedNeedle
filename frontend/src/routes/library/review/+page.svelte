<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import PageHeader from '$lib/ui/PageHeader.svelte';
	import DuplicateAlbums from '$lib/features/library-management/components/DuplicateAlbums.svelte';
	import ReviewQueue from '$lib/features/library/components/ReviewQueue.svelte';
	import UnconfirmedAlbums, {
		type WaitingView
	} from '$lib/features/library/components/UnconfirmedAlbums.svelte';
	import { ReviewFilters } from '$lib/features/library/components/review/reviewFilters.svelte';
	import { getLibraryStatsQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import Tabs from '$lib/ui/Tabs.svelte';

	type Tab = WaitingView | 'reviews' | 'duplicates';

	// The address holds the open list: ?view=unmatched, ?view=looks_wrong, or
	// ?view=duplicates for those lists, the review list's view, filters and
	// order (?review=<id> opens one review first), and ?focus=<album id> for
	// the row to come back to after comparing an album's editions.
	const VIEWS: Array<WaitingView | 'duplicates'> = [
		'unconfirmed',
		'unmatched',
		'looks_wrong',
		'duplicates'
	];
	let tab = $derived<Tab>(
		ReviewFilters.inAddress(page.url.searchParams)
			? 'reviews'
			: (VIEWS.find((view) => view === page.url.searchParams.get('view')) ?? 'unconfirmed')
	);
	const focusId = $derived(page.url.searchParams.get('focus'));
	const stats = getLibraryStatsQuery();

	const tabs = $derived([
		{ id: 'unconfirmed' as Tab, label: 'Best guess', count: stats.data?.guess_count },
		{ id: 'unmatched' as Tab, label: 'Not found', count: stats.data?.not_found_count },
		{ id: 'looks_wrong' as Tab, label: 'Looks wrong', count: stats.data?.looks_wrong_count },
		{ id: 'reviews' as Tab, label: 'Needs you', count: stats.data?.review_count },
		{ id: 'duplicates' as Tab, label: 'Duplicates' }
	]);

	function show(next: Tab): void {
		tab = next;
		const url = new URL(page.url);
		url.searchParams.delete('focus');
		if (next === 'reviews') {
			url.searchParams.delete('view');
		} else {
			ReviewFilters.clearFrom(url);
			if (next === 'unconfirmed') url.searchParams.delete('view');
			else url.searchParams.set('view', next);
		}
		void goto(url, { replaceState: true, keepFocus: true, noScroll: true });
	}
</script>

<svelte:head><title>Check albums - DroppedNeedle</title></svelte:head>

<div class="min-h-[calc(100vh-200px)]">
	<PageHeader
		subtitle="We're not sure which edition these are. They still play. Files stay untouched until you say."
		backHref="/library"
		backLabel="Back to library"
	>
		{#snippet title()}Check albums{/snippet}
	</PageHeader>
	<div class="mx-auto max-w-[96rem] space-y-4 px-4 pb-12 sm:px-6 lg:px-8">
		<Tabs
			{tabs}
			selected={tab}
			onselect={show}
			label="Check albums"
			idPrefix="check-albums"
			look="border"
			scroll
		>
			{#if tab === 'reviews'}
				<ReviewQueue />
			{:else if tab === 'duplicates'}
				<DuplicateAlbums embedded />
			{:else}
				{#key tab}
					<UnconfirmedAlbums view={tab} focus={focusId} />
				{/key}
			{/if}
		</Tabs>
	</div>
</div>

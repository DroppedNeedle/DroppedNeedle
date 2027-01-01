<!--
	The search pages' header: "Search results for" over the query in the list
	header's giant title, and the four tabs under it. With no query it is
	the plain "Search" title. A link has no tabs: only the All page reads it
	as a link.
-->
<script lang="ts">
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import PageTabs, { type PageTab } from '$lib/ui/PageTabs.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { isLinkQuery } from './searchStatus';

	type Tab = 'all' | 'artists' | 'albums' | 'tracks' | 'labels';

	interface Props {
		query: string;
		current: Tab;
	}

	let { query, current }: Props = $props();

	const tabs: { id: Tab; label: string; path: string }[] = [
		{ id: 'all', label: 'All', path: '/search' },
		{ id: 'artists', label: 'Artists', path: '/search/artists' },
		{ id: 'albums', label: 'Albums', path: '/search/albums' },
		{ id: 'tracks', label: 'Songs', path: '/search/tracks' },
		{ id: 'labels', label: 'Labels', path: '/search/labels' }
	];

	const hasQuery = $derived(query.length > 0);
	const showTabs = $derived(hasQuery && !isLinkQuery(query));
	const pageTabs = $derived<PageTab[]>(
		tabs.map((tab) => ({
			id: tab.id,
			label: tab.label,
			href: withBasePath(`${tab.path}?q=${encodeURIComponent(query)}`)
		}))
	);
</script>

<svelte:head><title>{hasQuery ? `Search: ${query}` : 'Search'} - DroppedNeedle</title></svelte:head>

{#snippet tabsRow()}
	<PageTabs tabs={pageTabs} {current} label="Search results" />
{/snippet}

<ListPageHeader
	title={hasQuery ? query : 'Search'}
	eyebrow={hasQuery ? 'Search results for' : undefined}
	fitTitle={hasQuery}
	ticket="DN / CC 3.2 - SRCH"
	below={showTabs ? tabsRow : undefined}
/>

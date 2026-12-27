<script lang="ts">
	import { untrack, type Snippet } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { withBasePath } from '$lib/utils/basePath';
	import { shouldFollowRowClick } from '$lib/utils/rowClick';
	import MediaTileSkeleton from '$lib/media/MediaTileSkeleton.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import LocalIdentityBadge from '$lib/features/library/components/LocalIdentityBadge.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import LibraryViewSwitch, { readView } from './LibraryViewSwitch.svelte';
	import NobodyEmpty from './NobodyEmpty.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import ColumnHeading from '$lib/ui/ColumnHeading.svelte';
	import LibraryColumns, { readColumns } from './LibraryColumns.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ScrollRail from '$lib/ui/ScrollRail.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import VirtualRows, { type VirtualRange } from '$lib/ui/VirtualRows.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import {
		getLibraryArtistBlocksQuery,
		getLibraryArtistLettersQuery,
		libraryArtistParams
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import type {
		ArtistSort,
		LibraryArtistScope,
		ArtistView,
		PlayStatView
	} from '$lib/features/library/queries/types';
	import { artistHref } from '$lib/utils/entityRoutes';
	import { authStore } from '$lib/stores/authStore.svelte';
	import {
		Disc3,
		LayoutGrid,
		List,
		Mic,
		Search,
		SlidersHorizontal,
		UsersRound,
		X
	} from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ActiveRuleStrip from '$lib/features/library/components/rules/ActiveRuleStrip.svelte';
	import RuleFilterSheet from '$lib/features/library/components/rules/RuleFilterSheet.svelte';
	import type { AnyRuleGroup } from '$lib/features/library/state/rules/types';
	import { encodeRuleGroupParam, parseRuleGroupParam } from '$lib/features/library/state/rules/url';
	import LibraryFilterMenu, {
		type RatingMode,
		type TracksMode
	} from '$lib/features/library/components/LibraryFilterMenu.svelte';
	import {
		keepFilter,
		keptFilter,
		rememberFilters
	} from '$lib/features/library/state/rememberedFilters.svelte';

	interface Props {
		mode: 'all' | 'favorites';
		tabs?: Snippet;
		restoreTop?: number | null;
		ontopchange?: (top: number) => void;
		onrestorehandled?: () => void;
	}

	let { mode, tabs, restoreTop = null, ontopchange, onrestorehandled }: Props = $props();

	const SEARCH_DEBOUNCE_MS = 300;
	// Artists are read in blocks by their position in the list.
	const BLOCK = 60;
	const LINE_PITCH = 230;

	// `hearted` is the favourites' own order: the newest heart first.
	type Sort = ArtistSort | 'hearted';

	const columnLabels = {
		releases: 'Releases',
		tracks: 'Tracks',
		added: 'Date added',
		plays: 'My plays',
		serverPlays: 'Server plays',
		lastPlayed: 'Last played'
	};
	type Column = keyof typeof columnLabels;
	const canSeeServerPlays = $derived(authStore.isAdmin);
	const tableLayout = $derived(page.url.searchParams.get('layout') === 'list');
	const columns = $derived(
		readColumns<Column>(page.url.searchParams.get('columns'), columnLabels, [
			'releases',
			'added',
			'plays'
		]).filter((column) => column !== 'serverPlays' || canSeeServerPlays)
	);
	// The table's columns stand side by side from a laptop's width; narrower,
	// each row is the name over one line of the chosen columns.
	const wide = new MediaQuery('min-width: 1024px');
	const tableColumns = $derived(
		`minmax(9rem, 1fr) ${columns.map(() => 'minmax(5.5rem, 8rem)').join(' ')}`
	);
	// Below this the table scrolls sideways in its box rather than crush a column.
	const tableMinimum = $derived(`${11 + columns.length * 6}rem`);
	const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' });

	const initialMode = untrack(() => mode);
	// Each list starts on the order this browser last chose on it, read before the
	// first render so the first load uses it. All Artists with Favourites only on keeps none.
	const sortList = initialMode === 'favorites' ? 'favorite-artist-sort' : 'artist-sort';
	let keptSort = $state({
		sort: keptFilter(sortList, 'sort'),
		order: keptFilter(sortList, 'order')
	});

	const browse = $derived.by(() => {
		const view = page.url.searchParams.get('view') === 'contributors' ? 'contributors' : 'albums';
		const scope: LibraryArtistScope = view === 'contributors' ? 'contributors' : 'album_artists';
		const favorites = mode === 'favorites' || page.url.searchParams.get('favorites') === '1';
		const rawSort = page.url.searchParams.get('sort');
		const validSorts: Sort[] = [
			...(favorites ? (['hearted'] as const) : []),
			'my_plays',
			...(canSeeServerPlays ? (['server_plays'] as const) : []),
			...(scope === 'contributors'
				? (['name', 'appearance_count', 'date_added'] as const)
				: (['name', 'album_count', 'date_added'] as const))
		];
		const valid = (sort: string | null): sort is Sort => validSorts.some((each) => each === sort);
		const kept = mode === 'favorites' || !favorites ? keptSort : null;
		// A kept order goes with its kept sort, never with a sort the address names.
		let sortBy: Sort = favorites ? 'hearted' : 'name';
		let order = page.url.searchParams.get('order');
		if (valid(rawSort)) sortBy = rawSort;
		else if (kept && valid(kept.sort)) [sortBy, order] = [kept.sort, kept.order];
		return {
			view,
			scope,
			favorites,
			q: page.url.searchParams.get('q') ?? '',
			minTracks: Math.max(1, Number(page.url.searchParams.get('min_tracks')) || 1),
			tracksMode: (page.url.searchParams.get('tracks_mode') === 'below'
				? 'below'
				: 'atLeast') as TracksMode,
			rating: Math.min(5, Math.max(0, Number(page.url.searchParams.get('rating')) || 0)),
			ratingMode: (page.url.searchParams.get('rating_mode') === 'at_most'
				? 'atMost'
				: 'atLeast') as RatingMode,
			sortBy,
			sortOrder: order === 'desc' ? 'desc' : 'asc'
		} as const;
	});

	const labels = $derived.by((): Partial<Record<Column, string>> => {
		const out: Partial<Record<Column, string>> = {
			...columnLabels,
			...(browse.scope === 'contributors' ? { tracks: 'Appearances' } : {})
		};
		if (!canSeeServerPlays) delete out.serverPlays;
		return out;
	});
	// The columns a heading sorts by; the others have no server order.
	const columnSort = $derived<Partial<Record<Column, ArtistSort>>>({
		releases: browse.scope === 'album_artists' ? 'album_count' : 'appearance_count',
		added: 'date_added',
		plays: 'my_plays',
		serverPlays: 'server_plays'
	});
	const ruleGroup = $derived(parseRuleGroupParam(page.url.searchParams.get('rules'), 'artists'));
	const encodedRuleGroup = $derived(encodeRuleGroupParam(ruleGroup));
	let rulesOpen = $state(false);

	const params = $derived({
		sortBy: browse.sortBy,
		sortOrder: browse.sortOrder,
		q: browse.q,
		scope: browse.scope,
		minTracks: browse.minTracks,
		tracksBelow: browse.tracksMode === 'below',
		rating: browse.rating,
		ratingMode: browse.ratingMode === 'atMost' ? ('at_most' as const) : ('at_least' as const),
		favorites: browse.favorites,
		...(encodedRuleGroup ? { ruleGroup: encodedRuleGroup } : {}),
		// Asked for with the table whatever its columns, so ticking one keeps the list in place.
		includePlayStats: tableLayout,
		includeServerPlays: tableLayout && canSeeServerPlays
	});
	rememberFilters(
		initialMode === 'favorites' ? 'favorite-artists' : 'artists',
		['min_tracks', 'tracks_mode', 'rating', 'rating_mode', 'layout', 'columns'],
		{ skipRestoreWhen: ['rules'] }
	);
	const filtered = $derived(browse.minTracks > 1 || browse.rating > 0 || ruleGroup !== null);

	// Favourites are always the caller's own.
	const view = $derived(mode === 'all' ? readView(page.url.searchParams) : undefined);
	const artistParams = $derived(libraryArtistParams({ ...params, view }, BLOCK));
	const named = $derived(browse.sortBy === 'name');

	let range = $state<VirtualRange>({ start: 0, end: 0, top: 0 });
	// The blocks the mounted tiles fall in, and always the first, which
	// carries the totals.
	const offsets = $derived.by(() => {
		const out = [0];
		const last = Math.max(0, range.end - 1);
		for (let at = Math.floor(range.start / BLOCK) * BLOCK; at <= last; at += BLOCK) {
			if (at > 0) out.push(at);
		}
		return out;
	});
	const blocks = getLibraryArtistBlocksQuery(
		() => artistParams,
		() => offsets
	);
	const firstBlock = $derived(blocks[0]);
	const lettersQuery = getLibraryArtistLettersQuery(
		() => artistParams,
		() => named
	);

	function artistAt(index: number): ArtistView | undefined {
		const at = Math.floor(index / BLOCK) * BLOCK;
		return blocks[offsets.indexOf(at)]?.data?.items[index - at];
	}

	function playsAt(index: number, artist: ArtistView): PlayStatView | undefined {
		const at = Math.floor(index / BLOCK) * BLOCK;
		return blocks[offsets.indexOf(at)]?.data?.play_stats?.[artist.id];
	}

	function serverPlaysAt(index: number, artist: ArtistView): number | undefined {
		const at = Math.floor(index / BLOCK) * BLOCK;
		const totals = blocks[offsets.indexOf(at)]?.data?.server_plays;
		return totals ? (totals[artist.id] ?? 0) : undefined;
	}

	function counted(count: number, one: string, many: string): string {
		return `${count.toLocaleString()} ${count === 1 ? one : many}`;
	}

	// A column's value in the table, or with its words on a narrow row,
	// where an unknown value is left out.
	function cell(
		column: Column,
		artist: ArtistView,
		plays: PlayStatView | undefined,
		serverPlays: number | undefined
	): string {
		const leads = browse.scope === 'album_artists';
		const table = wide.current;
		switch (column) {
			case 'releases': {
				const count = leads ? artist.album_count : artist.appearance_album_count;
				return table ? count.toLocaleString() : counted(count, 'release', 'releases');
			}
			case 'tracks': {
				const count = leads ? artist.led_track_count : artist.appearance_track_count;
				if (table) return count.toLocaleString();
				return leads
					? counted(count, 'track', 'tracks')
					: counted(count, 'appearance', 'appearances');
			}
			case 'added': {
				if (artist.date_added == null) return table ? 'Unknown' : '';
				const added = date.format(artist.date_added * 1000);
				return table ? added : `Added ${added}`;
			}
			case 'plays':
				if (!plays) return '';
				return table
					? plays.play_count.toLocaleString()
					: counted(plays.play_count, 'play', 'plays');
			case 'serverPlays':
				if (serverPlays === undefined) return '';
				return table
					? serverPlays.toLocaleString()
					: `Server plays ${serverPlays.toLocaleString()}`;
			case 'lastPlayed': {
				if (!plays) return '';
				if (plays.last_played == null) return table ? 'Never' : 'Never played';
				const played = date.format(plays.last_played * 1000);
				return table ? played : `Played ${played}`;
			}
		}
	}

	// A heading sorts names A to Z and counts and dates most or newest first,
	// and its next press reverses the order.
	function sortByColumn(sort: ArtistSort): void {
		if (browse.sortBy === sort) setSort(sort, browse.sortOrder === 'asc' ? 'desc' : 'asc');
		else setSort(sort, sort === 'name' ? 'asc' : 'desc');
	}

	const response = $derived(firstBlock?.data);
	const total = $derived(response?.total ?? 0);

	let list = $state<VirtualRows>();

	// A new view, search, order or filter starts the list at the top.
	let shownList = '';
	$effect(() => {
		const key = JSON.stringify(artistParams);
		if (shownList && key !== shownList) {
			untrack(() => {
				if (range.top > 0) list?.scrollToIndex(0);
			});
		}
		shownList = key;
	});

	// Back to the list lands on the artist that was at the top.
	$effect(() => {
		if (restoreTop === null || total === 0 || !list) return;
		if (Math.abs(range.top - restoreTop) > 1) list.scrollToIndex(restoreTop);
		onrestorehandled?.();
	});
	const albumArtistTotal = $derived(response?.album_artist_total ?? 0);
	const contributorTotal = $derived(response?.contributor_total ?? 0);
	const viewTabs = $derived<TabItem<'albums' | 'contributors'>[]>([
		{
			id: 'albums',
			label: 'Album artists',
			icon: Disc3,
			count: response ? albumArtistTotal : null
		},
		{
			id: 'contributors',
			label: 'Contributors',
			icon: UsersRound,
			count: response ? contributorTotal : null
		}
	]);

	let searchInput = $derived(browse.q);
	let searchTimeout: ReturnType<typeof setTimeout> | undefined;
	$effect(() => () => clearTimeout(searchTimeout));

	function setParams(updates: Record<string, string | null>): void {
		const url = new URL(page.url);
		for (const [key, value] of Object.entries(updates)) {
			if (!value) url.searchParams.delete(key);
			else url.searchParams.set(key, value);
		}
		void goto(url, { replaceState: true, keepFocus: true, noScroll: true });
	}

	function selectView(view: 'albums' | 'contributors'): void {
		setParams({ view: view === 'albums' ? null : view, sort: null, order: null });
	}

	function handleSearchInput(event: Event): void {
		searchInput = (event.target as HTMLInputElement).value;
		clearTimeout(searchTimeout);
		searchTimeout = setTimeout(
			() => setParams({ q: searchInput.trim() || null }),
			SEARCH_DEBOUNCE_MS
		);
	}

	function clearSearch(): void {
		searchInput = '';
		clearTimeout(searchTimeout);
		setParams({ q: null });
	}

	function handleSortChange(value: string): void {
		const [sort, order] = value.split(':') as [Sort, 'asc' | 'desc'];
		setSort(sort, order);
	}

	const sortOptions = $derived([
		...(browse.favorites ? [{ value: 'hearted:asc', label: 'Recently favourited' }] : []),
		{ value: 'name:asc', label: 'Name A-Z' },
		{ value: 'name:desc', label: 'Name Z-A' },
		...(browse.scope === 'album_artists'
			? [
					{ value: 'album_count:desc', label: 'Most releases' },
					{ value: 'album_count:asc', label: 'Fewest releases' }
				]
			: [
					{ value: 'appearance_count:desc', label: 'Most appearances' },
					{ value: 'appearance_count:asc', label: 'Fewest appearances' }
				]),
		{ value: 'my_plays:desc', label: 'Most played by me' },
		{ value: 'my_plays:asc', label: 'Least played by me' },
		...(canSeeServerPlays
			? [
					{ value: 'server_plays:desc', label: 'Most played on server' },
					{ value: 'server_plays:asc', label: 'Least played on server' }
				]
			: []),
		{ value: 'date_added:desc', label: 'Recently added' },
		{ value: 'date_added:asc', label: 'Oldest added' }
	]);

	function setSort(sort: Sort, order: 'asc' | 'desc'): void {
		setParams({ sort, order: order === 'asc' ? null : order });
		if (mode === 'favorites' || !browse.favorites) {
			keptSort = { sort, order };
			keepFilter(sortList, { sort, order });
		}
	}

	function resetFilters(): void {
		setParams({
			min_tracks: null,
			tracks_mode: null,
			rating: null,
			rating_mode: null,
			...(mode === 'all' ? { favorites: null } : {}),
			...(mode === 'all' && browse.favorites ? { sort: null, order: null } : {})
		});
	}

	function applyRules(next: AnyRuleGroup | null): void {
		setParams({ rules: encodeRuleGroupParam(next) });
	}

	function removeRuleAt(index: number): void {
		if (!ruleGroup) return;
		const remaining = ruleGroup.rules.filter((_, i) => i !== index);
		setParams({
			rules:
				remaining.length > 0
					? encodeRuleGroupParam({ match: ruleGroup.match, rules: remaining })
					: null
		});
	}

	function clearRules(): void {
		setParams({ rules: null });
	}

	function clearAllFilters(): void {
		searchInput = '';
		clearTimeout(searchTimeout);
		setParams({
			q: null,
			rules: null,
			min_tracks: null,
			tracks_mode: null,
			rating: null,
			rating_mode: null,
			...(mode === 'all' ? { favorites: null } : {}),
			...(mode === 'all' && browse.favorites ? { sort: null, order: null } : {})
		});
	}

	function handleRowClick(event: MouseEvent, href: string): void {
		if (shouldFollowRowClick(event)) void goto(href);
	}
</script>

<ListPageHeader
	title={mode === 'favorites' ? 'Favourites' : 'All Artists'}
	count={response ? `${total.toLocaleString()} ${total === 1 ? 'artist' : 'artists'}` : null}
	ticket={mode === 'favorites' ? 'DN / CC 3.2 - FAV' : 'DN / CC 3.2 - ART'}
	backHref={withBasePath('/library')}
	backLabel="Back to library"
	below={mode === 'all' ? viewSwitch : undefined}
/>

{#snippet viewSwitch()}
	<LibraryViewSwitch value={view} onchange={(show) => setParams({ show })} />
{/snippet}

<div class="px-4 pb-10 sm:px-6 lg:px-8">
	{@render tabs?.()}

	<Tabs
		tabs={viewTabs}
		selected={browse.view}
		onselect={selectView}
		label="Artist library views"
		idPrefix="artist-views"
		class="dn-toolbar"
	>
		{#snippet aside()}
			<div class="dn-toolbar__grow">
				<Input
					icon={Search}
					label="Search artists"
					placeholder={browse.scope === 'album_artists'
						? 'Search album artists…'
						: 'Search contributors…'}
					class="w-full pr-12"
					value={searchInput}
					oninput={handleSearchInput}
				/>
				{#if searchInput}
					<IconButton
						size="sm"
						icon={X}
						label="Clear search"
						class="absolute right-2 top-1/2 -translate-y-1/2"
						onclick={clearSearch}
					/>
				{/if}
			</div>
			<div
				class="ml-auto flex min-w-0 items-center gap-2 max-sm:gap-1.5 {tableLayout
					? 'max-sm:flex-wrap'
					: ''}"
			>
				<SelectField
					bare
					label="Sort artists"
					class="dn-toolbar__select min-w-0 max-sm:pe-7 max-sm:text-sm {tableLayout
						? 'max-sm:basis-full'
						: 'max-sm:flex-1'}"
					options={sortOptions}
					bind:value={
						() => `${browse.sortBy}:${browse.sortOrder}`, (next) => handleSortChange(next)
					}
				/>
				<IconButton
					variant="ghost"
					icon={tableLayout ? LayoutGrid : List}
					label={tableLayout ? 'Show artist grid' : 'Show artist list'}
					onclick={() => setParams({ layout: tableLayout ? 'grid' : 'list' })}
				/>
				{#if tableLayout}
					<LibraryColumns
						title="Artist columns"
						{labels}
						selected={columns}
						onchange={(next) => setParams({ columns: next.join(',') || 'none' })}
					/>
				{/if}
				<LibraryFilterMenu
					minTracks={browse.minTracks}
					tracksMode={browse.tracksMode}
					tracksLabel={browse.scope === 'album_artists' ? 'Tracks on their albums' : 'Appearances'}
					onMinTracks={(min, tracksMode) =>
						setParams({
							min_tracks: min > 1 ? String(min) : null,
							tracks_mode: tracksMode === 'below' && min > 1 ? 'below' : null
						})}
					rating={browse.rating}
					ratingMode={browse.ratingMode}
					onRating={(stars, ratingMode) =>
						setParams({
							rating: stars > 0 ? String(stars) : null,
							rating_mode: ratingMode === 'atMost' && stars > 0 ? 'at_most' : null
						})}
					favoritesOnly={mode === 'all' ? browse.favorites : undefined}
					onFavoritesOnly={mode === 'all'
						? (value) => setParams({ favorites: value ? '1' : null, sort: null, order: null })
						: undefined}
					onReset={resetFilters}
				/>
				<Button
					variant="outline"
					size="md"
					icon={SlidersHorizontal}
					class="relative overflow-visible"
					aria-label={ruleGroup
						? `Smart filters, ${ruleGroup.rules.length} active`
						: 'Smart filters'}
					onclick={() => (rulesOpen = true)}
				>
					<span class="max-sm:sr-only">Rules</span>
					{#if ruleGroup}
						<StatusChip
							tone="action"
							size="xs"
							class="tabular-nums max-sm:absolute max-sm:-top-1.5 max-sm:-right-1.5"
						>
							{ruleGroup.rules.length}
						</StatusChip>
					{/if}
				</Button>
			</div>
		{/snippet}

		{#if ruleGroup}
			<ActiveRuleStrip
				entity="artists"
				group={ruleGroup}
				onedit={() => (rulesOpen = true)}
				onremove={removeRuleAt}
				onclear={clearRules}
			/>
		{/if}

		<QueryBoundary
			query={firstBlock}
			what="your artists"
			isEmpty={(data) => data.items.length === 0}
		>
			{#snippet loading()}
				{#if tableLayout}
					<div
						class="divide-y divide-line/60 overflow-hidden rounded-xl border border-line bg-base-200"
					>
						{#each Array(12) as _, index (`skeleton-${index}`)}
							<div class="flex h-14 flex-col justify-center gap-1.5 px-3 lg:h-11">
								<span class="skeleton h-3.5 w-40 max-w-full"></span>
							</div>
						{/each}
					</div>
				{:else}
					<div class="dn-list-grid">
						{#each Array(14) as _, index (`skeleton-${index}`)}
							<MediaTileSkeleton kind="artist" />
						{/each}
					</div>
				{/if}
			{/snippet}
			{#snippet empty()}
				{#if view === 'nobody' && !browse.q && !filtered}
					<NobodyEmpty />
				{:else}
					<EmptyState
						icon={Mic}
						title={browse.q || filtered
							? 'No matching artists'
							: browse.favorites
								? 'No favourite artists yet'
								: 'Nothing in this view yet'}
						description={browse.q || filtered
							? 'Try a different search or filter.'
							: browse.favorites
								? 'Tap the heart on an artist to add them here.'
								: browse.scope === 'album_artists'
									? 'Album artists appear here as releases are added to your library.'
									: 'Track-level guests and featured artists will appear here.'}
					>
						{#snippet actions()}
							{#if browse.q || filtered}
								<Button variant="outline" size="sm" onclick={clearAllFilters}>Clear filters</Button>
							{/if}
						{/snippet}
					</EmptyState>
				{/if}
			{/snippet}
			<div class="flex items-start gap-2">
				<div class="min-w-0 flex-1" class:overflow-x-auto={tableLayout && wide.current}>
					{#snippet tableHeader()}
						<div
							role="row"
							aria-rowindex={1}
							class="grid gap-3 rounded-t-xl border border-b-0 border-line bg-base-300 px-3 text-xs"
							style:grid-template-columns={tableColumns}
						>
							<ColumnHeading
								label="Artist"
								order={browse.sortBy === 'name' ? browse.sortOrder : undefined}
								onsort={() => sortByColumn('name')}
							/>
							{#each columns as column (column)}
								{@const sort = columnSort[column]}
								<ColumnHeading
									label={labels[column] ?? columnLabels[column]}
									order={sort && sort === browse.sortBy ? browse.sortOrder : undefined}
									onsort={sort ? () => sortByColumn(sort) : undefined}
								/>
							{/each}
						</div>
					{/snippet}
					<VirtualRows
						bind:this={list}
						count={total}
						pitch={tableLayout ? (wide.current ? 44 : 56) : LINE_PITCH}
						layout={tableLayout ? 'rows' : 'grid'}
						header={tableLayout && wide.current ? tableHeader : undefined}
						minWidth={tableLayout && wide.current ? tableMinimum : undefined}
						label={browse.scope === 'album_artists' ? 'Album artists' : 'Contributors'}
						class={tableLayout
							? `divide-y divide-line/60 overflow-hidden border border-line bg-base-200 ${wide.current ? 'rounded-b-xl' : 'rounded-xl'}`
							: 'dn-list-grid'}
						onrange={(next) => {
							range = next;
							ontopchange?.(next.top);
						}}
					>
						{#snippet item(index)}
							{@const artist = artistAt(index)}
							{#if tableLayout && artist}
								{@const plays = playsAt(index, artist)}
								{@const serverPlays = serverPlaysAt(index, artist)}
								{@const href = artistHref(artist.artist_mbid ?? artist.id)}
								{#if wide.current}
									<div
										role="presentation"
										class="grid h-11 cursor-pointer items-center gap-3 px-3 text-sm transition-colors hover:bg-neutral"
										style:grid-template-columns={tableColumns}
										onclick={(event) => handleRowClick(event, href)}
									>
										<div role="cell" class="min-w-0">
											<a {href} class="block truncate font-semibold hover:underline">
												{artist.name}
											</a>
										</div>
										{#each columns as column (column)}
											<div role="cell" class="truncate font-mono text-xs tabular-nums text-muted">
												{cell(column, artist, plays, serverPlays)}
											</div>
										{/each}
									</div>
								{:else}
									{@const shown = columns
										.map((column) => cell(column, artist, plays, serverPlays))
										.filter(Boolean)}
									<div
										role="presentation"
										class="flex h-14 cursor-pointer flex-col justify-center px-3 transition-colors hover:bg-neutral"
										onclick={(event) => handleRowClick(event, href)}
									>
										<div role="cell" class="min-w-0">
											<a {href} class="block truncate text-sm font-semibold hover:underline">
												{artist.name}
											</a>
										</div>
										<div
											role="presentation"
											class="truncate font-mono text-xs tabular-nums text-muted"
										>
											{#each shown as text, at (at)}
												{#if at > 0}<span aria-hidden="true">&nbsp;·&nbsp;</span>{/if}<span
													role="cell"
												>
													{text}
												</span>
											{/each}
										</div>
									</div>
								{/if}
							{:else if tableLayout}
								<div
									role="cell"
									data-placeholder
									tabindex="-1"
									aria-busy="true"
									aria-label="Loading artist"
									class="flex flex-col justify-center gap-1.5 px-3 {wide.current ? 'h-11' : 'h-14'}"
								>
									<span class="skeleton h-3.5 w-40 max-w-full"></span>
									{#if !wide.current}<span class="skeleton h-3 w-56 max-w-full"></span>{/if}
								</div>
							{:else if artist}
								<MediaTile
									kind="artist"
									title={artist.name}
									titleAs="h2"
									href={artistHref(artist.artist_mbid ?? artist.id)}
									label={`Open ${artist.name}`}
								>
									{#snippet art()}
										<ArtistImage
											mbid={artist.artist_mbid ?? ''}
											localId={artist.id}
											artMissing={artist.art_missing}
											alt={artist.name}
											size="full"
											requestSize={250}
											className="h-full w-full"
										/>
									{/snippet}
									{#snippet meta()}
										{#if artist.disambiguation}{artist.disambiguation} ·{/if}
										{#if browse.scope === 'album_artists'}
											{artist.album_count}
											{artist.album_count === 1 ? 'release' : 'releases'} ·
											{artist.led_track_count}
											{artist.led_track_count === 1 ? 'track' : 'tracks'}
										{:else}
											{artist.appearance_album_count}
											{artist.appearance_album_count === 1 ? 'release' : 'releases'} ·
											{artist.appearance_track_count}
											{artist.appearance_track_count === 1 ? 'appearance' : 'appearances'}
										{/if}
									{/snippet}
									{#snippet overlay()}
										{#if artist.identity_state === 'local_only'}
											<LocalIdentityBadge
												state={artist.identity_state}
												subject="artist"
												compact
												className="absolute left-1 top-1 z-10"
											/>
										{/if}
									{/snippet}
								</MediaTile>
							{:else}
								<div data-placeholder tabindex="-1" aria-busy="true" aria-label="Loading">
									<MediaTileSkeleton kind="artist" />
								</div>
							{/if}
						{/snippet}
					</VirtualRows>
				</div>
				<ScrollRail
					letters={named ? lettersQuery.data?.letters : null}
					{total}
					top={range.top}
					onjump={(position) => list?.scrollToIndex(position)}
				/>
			</div>
		</QueryBoundary>
	</Tabs>
</div>

<RuleFilterSheet
	bind:open={rulesOpen}
	entity="artists"
	activeGroup={ruleGroup}
	baseArtistParams={artistParams}
	onapply={applyRules}
/>

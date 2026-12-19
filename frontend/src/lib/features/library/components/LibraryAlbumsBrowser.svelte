<script lang="ts">
	import { authStore } from '$lib/stores/authStore.svelte';
	import { untrack, type Snippet } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { withBasePath } from '$lib/utils/basePath';
	import { Disc3, LayoutGrid, List, Search, SlidersHorizontal, X } from 'lucide-svelte';
	import {
		getLibraryAlbumBlocksQuery,
		getLibraryAlbumFormatsQuery,
		getLibraryAlbumLettersQuery,
		getLibraryArtistDetailsQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import ActiveRuleStrip from '$lib/features/library/components/rules/ActiveRuleStrip.svelte';
	import RuleFilterSheet from '$lib/features/library/components/rules/RuleFilterSheet.svelte';
	import type { AnyRuleGroup, ArtistOption } from '$lib/features/library/state/rules/types';
	import { encodeRuleGroupParam, parseRuleGroupParam } from '$lib/features/library/state/rules/url';
	import Button from '$lib/ui/Button.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import LibraryFilterMenu, {
		type FormatMode,
		type RatingMode,
		type TracksMode
	} from '$lib/features/library/components/LibraryFilterMenu.svelte';
	import {
		keepFilter,
		keptFilter,
		rememberFilters
	} from '$lib/features/library/state/rememberedFilters.svelte';
	import type { LibraryV3AlbumsParams } from '$lib/features/library/queries/LibraryQueryKeyFactory';
	import MediaTileSkeleton from '$lib/media/MediaTileSkeleton.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import LibraryAlbumCard from '$lib/features/library/components/LibraryAlbumCard.svelte';
	import LibraryColumns, { readColumns } from './LibraryColumns.svelte';
	import LibraryFormatBadge from './LibraryFormatBadge.svelte';
	import ColumnHeading from '$lib/ui/ColumnHeading.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ScrollRail from '$lib/ui/ScrollRail.svelte';
	import VirtualRows, { type VirtualRange } from '$lib/ui/VirtualRows.svelte';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import { libraryAlbumHref, localAlbumHref } from '$lib/utils/entityRoutes';
	import { SvelteMap } from 'svelte/reactivity';
	import DeleteAlbumModal from '$lib/features/album/components/DeleteAlbumModal.svelte';
	import SelectionBar from '$lib/ui/SelectionBar.svelte';
	import LibraryViewSwitch, { readView, type LibraryView } from './LibraryViewSwitch.svelte';
	import NobodyEmpty from './NobodyEmpty.svelte';
	import AddToLibraryButton from './AddToLibraryButton.svelte';
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import { trackCountLabel } from '$lib/utils/trackCount';

	interface Props {
		mode: 'all' | 'favorites';
		tabs?: Snippet;
		restoreTop?: number | null;
		ontopchange?: (top: number) => void;
		onrestorehandled?: () => void;
	}

	let { mode, tabs, restoreTop = null, ontopchange, onrestorehandled }: Props = $props();

	// Albums are read in blocks by their position in the list.
	const BLOCK = 60;
	const LINE_PITCH = 290;
	const SEARCH_DEBOUNCE_MS = 300;
	// `hearted` is the favourites' own order: the newest heart first.
	const SORTS = {
		recent: 'Recently added',
		added_asc: 'Oldest added',
		release_date: 'Release date (newest)',
		release_date_asc: 'Release date (oldest)',
		title: 'Title A-Z',
		title_desc: 'Title Z-A',
		artist: 'Artist A-Z',
		artist_desc: 'Artist Z-A',
		server_plays: 'Most played on server',
		server_plays_asc: 'Least played on server'
	} as const;
	type Sort = keyof typeof SORTS | 'hearted';
	const canSeeServerPlays = $derived(authStore.isAdmin);
	const validSorts = $derived(
		(Object.keys(SORTS) as (keyof typeof SORTS)[]).filter(
			(sort) => canSeeServerPlays || (sort !== 'server_plays' && sort !== 'server_plays_asc')
		)
	);

	function isSort(value: string | null): value is Sort {
		return validSorts.some((sort) => sort === value);
	}

	const initialMode = untrack(() => mode);
	const tableLayout = $derived(page.url.searchParams.get('layout') === 'list');
	const wide = new MediaQuery('min-width: 1024px');
	const showHeaders = $derived(tableLayout && wide.current);
	const columnLabels = {
		artist: 'Artist',
		year: 'Release year',
		format: 'Format',
		tracks: 'Tracks',
		added: 'Date added',
		serverPlays: 'Server plays'
	};
	type Column = keyof typeof columnLabels;
	const labels = $derived.by((): Partial<Record<Column, string>> => {
		const out: Partial<Record<Column, string>> = { ...columnLabels };
		if (!canSeeServerPlays) delete out.serverPlays;
		return out;
	});
	const columns = $derived(
		readColumns<Column>(page.url.searchParams.get('columns'), columnLabels, [
			'artist',
			'year',
			'format',
			'tracks',
			'added'
		]).filter((column) => column !== 'serverPlays' || canSeeServerPlays)
	);
	const tableColumns = $derived(
		`minmax(12rem, 2fr) ${columns.map(() => 'minmax(6.5rem, 1fr)').join(' ')}`
	);
	const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' });
	const columnSorts: Partial<Record<Column, readonly [Sort, Sort]>> = {
		artist: ['artist', 'artist_desc'],
		year: ['release_date_asc', 'release_date'],
		added: ['added_asc', 'recent'],
		serverPlays: ['server_plays_asc', 'server_plays']
	};
	const MONO_COLUMNS = new Set<Column>(['year', 'tracks', 'added', 'serverPlays']);

	// Narrow rows omit unknown values rather than cluttering the sub-line.
	function compactColumnShown(
		column: Column,
		album: AlbumView,
		serverPlays: number | undefined
	): boolean {
		switch (column) {
			case 'artist':
				return Boolean(album.artist_name);
			case 'year':
				return album.year != null;
			case 'format':
				return Boolean(album.format);
			case 'tracks':
				return true;
			case 'added':
				return album.date_added != null;
			case 'serverPlays':
				return serverPlays !== undefined;
		}
	}

	// Each list starts on the sort this browser last chose on it, read before the
	// first render so the first load uses it. All Albums with Favourites only on keeps none.
	const sortList = initialMode === 'favorites' ? 'favorite-album-sort' : 'album-sort';
	let keptSort = $state(keptFilter(sortList, 'sort'));

	// browse state lives in the url so it's shareable and back-button stable
	const params = $derived.by(() => {
		const sp = page.url.searchParams;
		const favorites = mode === 'favorites' || sp.get('favorites') === '1';
		const valid = (sort: string | null): sort is Sort =>
			isSort(sort) || (favorites && sort === 'hearted');
		const rawSort = sp.get('sort');
		const kept = mode === 'favorites' || !favorites ? keptSort : null;
		return {
			sort: valid(rawSort) ? rawSort : valid(kept) ? kept : favorites ? 'hearted' : 'recent',
			q: sp.get('q') ?? '',
			// `format` is the one-format link of before the filter menu.
			formats: (sp.get('formats') ?? sp.get('format') ?? '')
				.split(',')
				.map((format) => format.trim().toLowerCase())
				.filter(Boolean),
			formatMode: (sp.get('format_mode') === 'without' ? 'without' : 'with') as FormatMode,
			minTracks: Math.max(1, Number(sp.get('min_tracks')) || 1),
			missingTracks: sp.get('missing_tracks') === '1',
			tracksMode: (sp.get('tracks_mode') === 'below' ? 'below' : 'atLeast') as TracksMode,
			rating: Math.min(5, Math.max(0, Number(sp.get('rating')) || 0)),
			ratingMode: (sp.get('rating_mode') === 'at_most' ? 'atMost' : 'atLeast') as RatingMode,
			favorites
		};
	});

	// The url keeps the v1 sort vocabulary so shared links survive; it maps
	// onto the v3 catalog sorts one row below.
	const SORT_MAP: Record<Sort, Pick<LibraryV3AlbumsParams, 'sort' | 'order'>> = {
		recent: { sort: 'date_added', order: 'desc' },
		added_asc: { sort: 'date_added', order: 'asc' },
		release_date: { sort: 'year', order: 'desc' },
		release_date_asc: { sort: 'year', order: 'asc' },
		title: { sort: 'name', order: 'asc' },
		title_desc: { sort: 'name', order: 'desc' },
		artist: { sort: 'artist', order: 'asc' },
		artist_desc: { sort: 'artist', order: 'desc' },
		server_plays: { sort: 'server_plays', order: 'desc' },
		server_plays_asc: { sort: 'server_plays', order: 'asc' },
		hearted: {}
	};

	const ruleGroup = $derived(parseRuleGroupParam(page.url.searchParams.get('rules'), 'albums'));
	const encodedRuleGroup = $derived(encodeRuleGroupParam(ruleGroup));
	let rulesOpen = $state(false);
	let pickedArtists = $state<Record<string, ArtistOption>>({});
	const missingRuleArtistIds = $derived.by(() => {
		if (!ruleGroup) return [];
		const ids: string[] = [];
		for (const rule of ruleGroup.rules) {
			if (
				rule.field === 'artist' &&
				!pickedArtists[rule.artist_id] &&
				!ids.includes(rule.artist_id)
			) {
				ids.push(rule.artist_id);
			}
		}
		return ids;
	});
	const ruleArtistDetails = getLibraryArtistDetailsQuery(() => missingRuleArtistIds);
	const artistCache = $derived.by(() => {
		const merged: Record<string, ArtistOption> = { ...pickedArtists };
		for (let i = 0; i < ruleArtistDetails.length; i += 1) {
			const artist = ruleArtistDetails[i]?.data;
			const requestedId = missingRuleArtistIds[i];
			if (artist) {
				const option: ArtistOption = {
					id: artist.id,
					name: artist.name,
					artist_mbid: artist.artist_mbid,
					art_missing: artist.art_missing,
					track_count: artist.track_count,
					album_count: artist.album_count
				};
				merged[artist.id] = option;
				if (requestedId) {
					merged[requestedId] = option;
				}
			}
		}
		return merged;
	});

	// Favourites are always the caller's own.
	const view = $derived(mode === 'all' ? readView(page.url.searchParams) : undefined);
	const albumParams = $derived<LibraryV3AlbumsParams>({
		limit: BLOCK,
		view,
		...SORT_MAP[params.sort],
		...(params.q ? { q: params.q } : {}),
		...(params.formats.length ? { formats: params.formats, formatMode: params.formatMode } : {}),
		...(params.minTracks > 1
			? { minTracks: params.minTracks, tracksBelow: params.tracksMode === 'below' }
			: {}),
		...(params.rating > 0
			? {
					rating: params.rating,
					ratingMode: params.ratingMode === 'atMost' ? ('at_most' as const) : ('at_least' as const)
				}
			: {}),
		...(params.favorites ? { favorites: true } : {}),
		...(params.missingTracks ? { missingTracks: true } : {}),
		...(encodedRuleGroup ? { ruleGroup: encodedRuleGroup } : {})
	});
	const named = $derived(albumParams.sort === 'name' || albumParams.sort === 'artist');

	let range = $state<VirtualRange>({ start: 0, end: 0, top: 0 });
	// The blocks the mounted tiles fall in, and always the first, which
	// carries the total.
	const offsets = $derived.by(() => {
		const out = [0];
		const last = Math.max(0, range.end - 1);
		for (let at = Math.floor(range.start / BLOCK) * BLOCK; at <= last; at += BLOCK) {
			if (at > 0) out.push(at);
		}
		return out;
	});
	// Asked for with the table whatever its columns, so ticking Server plays keeps the list in place.
	const blockParams = $derived(
		tableLayout && canSeeServerPlays ? { ...albumParams, includeServerPlays: true } : albumParams
	);
	const blocks = getLibraryAlbumBlocksQuery(
		() => blockParams,
		() => offsets
	);
	const firstBlock = $derived(blocks[0]);
	const lettersQuery = getLibraryAlbumLettersQuery(
		() => albumParams,
		() => named
	);
	const formatsQuery = getLibraryAlbumFormatsQuery();
	rememberFilters(
		initialMode === 'favorites' ? 'favorite-albums' : 'albums',
		[
			'formats',
			'format_mode',
			'min_tracks',
			'tracks_mode',
			'missing_tracks',
			'rating',
			'rating_mode',
			'layout',
			'columns'
		],
		{ skipRestoreWhen: ['rules'] }
	);
	const filtered = $derived(
		params.formats.length > 0 ||
			params.minTracks > 1 ||
			params.rating > 0 ||
			params.missingTracks ||
			ruleGroup !== null
	);
	const total = $derived(firstBlock?.data?.total ?? 0);

	function blockAt(index: number) {
		const at = Math.floor(index / BLOCK) * BLOCK;
		return blocks[offsets.indexOf(at)]?.data;
	}

	function albumAt(index: number): AlbumView | undefined {
		return blockAt(index)?.items[index % BLOCK];
	}

	function serverPlaysAt(index: number, album: AlbumView): number | undefined {
		const totals = blockAt(index)?.server_plays;
		return totals ? (totals[album.id] ?? 0) : undefined;
	}

	let list = $state<VirtualRows>();

	// A new search, order or filter starts the list at the top.
	let shownList = '';
	$effect(() => {
		const key = JSON.stringify([albumParams, tableLayout]);
		if (shownList && key !== shownList) {
			untrack(() => {
				if (range.top > 0) list?.scrollToIndex(0);
			});
		}
		shownList = key;
	});

	// Back to the list lands on the album that was at the top.
	$effect(() => {
		if (restoreTop === null || total === 0 || !list) return;
		if (Math.abs(range.top - restoreTop) > 1) list.scrollToIndex(restoreTop);
		onrestorehandled?.();
	});

	// local edits win over the url term until back/forward navigation re-syncs the input
	let searchInput = $derived(params.q);
	let searchTimeout: ReturnType<typeof setTimeout> | undefined;
	$effect(() => () => clearTimeout(searchTimeout));

	function setParams(updates: Record<string, string | null>) {
		const url = new URL(page.url);
		for (const [k, v] of Object.entries(updates)) {
			if (v === null || v === '') url.searchParams.delete(k);
			else url.searchParams.set(k, String(v));
		}
		goto(url, { replaceState: true, keepFocus: true, noScroll: true });
	}

	function handleSearchInput(e: Event) {
		searchInput = (e.target as HTMLInputElement).value;
		clearTimeout(searchTimeout);
		searchTimeout = setTimeout(() => setParams({ q: searchInput.trim() }), SEARCH_DEBOUNCE_MS);
	}

	function clearSearch() {
		searchInput = '';
		clearTimeout(searchTimeout);
		setParams({ q: null });
	}

	function setSort(value: string) {
		setParams({ sort: value });
		if (mode === 'favorites' || !params.favorites) {
			keptSort = value;
			keepFilter(sortList, { sort: value });
		}
	}

	function sortColumn([ascending, descending]: readonly [Sort, Sort], newestFirst = false) {
		setSort(
			params.sort === ascending
				? descending
				: params.sort === descending || !newestFirst
					? ascending
					: descending
		);
	}

	function columnOrder([ascending, descending]: readonly [Sort, Sort]) {
		return params.sort === ascending ? 'asc' : params.sort === descending ? 'desc' : undefined;
	}

	function resetFilters() {
		setParams({
			min_tracks: null,
			tracks_mode: null,
			rating: null,
			rating_mode: null,
			format: null,
			formats: null,
			format_mode: null,
			missing_tracks: null,
			...(mode === 'all' ? { favorites: null } : {}),
			...(mode === 'all' && params.favorites ? { sort: null } : {})
		});
	}

	function applyRules(next: AnyRuleGroup | null, artists: Record<string, ArtistOption>) {
		if (Object.keys(artists).length > 0) {
			pickedArtists = { ...pickedArtists, ...artists };
		}
		setParams({ rules: encodeRuleGroupParam(next) });
	}

	function removeRuleAt(index: number) {
		if (!ruleGroup) return;
		const remaining = ruleGroup.rules.filter((_, i) => i !== index);
		setParams({
			rules:
				remaining.length > 0
					? encodeRuleGroupParam({ match: ruleGroup.match, rules: remaining })
					: null
		});
	}

	function clearRules() {
		setParams({ rules: null });
	}

	// The nobody view's picks, by id, kept with what the dialogs show.
	type Picked = { id: string; title: string; artist: string };
	const picked = new SvelteMap<string, Picked>();
	let addFor = $state<Picked[]>([]);
	let addForOpen = $state(false);
	let removing = $state<Picked | null>(null);

	function pick(album: AlbumView): Picked {
		return { id: album.id, title: album.title, artist: album.artist_name ?? '' };
	}

	function openAddFor(albums: Picked[]) {
		addFor = albums;
		addForOpen = true;
	}

	function setView(show: LibraryView | null) {
		picked.clear();
		setParams({ show });
	}
</script>

<ListPageHeader
	title={mode === 'favorites' ? 'Favourites' : 'All Albums'}
	count={firstBlock?.data ? `${total.toLocaleString()} ${total === 1 ? 'album' : 'albums'}` : null}
	ticket={mode === 'favorites' ? 'DN / CC 3.2 - FAV' : 'DN / CC 3.2 - ALB'}
	backHref={withBasePath('/library')}
	backLabel="Back to library"
	below={mode === 'all' ? viewSwitch : undefined}
/>

{#snippet viewSwitch()}
	<LibraryViewSwitch value={view} onchange={setView} />
{/snippet}

{#snippet albumCell(
	column: Column,
	album: AlbumView,
	serverPlays: number | undefined,
	compact = false
)}
	{#if column === 'artist'}{album.artist_name}{:else if column === 'year'}{album.year ??
			'Unknown'}{:else if column === 'format'}<LibraryFormatBadge
			format={album.format}
			bitrate={album.bit_rate}
			size={compact ? 'badge-xs' : 'badge-sm'}
		/>{:else if column === 'tracks'}{trackCountLabel(
			album.track_count,
			album.expected_track_count
		)}{#if album.unowned_count}<span aria-hidden="true">&nbsp;·&nbsp;</span>{album.unowned_count} missing{/if}{:else if column === 'serverPlays'}{#if serverPlays !== undefined}{compact
				? `Server plays ${serverPlays.toLocaleString()}`
				: serverPlays.toLocaleString()}{/if}{:else if album.date_added == null}Unknown{:else}{compact
			? `Added ${date.format(album.date_added * 1000)}`
			: date.format(album.date_added * 1000)}{/if}
{/snippet}

{#snippet placeCell(album: AlbumView)}
	{#if view === 'server' && album.place === 'on_server'}
		<AddToLibraryButton title={album.title} albumId={album.id} class="relative z-10 shrink-0" />
	{:else if view === 'server'}
		<PlaceMark place={album.place} class="shrink-0" />
	{/if}
{/snippet}

<div class="px-4 pb-10 sm:px-6 lg:px-8">
	{@render tabs?.()}

	<div class="dn-toolbar">
		<div class="dn-toolbar__grow">
			<Input
				icon={Search}
				label="Search albums"
				placeholder="Search albums or artists..."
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
			<select
				class="select dn-toolbar__select min-w-0 max-sm:pe-7 max-sm:text-sm {tableLayout
					? 'max-sm:basis-full'
					: 'max-sm:flex-1'}"
				value={params.sort}
				onchange={(e) => setSort((e.target as HTMLSelectElement).value)}
				aria-label="Sort albums"
			>
				{#if params.favorites}<option value="hearted">Recently favourited</option>{/if}
				{#each validSorts as sort (sort)}
					<option value={sort}>{SORTS[sort]}</option>
				{/each}
			</select>
			<IconButton
				variant="ghost"
				icon={tableLayout ? LayoutGrid : List}
				label={tableLayout ? 'Show album grid' : 'Show album list'}
				onclick={() => setParams({ layout: tableLayout ? null : 'list' })}
			/>
			{#if tableLayout}
				<LibraryColumns
					title="Album columns"
					{labels}
					selected={columns}
					onchange={(next) => setParams({ columns: next.join(',') || 'none' })}
				/>
			{/if}
			<LibraryFilterMenu
				minTracks={params.minTracks}
				tracksMode={params.tracksMode}
				onMinTracks={(min, tracksMode) =>
					setParams({
						min_tracks: min > 1 ? String(min) : null,
						tracks_mode: tracksMode === 'below' && min > 1 ? 'below' : null
					})}
				rating={params.rating}
				ratingMode={params.ratingMode}
				onRating={(stars, ratingMode) =>
					setParams({
						rating: stars > 0 ? String(stars) : null,
						rating_mode: ratingMode === 'atMost' && stars > 0 ? 'at_most' : null
					})}
				formatCounts={formatsQuery.data ?? []}
				formats={params.formats}
				formatMode={params.formatMode}
				onFormats={(formats, formatMode) =>
					setParams({
						format: null,
						formats: formats.length ? formats.join(',') : null,
						format_mode: formatMode === 'without' ? 'without' : null
					})}
				favoritesOnly={mode === 'all' ? params.favorites : undefined}
				onFavoritesOnly={mode === 'all'
					? (value) => setParams({ favorites: value ? '1' : null, sort: null })
					: undefined}
				missingTracks={params.missingTracks}
				onMissingTracks={(value) => setParams({ missing_tracks: value ? '1' : null })}
				onReset={resetFilters}
			/>
			<Button
				variant="outline"
				size="md"
				icon={SlidersHorizontal}
				class="relative overflow-visible"
				aria-label={ruleGroup ? `Smart filters, ${ruleGroup.rules.length} active` : 'Smart filters'}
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
	</div>

	{#if ruleGroup}
		<ActiveRuleStrip
			entity="albums"
			group={ruleGroup}
			{artistCache}
			onedit={() => (rulesOpen = true)}
			onremove={removeRuleAt}
			onclear={clearRules}
		/>
	{/if}

	<QueryBoundary query={firstBlock} what="your albums" isEmpty={(data) => data.items.length === 0}>
		{#snippet loading()}
			{#if tableLayout}
				<div
					class="divide-y divide-line/60 overflow-hidden rounded-xl border border-line bg-base-200"
				>
					{#each Array(12) as _, index (`skeleton-${index}`)}
						<div class="flex h-14 items-center gap-2 px-3 lg:h-12">
							<span class="skeleton size-8 shrink-0 rounded"></span>
							<div class="flex min-w-0 flex-1 flex-col gap-1.5">
								<span class="skeleton h-3.5 w-40 max-w-full"></span>
								<span class="skeleton h-3 w-56 max-w-full lg:hidden"></span>
							</div>
						</div>
					{/each}
				</div>
			{:else}
				<div class="dn-list-grid">
					{#each Array(14) as _, index (`skeleton-${index}`)}
						<MediaTileSkeleton />
					{/each}
				</div>
			{/if}
		{/snippet}
		{#snippet empty()}
			{#if view === 'nobody' && !params.q && !filtered}
				<NobodyEmpty />
			{:else if !view && !params.q && !filtered && !params.favorites}
				<EmptyState
					icon={Disc3}
					title="Nothing here yet"
					description="Albums you add show up here."
				>
					{#snippet actions()}
						<Button variant="primary" size="sm" href={withBasePath('/search')}>Search</Button>
						<Button variant="outline" size="sm" onclick={() => setView('server')}>
							On the server
						</Button>
					{/snippet}
				</EmptyState>
			{:else}
				<EmptyState
					icon={Disc3}
					title={params.q || filtered
						? 'No albums found'
						: params.favorites
							? 'No favourite albums yet'
							: 'No albums found'}
					description={params.q || filtered
						? 'Try a different search or filter.'
						: params.favorites
							? 'Tap the heart on an album to add it here.'
							: "Your library doesn't contain any albums yet."}
				/>
			{/if}
		{/snippet}
		<div class="flex items-start gap-2">
			<div class="min-w-0 flex-1" class:overflow-x-auto={showHeaders}>
				{#snippet tableHeader()}
					<div
						role="row"
						aria-rowindex={1}
						class="grid gap-3 rounded-t-xl border border-b-0 border-line bg-base-300 px-3 text-xs"
						style:grid-template-columns={tableColumns}
					>
						<ColumnHeading
							label="Album"
							order={columnOrder(['title', 'title_desc'])}
							onsort={() => sortColumn(['title', 'title_desc'])}
						/>
						{#each columns as column (column)}
							{@const sorts = columnSorts[column]}
							<ColumnHeading
								label={labels[column] ?? columnLabels[column]}
								order={sorts && columnOrder(sorts)}
								onsort={sorts ? () => sortColumn(sorts, column !== 'artist') : undefined}
							/>
						{/each}
					</div>
				{/snippet}
				<VirtualRows
					bind:this={list}
					count={total}
					pitch={tableLayout ? (showHeaders ? 49 : 57) : LINE_PITCH}
					layout={tableLayout ? 'rows' : 'grid'}
					header={showHeaders ? tableHeader : undefined}
					minWidth={showHeaders ? `${14 + columns.length * 7}rem` : undefined}
					label={params.favorites ? 'Favourite albums' : 'All albums'}
					class={tableLayout
						? `divide-y divide-line/60 overflow-hidden border border-line bg-base-200 ${showHeaders ? 'rounded-b-xl' : 'rounded-xl'}`
						: 'dn-list-grid'}
					onrange={(next) => {
						range = next;
						ontopchange?.(next.top);
					}}
				>
					{#snippet item(index)}
						{@const album = albumAt(index)}
						{#if album && tableLayout}
							{@const serverPlays = serverPlaysAt(index, album)}
							{@const href = album.unowned_count
								? localAlbumHref(album.id)
								: libraryAlbumHref(album)}
							{#if showHeaders}
								<div
									role="presentation"
									class="grid h-12 items-center gap-3 px-3 text-sm"
									style:grid-template-columns={tableColumns}
								>
									<div role="cell" class="flex min-w-0 items-center gap-2">
										<a class="flex min-w-0 items-center gap-2 hover:underline" {href}>
											<AlbumImage
												albumId={album.id}
												mbid={album.release_group_mbid ?? ''}
												available={album.cover_available}
												artMissing={album.art_missing}
												alt=""
												size="full"
												requestSize={250}
												className="size-8 shrink-0 rounded"
											/>
											<span class="min-w-0 truncate font-semibold">{album.title}</span>
										</a>
										{@render placeCell(album)}
									</div>
									{#each columns as column (column)}
										<div
											role="cell"
											class={MONO_COLUMNS.has(column)
												? 'truncate font-mono text-xs tabular-nums text-muted'
												: 'truncate text-muted'}
										>
											{@render albumCell(column, album, serverPlays)}
										</div>
									{/each}
								</div>
							{:else}
								{@const shown = columns.filter((column) =>
									compactColumnShown(column, album, serverPlays)
								)}
								<div role="presentation" class="relative flex h-14 items-center gap-2.5 px-3">
									<AlbumImage
										albumId={album.id}
										mbid={album.release_group_mbid ?? ''}
										available={album.cover_available}
										artMissing={album.art_missing}
										alt=""
										size="full"
										requestSize={250}
										className="size-8 shrink-0 rounded"
									/>
									<div role="presentation" class="min-w-0 flex-1">
										<div role="cell" class="min-w-0">
											<a
												{href}
												class="block truncate text-sm font-semibold hover:underline after:absolute after:inset-0"
											>
												{album.title}
											</a>
										</div>
										{#if shown.length}
											<div
												role="presentation"
												class="truncate font-mono text-xs leading-5 tabular-nums text-muted"
											>
												{#each shown as column, at (column)}
													{#if at > 0}<span aria-hidden="true">&nbsp;·&nbsp;</span>{/if}<span
														role="cell"
													>
														{@render albumCell(column, album, serverPlays, true)}
													</span>
												{/each}
											</div>
										{/if}
									</div>
									{@render placeCell(album)}
								</div>
							{/if}
						{:else if album}
							<LibraryAlbumCard
								{album}
								{view}
								selected={picked.has(album.id)}
								onselect={(on) =>
									on ? picked.set(album.id, pick(album)) : picked.delete(album.id)}
								onaddfor={() => openAddFor([pick(album)])}
								onremove={() => (removing = pick(album))}
							/>
						{:else if tableLayout}
							<div
								role="cell"
								data-placeholder
								tabindex="-1"
								aria-busy="true"
								aria-label="Loading album"
								class="flex items-center gap-2 px-3 {showHeaders ? 'h-12' : 'h-14'}"
							>
								<span class="skeleton size-8 shrink-0 rounded"></span>
								<div class="flex min-w-0 flex-1 flex-col gap-1.5">
									<span class="skeleton h-3.5 w-40 max-w-full"></span>
									{#if !showHeaders}<span class="skeleton h-3 w-56 max-w-full"></span>{/if}
								</div>
							</div>
						{:else}
							<div data-placeholder tabindex="-1" aria-busy="true" aria-label="Loading">
								<MediaTileSkeleton />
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
</div>

{#if view === 'nobody'}
	<SelectionBar count={picked.size} label="Picked albums" onclear={() => picked.clear()}>
		{#snippet actions()}
			<Button size="sm" variant="primary" onclick={() => openAddFor([...picked.values()])}>
				Add to someone's library
			</Button>
		{/snippet}
	</SelectionBar>
	{#if addForOpen}
		{#await import('./AddForPeopleDialog.svelte') then { default: AddForPeopleDialog }}
			<AddForPeopleDialog bind:open={addForOpen} albums={addFor} onadded={() => picked.clear()} />
		{/await}
	{/if}
	{#if removing}
		<DeleteAlbumModal
			albumTitle={removing.title}
			artistName={removing.artist}
			musicbrainzId={removing.id}
			ondeleted={() => {
				removing = null;
			}}
			onclose={() => (removing = null)}
		/>
	{/if}
{/if}

<RuleFilterSheet
	bind:open={rulesOpen}
	entity="albums"
	activeGroup={ruleGroup}
	{artistCache}
	baseAlbumParams={albumParams}
	onapply={applyRules}
/>

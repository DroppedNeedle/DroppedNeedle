<script lang="ts">
	import { authStore } from '$lib/stores/authStore.svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { untrack, type Snippet } from 'svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import {
		getLibraryStatsQuery,
		getLibraryTrackBlocksQuery,
		getLibraryTrackLettersQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import {
		libraryTrackParams,
		type LibraryTrackFilters,
		type LibraryTrackSort
	} from '$lib/features/library/queries/libraryTracks';
	import { createLibraryTrackQueue } from '$lib/features/library/queries/libraryTrackQueue.svelte';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { toastStore } from '$lib/stores/toast';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
	import { formatDurationSec } from '$lib/utils/formatting';
	import Button from '$lib/ui/Button.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import LibraryFormatBadge from '$lib/features/library/components/LibraryFormatBadge.svelte';
	import LibraryColumns, { readColumns } from './LibraryColumns.svelte';
	import ColumnHeading from '$lib/ui/ColumnHeading.svelte';
	import { getRatingsQuery, ratingOf } from '$lib/features/library/queries/ratings.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ScrollRail from '$lib/ui/ScrollRail.svelte';
	import VirtualRows, { type VirtualRange } from '$lib/ui/VirtualRows.svelte';
	import {
		Play,
		Shuffle,
		ListPlus,
		ListStart,
		Radio,
		LoaderCircle,
		Music2,
		Search,
		X
	} from 'lucide-svelte';
	import { startRadio } from '$lib/features/player/playback/launchRadio';
	import type { TrackView } from '$lib/features/library/queries/types';
	import LibraryFilterMenu, {
		type FormatMode,
		type RatingMode
	} from '$lib/features/library/components/LibraryFilterMenu.svelte';
	import { rememberFilters } from '$lib/features/library/state/rememberedFilters.svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';

	interface Props {
		mode: 'all' | 'favorites';
		tabs?: Snippet;
		restoreTop?: number | null;
		ontopchange?: (top: number) => void;
		onrestorehandled?: () => void;
	}

	let { mode, tabs, restoreTop = null, ontopchange, onrestorehandled }: Props = $props();

	// Rows are read in blocks by their position in the list.
	const BLOCK = 100;
	const ROW_PITCH = 65;
	const SEARCH_DEBOUNCE_MS = 300;

	const sortLabels = {
		recent: 'Recently Added',
		oldest: 'Oldest Added',
		title: 'Title A-Z',
		'title-desc': 'Title Z-A',
		artist: 'Artist A-Z',
		'artist-desc': 'Artist Z-A',
		album: 'Album A-Z',
		'album-desc': 'Album Z-A',
		'server-plays': 'Least played on server',
		'server-plays-desc': 'Most played on server'
	} satisfies Record<Exclude<LibraryTrackSort, 'hearted' | 'random'>, string>;
	const canSeeServerPlays = $derived(authStore.isAdmin);
	const validSorts = $derived(
		(Object.keys(sortLabels) as (keyof typeof sortLabels)[]).filter(
			(sort) => canSeeServerPlays || !sort.startsWith('server-plays')
		)
	);
	const columnLabels = {
		serverPlays: 'Server plays',
		artist: 'Artist',
		album: 'Album',
		format: 'Format',
		duration: 'Duration',
		position: 'Disc / track',
		rating: 'My rating',
		plays: 'My plays',
		lastPlayed: 'Last played',
		added: 'Date added'
	};
	type Column = keyof typeof columnLabels;
	const labels = $derived.by(() => {
		const { serverPlays, ...personal } = columnLabels;
		return { ...personal, ...(canSeeServerPlays ? { serverPlays } : {}) };
	});

	const columnSorts: Partial<Record<Column, readonly [LibraryTrackSort, LibraryTrackSort]>> = {
		artist: ['artist', 'artist-desc'],
		album: ['album', 'album-desc'],
		added: ['oldest', 'recent'],
		serverPlays: ['server-plays', 'server-plays-desc']
	};
	const columns = $derived(
		readColumns<Column>(page.url.searchParams.get('columns'), columnLabels, [
			'artist',
			'album',
			'format',
			'duration',
			'added'
		]).filter((column) => column !== 'serverPlays' || canSeeServerPlays)
	);
	const wide = new MediaQuery('min-width: 1024px');
	const compactColumns = $derived(
		columns.filter((column) => column !== 'artist' && column !== 'album')
	);
	const hasCompactDetails = $derived(!wide.current && compactColumns.length > 0);
	const tableColumns = $derived(
		`minmax(12rem, 2fr) ${columns.map(() => 'minmax(6rem, 1fr)').join(' ')} 2rem`
	);
	const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' });

	const initialMode = untrack(() => mode);

	// Browse state lives in the url, as on the album and artist lists, so
	// it can be shared, survives back and forward, and is remembered.
	const browse = $derived.by(() => {
		const sp = page.url.searchParams;
		const favorites = mode === 'favorites' || sp.get('favorites') === '1';
		const rawSort = sp.get('sort') as LibraryTrackSort | null;
		const valid =
			rawSort &&
			(validSorts.some((sort) => sort === rawSort) || (favorites && rawSort === 'hearted'));
		return {
			q: sp.get('q') ?? '',
			sort: (valid ? rawSort : favorites ? 'hearted' : 'recent') as LibraryTrackSort,
			favorites,
			formats: (sp.get('formats') ?? '')
				.split(',')
				.map((format) => format.trim().toLowerCase())
				.filter(Boolean),
			formatMode: (sp.get('format_mode') === 'without' ? 'without' : 'with') as FormatMode,
			rating: Math.min(5, Math.max(0, Number(sp.get('rating')) || 0)),
			ratingMode: (sp.get('rating_mode') === 'at_most' ? 'atMost' : 'atLeast') as RatingMode
		};
	});
	const filters = $derived<LibraryTrackFilters>({
		...(browse.formats.length ? { formats: browse.formats, formatMode: browse.formatMode } : {}),
		...(browse.rating > 0
			? {
					rating: browse.rating,
					ratingMode: browse.ratingMode === 'atMost' ? ('at_most' as const) : ('at_least' as const)
				}
			: {})
	});
	const filtered = $derived(browse.formats.length > 0 || browse.rating > 0);

	// Local edits win over the url term until back or forward re-syncs it.
	let searchQuery = $derived(browse.q);
	const statsQuery = getLibraryStatsQuery();
	// The tracks of each format, lowercased like the filter.
	const formatCounts = $derived.by(() => {
		const counts: Record<string, number> = {};
		for (const [format, count] of Object.entries(statsQuery.data?.format_breakdown ?? {})) {
			const key = format.toLowerCase();
			counts[key] = (counts[key] ?? 0) + count;
		}
		return Object.entries(counts)
			.sort(([a, countA], [b, countB]) => countB - countA || a.localeCompare(b))
			.map(([format, count]) => ({ format, album_count: count }));
	});
	rememberFilters(initialMode === 'favorites' ? 'favorite-tracks' : 'tracks', [
		'formats',
		'format_mode',
		'rating',
		'rating_mode',
		'columns'
	]);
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

	const params = $derived(
		libraryTrackParams(BLOCK, browse.sort, browse.q, browse.favorites, filters)
	);
	// The orders by a name have a letter index.
	const named = $derived(params.sort != null && ['title', 'artist', 'album'].includes(params.sort));

	let range = $state<VirtualRange>({ start: 0, end: 0, top: 0 });
	// The blocks the mounted rows fall in, and always the first, which
	// carries the total.
	const offsets = $derived.by(() => {
		const out = [0];
		const last = Math.max(0, range.end - 1);
		for (let at = Math.floor(range.start / BLOCK) * BLOCK; at <= last; at += BLOCK) {
			if (at > 0) out.push(at);
		}
		return out;
	});
	const blocks = getLibraryTrackBlocksQuery(
		() => ({
			...params,
			...(columns.includes('plays') || columns.includes('lastPlayed')
				? { includePlayStats: true }
				: {}),
			...(columns.includes('serverPlays') ? { includeServerPlays: true } : {})
		}),
		() => offsets
	);
	const ratings = getRatingsQuery(() =>
		columns.includes('rating')
			? {
					trackIds: blocks.flatMap((block, i) =>
						offsets[i] + BLOCK > range.start
							? (block.data?.items.map((track) => track.id) ?? [])
							: []
					)
				}
			: null
	);
	const firstBlock = $derived(blocks[0]);
	const lettersQuery = getLibraryTrackLettersQuery(
		() => params,
		() => named
	);
	const total = $derived(firstBlock?.data?.total ?? 0);

	function blockAt(index: number) {
		const at = Math.floor(index / BLOCK) * BLOCK;
		return blocks[offsets.indexOf(at)]?.data;
	}

	function trackAt(index: number): TrackView | undefined {
		return blockAt(index)?.items[index % BLOCK];
	}

	let list = $state<VirtualRows>();

	// A new search, order or filter starts the list at the top.
	let shownList = '';
	$effect(() => {
		const key = JSON.stringify(params);
		if (shownList && key !== shownList) {
			untrack(() => {
				if (range.top > 0) list?.scrollToIndex(0);
			});
		}
		shownList = key;
	});

	// Back to the list lands on the row that was at the top.
	$effect(() => {
		if (restoreTop === null || total === 0 || !list) return;
		if (Math.abs(range.top - restoreTop) > 1) list.scrollToIndex(restoreTop);
		onrestorehandled?.();
	});

	const fromLibrary = (items: TrackView[]) =>
		withPlayedFrom(buildDiscoveryQueueFromLocal(items), { kind: 'library' });

	const queue = createLibraryTrackQueue({
		buildQueue: fromLibrary,
		playQueue: (items, startIndex, shuffle) => playerStore.playQueue(items, startIndex, shuffle),
		appendQueue: (items) => playerStore.appendQueueSilent(items),
		reshuffle: () => playerStore.regenerateShuffleOrder(),
		toast: (message, type) => toastStore.show({ message, type })
	});
	$effect(() => () => queue.abort());

	function handleSearchInput() {
		clearTimeout(searchTimeout);
		searchTimeout = setTimeout(
			() => setParams({ q: searchQuery.trim() || null }),
			SEARCH_DEBOUNCE_MS
		);
	}

	function clearSearch() {
		searchQuery = '';
		clearTimeout(searchTimeout);
		setParams({ q: null });
	}

	function setSort(sort: LibraryTrackSort) {
		setParams({ sort: sort === (browse.favorites ? 'hearted' : 'recent') ? null : sort });
	}

	function sortColumn(
		[ascending, descending]: readonly [LibraryTrackSort, LibraryTrackSort],
		newestFirst = false
	) {
		setSort(
			browse.sort === ascending
				? descending
				: browse.sort === descending || !newestFirst
					? ascending
					: descending
		);
	}

	function columnOrder([ascending, descending]: readonly [LibraryTrackSort, LibraryTrackSort]) {
		return browse.sort === ascending ? 'asc' : browse.sort === descending ? 'desc' : undefined;
	}

	function resetFilters() {
		setParams({
			formats: null,
			format_mode: null,
			rating: null,
			rating_mode: null,
			...(mode === 'all' ? { favorites: null } : {}),
			...(mode === 'all' && browse.favorites ? { sort: null } : {})
		});
	}

	// Plays from the row's position in the list to the end.
	function playTrack(index: number) {
		void queue.playFrom(index, browse.sort, browse.q, browse.favorites, filters);
	}

	function playAll() {
		const first = firstBlock?.data;
		void queue.playAll(browse.sort, browse.q, first ?? null, browse.favorites, filters);
	}

	function shuffleAll() {
		void queue.shuffleAll(browse.q, browse.favorites, filters);
	}

	function addTrackToQueue(track: TrackView) {
		const items = fromLibrary([track]);
		if (items.length === 0) return;
		playerStore.addMultipleToQueue(items);
		toastStore.show({ message: `"${track.title}" was added to the queue`, type: 'info' });
	}

	function playTrackNext(track: TrackView) {
		const items = fromLibrary([track]);
		if (items.length === 0) return;
		playerStore.playMultipleNext(items);
		toastStore.show({ message: `"${track.title}" will play next`, type: 'info' });
	}

	function getTrackMenuItems(track: TrackView): MenuItem[] {
		return [
			{ label: 'Add to Queue', icon: ListPlus, onclick: () => addTrackToQueue(track) },
			{ label: 'Play Next', icon: ListStart, onclick: () => playTrackNext(track) },
			{
				label: 'Start radio',
				icon: Radio,
				onclick: () => void startRadio({ seed_type: 'track', seed_id: track.id })
			}
		];
	}

	function isTrackPlaying(track: TrackView): boolean {
		return (
			playerStore.isPlaying &&
			playerStore.currentQueueItem?.trackSourceId === track.id &&
			playerStore.currentQueueItem?.sourceType === 'local'
		);
	}
</script>

{#snippet playButtons()}
	{#if queue.loading}
		<Button
			variant="primary"
			size="display"
			onclick={() => queue.abort()}
			aria-label="Stop loading tracks"
		>
			<LoaderCircle class="size-5 animate-spin motion-keep" aria-hidden="true" />
			{queue.progressText ?? 'Loading tracks'}
		</Button>
	{:else}
		<Button
			variant="primary"
			size="display"
			icon={Play}
			onclick={playAll}
			aria-label="Play all tracks"
		>
			Play All
		</Button>
		<Button
			variant="outline"
			size="display"
			icon={Shuffle}
			onclick={shuffleAll}
			aria-label="Shuffle all tracks"
		>
			Shuffle
		</Button>
	{/if}
{/snippet}

{#snippet trackCell(column: Column, track: TrackView, index: number)}
	{@const history = blockAt(index)?.play_stats?.[track.id]}
	{#if column === 'artist'}{track.artist_name}
	{:else if column === 'album'}{track.album_title}
	{:else if column === 'format'}<LibraryFormatBadge
			format={track.format}
			bitrate={track.bit_rate}
			size="badge-xs"
		/>
	{:else if column === 'duration'}{track.duration_seconds == null
			? '—'
			: formatDurationSec(track.duration_seconds)}
	{:else if column === 'position'}{track.track_number == null
			? '—'
			: `${track.disc_number ?? 1} / ${track.track_number}`}
	{:else if column === 'rating'}
		{@const rating = ratingOf(ratings.data, 'track', track.id)}
		{rating ? `${rating} / 5` : '—'}
	{:else if column === 'plays'}{history?.play_count?.toLocaleString() ?? '—'}
	{:else if column === 'serverPlays'}
		{(blockAt(index)?.server_plays?.[track.id] ?? 0).toLocaleString()}
	{:else if column === 'lastPlayed'}{history?.last_played == null
			? '—'
			: date.format(history.last_played * 1000)}
	{:else}{track.date_added == null ? '—' : date.format(track.date_added * 1000)}
	{/if}
{/snippet}

{#snippet row(track: TrackView, index: number)}
	{@const playing = isTrackPlaying(track)}
	<div
		role="presentation"
		class="group grid items-center gap-3 px-3 transition-colors {hasCompactDetails
			? 'h-20'
			: 'h-16'} {playing ? 'bg-selected' : 'hover:bg-neutral'}"
		style:grid-template-columns={wide.current ? tableColumns : 'minmax(0, 1fr) auto'}
	>
		<div role="cell" class="min-w-0">
			<button
				type="button"
				class="flex w-full min-w-0 cursor-pointer items-center gap-3 py-2 text-left focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus"
				onclick={() => playTrack(index)}
				aria-label="Play {track.title}"
			>
				<span class="relative h-12 w-12 shrink-0">
					<AlbumImage
						albumId={track.album_id}
						mbid={track.release_group_mbid ?? ''}
						available={track.cover_available}
						artMissing={track.art_missing}
						alt={track.album_title}
						size="full"
						requestSize={250}
						rounded="md"
						className="h-12 w-12 ring-1 ring-base-content/10"
					/>
					<span
						class="absolute inset-0 flex items-center justify-center rounded-md bg-black/45 opacity-0 transition-opacity {playing
							? 'opacity-100'
							: 'group-hover:opacity-100'}"
					>
						{#if playing}
							<NowPlayingIndicator />
						{:else}
							<Play class="h-5 w-5 fill-current text-white" />
						{/if}
					</span>
				</span>

				<span class="min-w-0 flex-1">
					<span class="flex min-w-0 items-center gap-2">
						<span class="truncate text-sm font-semibold {playing ? 'text-title' : ''}">
							{track.title}
						</span>
						{#if playing}
							<span
								class="shrink-0 font-mono text-[0.6875rem] font-semibold tracking-widest text-title uppercase"
							>
								Playing
							</span>
						{/if}
					</span>
					{#if !wide.current || !columns.includes('artist') || !columns.includes('album')}
						<span class="block truncate font-mono text-xs text-muted">
							{[
								(!wide.current || !columns.includes('artist')) && track.artist_name,
								(!wide.current || !columns.includes('album')) && track.album_title
							]
								.filter(Boolean)
								.join(' · ')}
						</span>
					{/if}
					{#if hasCompactDetails}
						<span class="flex items-center gap-2 overflow-hidden text-xs text-muted">
							{#each compactColumns as column (column)}
								<span class="shrink-0" title={columnLabels[column]}>
									{@render trackCell(column, track, index)}
								</span>
							{/each}
						</span>
					{/if}
				</span>
			</button>
		</div>
		{#if wide.current}
			{#each columns as column (column)}
				<div role="cell" class="truncate text-xs text-muted">
					{@render trackCell(column, track, index)}
				</div>
			{/each}
		{/if}
		<div
			role="cell"
			class="shrink-0 transition-opacity [@media(hover:hover)]:lg:opacity-0 group-focus-within:opacity-100 group-hover:opacity-100"
		>
			<ContextMenu items={getTrackMenuItems(track)} position="end" size="xs" />
		</div>
	</div>
{/snippet}

<ListPageHeader
	title={mode === 'favorites' ? 'Favourites' : 'All Tracks'}
	count={firstBlock?.data ? `${total.toLocaleString()} ${total === 1 ? 'track' : 'tracks'}` : null}
	ticket={mode === 'favorites' ? 'DN / CC 3.2 - FAV' : 'DN / CC 3.2 - TRK'}
	backHref={withBasePath('/library')}
	backLabel="Back to library"
	actions={total > 0 ? playButtons : undefined}
/>

<div class="px-4 pb-10 sm:px-6 lg:px-8">
	{@render tabs?.()}

	<div class="dn-toolbar">
		<div class="dn-toolbar__grow">
			<Input
				icon={Search}
				label="Search tracks"
				placeholder="Search tracks..."
				class="w-full pr-12"
				bind:value={searchQuery}
				oninput={handleSearchInput}
			/>
			{#if searchQuery}
				<IconButton
					size="sm"
					icon={X}
					label="Clear search"
					class="absolute right-2 top-1/2 -translate-y-1/2"
					onclick={clearSearch}
				/>
			{/if}
		</div>
		{#if !wide.current}
			<select
				class="select dn-toolbar__select"
				value={browse.sort}
				onchange={(e) => setSort(e.currentTarget.value as LibraryTrackSort)}
				aria-label="Sort tracks"
			>
				{#if browse.favorites}<option value="hearted">Recently Favourited</option>{/if}
				{#each validSorts as sort (sort)}
					<option value={sort}>{sortLabels[sort]}</option>
				{/each}
			</select>
		{:else if browse.favorites && browse.sort !== 'hearted'}
			<Button variant="ghost" size="sm" onclick={() => setSort('hearted')}>
				Recently Favourited
			</Button>
		{/if}
		<LibraryColumns
			title="Track columns"
			{labels}
			selected={columns}
			onchange={(next) => setParams({ columns: next.join(',') || 'none' })}
		/>
		<LibraryFilterMenu
			{formatCounts}
			countLabel="tracks"
			formats={browse.formats}
			formatMode={browse.formatMode}
			onFormats={(next, formatMode) =>
				setParams({
					formats: next.length ? next.join(',') : null,
					format_mode: formatMode === 'without' && next.length ? 'without' : null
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
				? (value) => setParams({ favorites: value ? '1' : null, sort: null })
				: undefined}
			onReset={resetFilters}
		/>
	</div>

	<QueryBoundary query={firstBlock} what="your tracks" isEmpty={(data) => data.items.length === 0}>
		{#snippet loading()}
			<div class="overflow-hidden rounded-xl border border-line bg-base-200">
				{#each Array(12) as _, i (i)}
					<div class="flex items-center gap-3 px-3 py-2">
						<div class="skeleton h-12 w-12 shrink-0 rounded-md"></div>
						<div class="flex-1 space-y-2">
							<div class="skeleton h-3.5 w-48"></div>
							<div class="skeleton h-3 w-32"></div>
						</div>
						<div class="skeleton h-3 w-10 shrink-0"></div>
					</div>
				{/each}
			</div>
		{/snippet}
		{#snippet empty()}
			<EmptyState
				icon={Music2}
				title={browse.q || filtered
					? 'No matches'
					: browse.favorites
						? 'No favourite tracks yet'
						: 'No tracks yet'}
				description={browse.q || filtered
					? 'Try another search term or filter.'
					: browse.favorites
						? 'Tap the heart on a track to add it here.'
						: 'Scan your library to see tracks here.'}
			/>
		{/snippet}
		<div class="flex items-start gap-2">
			<div
				class="min-w-0 flex-1"
				class:overflow-x-auto={wide.current}
				role={wide.current ? 'region' : undefined}
				aria-label={wide.current ? 'Track columns' : undefined}
			>
				{#snippet tableHeader()}
					<div
						role="row"
						aria-rowindex={1}
						class="grid gap-3 rounded-t-xl border border-b-0 border-line bg-base-300 px-3 text-xs"
						style:grid-template-columns={tableColumns}
					>
						<ColumnHeading
							label="Track"
							order={columnOrder(['title', 'title-desc'])}
							onsort={() => sortColumn(['title', 'title-desc'])}
						/>
						{#each columns as column (column)}
							{@const sorts = columnSorts[column]}
							<ColumnHeading
								label={columnLabels[column]}
								order={sorts && columnOrder(sorts)}
								onsort={sorts
									? () => sortColumn(sorts, column === 'added' || column === 'serverPlays')
									: undefined}
							/>
						{/each}
						<div role="columnheader" aria-label="Actions"></div>
					</div>
				{/snippet}
				<VirtualRows
					bind:this={list}
					count={total}
					pitch={hasCompactDetails ? ROW_PITCH + 16 : ROW_PITCH}
					label={browse.favorites ? 'Favourite tracks' : 'All tracks'}
					header={wide.current ? tableHeader : undefined}
					minWidth={wide.current ? `${16 + columns.length * 6.75}rem` : undefined}
					class="divide-y divide-line/60 overflow-hidden border border-line bg-base-200 {wide.current
						? 'rounded-b-xl'
						: 'rounded-xl'}"
					onrange={(next) => {
						range = next;
						ontopchange?.(next.top);
					}}
				>
					{#snippet item(index)}
						{@const track = trackAt(index)}
						{#if track}
							{@render row(track, index)}
						{:else}
							<div
								role="cell"
								class="flex items-center gap-3 px-3 py-2"
								data-placeholder
								tabindex="-1"
								aria-busy="true"
								aria-label="Loading"
							>
								<div class="skeleton h-12 w-12 shrink-0 rounded-md"></div>
								<div class="flex-1 space-y-2">
									<div class="skeleton h-3.5 w-48 max-w-full"></div>
									<div class="skeleton h-3 w-32 max-w-full"></div>
								</div>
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

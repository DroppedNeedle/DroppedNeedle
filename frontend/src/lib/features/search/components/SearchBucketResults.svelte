<script lang="ts">
	import { onDestroy, onMount, untrack } from 'svelte';
	import { SvelteMap } from 'svelte/reactivity';
	import { browser } from '$app/environment';
	import SearchAlbumCard from './SearchAlbumCard.svelte';
	import SearchArtistCard from './SearchArtistCard.svelte';
	import SearchEmpty from './SearchEmpty.svelte';
	import SearchHeader from './SearchHeader.svelte';
	import SearchLanding from './SearchLanding.svelte';
	import SearchNotice from './SearchNotice.svelte';
	import { recentSearches } from '../state/recentSearches.svelte';
	import SearchShelf from './SearchShelf.svelte';
	import SearchSongList from './SearchSongList.svelte';
	import SearchTopResults from './SearchTopResults.svelte';
	import { getSearchStatusNotice } from './searchStatus';
	import MediaTileSkeleton from '$lib/media/MediaTileSkeleton.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import type { Album, EnrichmentSource } from '$lib/features/album/queries/types';
	import type { SearchRemoteStatus } from '../queries/types';
	import { applyAlbumEnrichment, applyArtistEnrichment } from '../queries/enrichment';
	import {
		SEARCH_BUCKET_PAGE_SIZE,
		getSearchBucketV3Query,
		getSearchEnrichBatchV3Query,
		type EnrichmentResponseV3,
		type SearchBucketResponseV3
	} from '../queries/SearchV3Queries.svelte';
	import type { SearchV3Bucket } from '../queries/SearchQueryKeyFactory';
	import { SearchEnrichCollector, mergeEnrichment } from '../queries/SearchV3Enrichment.svelte';
	import {
		dedupeByMbid,
		searchSongKey,
		toSearchSongs,
		toV1Album,
		toV1Artist,
		type SearchSong
	} from '../queries/SearchV3Adapters';
	import { Disc3, Mic, Music } from 'lucide-svelte';

	interface Props {
		bucket: SearchV3Bucket;
		query: string;
	}

	let { bucket, query }: Props = $props();

	let normalizedQuery = $derived(query.trim());
	let offset = $state(0);
	// Answered pages filed under their echoed offset, so pages land in order
	// even if they resolve out of order. Identity comparison against the raw
	// response tells a fresh answer from an already-filed one on retries.
	let pages = new SvelteMap<number, SearchBucketResponseV3>();
	let enrichment: EnrichmentResponseV3 | null = $state.raw(null);
	let enrichmentSource: EnrichmentSource = $state(null);
	let sentinel = $state<HTMLElement>();

	const pageQuery = getSearchBucketV3Query(
		() => bucket,
		() => normalizedQuery,
		() => SEARCH_BUCKET_PAGE_SIZE,
		() => offset
	);
	const enrichCollector = new SearchEnrichCollector();
	const enrichQuery = getSearchEnrichBatchV3Query(() => enrichCollector.body);

	let sortedPages = $derived(
		[...pages.entries()].sort(([left], [right]) => left - right).map(([, page]) => page)
	);

	// ids differ in case between MusicBrainz and library rows
	function sameMbid(album: Album, top: Album | null): boolean {
		return album.musicbrainz_id.toLowerCase() === top?.musicbrainz_id.toLowerCase();
	}

	// pages can repeat a release group, and the grid is keyed on its id
	let baseAlbums = $derived(
		bucket === 'albums' ? dedupeByMbid(sortedPages.flatMap((p) => p.results.map(toV1Album))) : []
	);
	let albums = $derived(enrichment ? applyAlbumEnrichment(baseAlbums, enrichment) : baseAlbums);
	let topAlbum = $derived.by(() => {
		const top = bucket === 'albums' ? pages.get(0)?.top_result : null;
		return top ? toV1Album(top) : null;
	});
	let shownAlbums = $derived(topAlbum ? albums.filter((a) => !sameMbid(a, topAlbum)) : albums);

	let baseArtists = $derived(
		bucket === 'artists' ? sortedPages.flatMap((p) => p.results.map(toV1Artist)) : []
	);
	let artists = $derived(enrichment ? applyArtistEnrichment(baseArtists, enrichment) : baseArtists);
	let topArtist = $derived.by(() => {
		const top = bucket === 'artists' ? pages.get(0)?.top_result : null;
		return top ? toV1Artist(top) : null;
	});
	let shownArtists = $derived(
		topArtist ? artists.filter((a) => a.musicbrainz_id !== topArtist.musicbrainz_id) : artists
	);

	// A song can move between pages while they load (a scan renames it):
	// keep its first appearance.
	let songs = $derived.by(() => {
		if (bucket !== 'tracks') return [] as SearchSong[];
		const seen: Record<string, true> = Object.create(null);
		const out: SearchSong[] = [];
		for (const page of sortedPages) {
			for (const song of toSearchSongs(page.results)) {
				const key = searchSongKey(song);
				if (seen[key]) continue;
				seen[key] = true;
				out.push(song);
			}
		}
		return out;
	});

	let remoteStatus: SearchRemoteStatus = $derived(
		pageQuery.isError ? 'error' : (pages.get(0)?.status ?? 'ok')
	);
	let statusNotice = $derived(getSearchStatusNotice(remoteStatus, bucket, false));
	let loading = $derived(pageQuery.isPending || pageQuery.isFetching);
	// The boundary answers for the first page: later pages load under the
	// rows already shown, with the spinner below them.
	let firstPage = $derived({
		data: pages.size > 0 ? songs : undefined,
		isPending: pageQuery.isPending,
		isError: pageQuery.isError,
		error: pageQuery.error,
		refetch: resetAndLoad
	});
	let hasMore = $derived.by(() => {
		if (pages.size === 0) return true;
		const lastPage = pages.get(Math.max(...pages.keys()));
		if (!lastPage) return false;
		const count =
			bucket === 'tracks' ? toSearchSongs(lastPage.results).length : lastPage.results.length;
		return count >= SEARCH_BUCKET_PAGE_SIZE;
	});

	function loadMore() {
		if (loading || !hasMore || !normalizedQuery) return;
		offset += SEARCH_BUCKET_PAGE_SIZE;
	}

	function resetAndLoad() {
		pages.clear();
		enrichCollector.reset();
		enrichment = null;
		enrichmentSource = null;
		if (offset === 0) {
			void pageQuery.refetch();
		} else {
			offset = 0;
		}
	}

	function retryRemoteSearch() {
		if (loading || !normalizedQuery) return;
		resetAndLoad();
	}

	$effect(() => {
		if (normalizedQuery.length >= 2) {
			const queryToSave = normalizedQuery;
			untrack(() => recentSearches.record(queryToSave));
		}
	});

	$effect(() => {
		void normalizedQuery;
		void bucket;
		offset = 0;
		pages.clear();
		enrichCollector.reset();
		enrichment = null;
		enrichmentSource = null;
	});

	$effect(() => {
		const page = pageQuery.data;
		if (!page || pages.get(page.offset) === page) return;
		pages.set(page.offset, page);
	});

	$effect(() => {
		const result = enrichQuery.data;
		if (result) {
			enrichment = mergeEnrichment(
				untrack(() => enrichment),
				result
			);
			enrichmentSource = result.source ?? null;
		}
	});

	$effect(() => {
		if (!browser || !sentinel) return;
		const current = new IntersectionObserver(
			(entries) => {
				const entry = entries.at(-1);
				if (!entry) return;
				if (entry.isIntersecting) loadMore();
			},
			{ threshold: 0.1 }
		);
		current.observe(sentinel);
		return () => current.disconnect();
	});

	onMount(() => {
		if (!browser) return;
		const handleRefresh = () => resetAndLoad();
		window.addEventListener('search-refresh', handleRefresh);
		return () => window.removeEventListener('search-refresh', handleRefresh);
	});

	onDestroy(() => {
		enrichCollector.dispose();
	});
</script>

{#snippet sentinelBar()}
	<div bind:this={sentinel} class="flex h-20 items-center justify-center">
		{#if loading}
			<span class="loading loading-spinner loading-md text-primary"></span>
		{:else if !hasMore}
			<p class="font-mono text-xs tracking-widest text-muted uppercase">No more results</p>
		{/if}
	</div>
{/snippet}

<SearchHeader query={normalizedQuery} current={bucket} />

<div class="px-4 pt-4 pb-10 sm:px-6 lg:px-8">
	{#if normalizedQuery && statusNotice}
		<div class="mb-8">
			<SearchNotice notice={statusNotice} onretry={retryRemoteSearch} />
		</div>
	{/if}
	{#if !normalizedQuery}
		<SearchLanding {bucket} />
	{:else if bucket === 'tracks'}
		<QueryBoundary query={firstPage} what="songs">
			{#snippet loading()}
				<div class="overflow-hidden rounded-box border border-line bg-base-200">
					{#each Array(12) as _, i (`loading-song-${i}`)}
						<div class="flex min-h-16 items-center gap-3.5 px-3.5 py-2">
							<div class="skeleton size-12 shrink-0 rounded-md"></div>
							<div class="flex-1 space-y-2">
								<div class="skeleton h-3.5 w-48"></div>
								<div class="skeleton h-3 w-32"></div>
							</div>
						</div>
					{/each}
				</div>
			{/snippet}
			{#snippet empty()}
				<SearchEmpty icon={Music} title="No songs found" text="Try a different search." />
			{/snippet}
			{#snippet children(loaded)}
				<SearchSongList songs={loaded} />
				{@render sentinelBar()}
			{/snippet}
		</QueryBoundary>
	{:else if bucket === 'albums'}
		{#if loading && albums.length === 0}
			<SearchShelf label="Loading albums" busy>
				{#each Array(14) as _, i (`loading-album-${i}`)}
					<MediaTileSkeleton />
				{/each}
			</SearchShelf>
		{:else if albums.length === 0 && !loading}
			<SearchEmpty icon={Disc3} title="No albums found" text="Try a different search." />
		{:else}
			{#if topAlbum}
				<section class="mb-10">
					<SectionHead title="Top album" />
					<SearchTopResults
						album={topAlbum}
						onalbumintent={() => topAlbum && enrichCollector.requestAlbum(topAlbum)}
					/>
				</section>
			{/if}
			<section>
				<SectionHead title="Albums" />
				<SearchShelf label="Album search results" busy={loading}>
					{#each shownAlbums as album, index (album.musicbrainz_id)}
						<SearchAlbumCard
							{album}
							lazy={index >= 14}
							{enrichmentSource}
							onenrichmentrequest={() => enrichCollector.requestAlbum(album)}
						/>
					{/each}
				</SearchShelf>
			</section>
			{@render sentinelBar()}
		{/if}
	{:else if loading && artists.length === 0}
		<SearchShelf label="Loading artists" busy>
			{#each Array(14) as _, i (`loading-artist-${i}`)}
				<MediaTileSkeleton kind="artist" />
			{/each}
		</SearchShelf>
	{:else if artists.length === 0 && !loading}
		<SearchEmpty icon={Mic} title="No artists found" text="Try a different search." />
	{:else}
		{#if topArtist}
			<section class="mb-10">
				<SectionHead title="Top artist" />
				<SearchTopResults
					artist={topArtist}
					onartistintent={() => topArtist && enrichCollector.requestArtist(topArtist)}
				/>
			</section>
		{/if}
		<section>
			<SectionHead title="Artists" />
			<SearchShelf label="Artist search results" busy={loading}>
				{#each shownArtists as artist (artist.musicbrainz_id)}
					<SearchArtistCard
						{artist}
						{enrichmentSource}
						onenrichmentrequest={() => enrichCollector.requestArtist(artist)}
					/>
				{/each}
			</SearchShelf>
		</section>
		{@render sentinelBar()}
	{/if}
</div>

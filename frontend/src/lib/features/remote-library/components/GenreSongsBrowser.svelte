<script lang="ts">
	import { onDestroy } from 'svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import GenrePillFilter from './GenrePillFilter.svelte';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { Layers } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import DiscoveryShelf from './DiscoveryShelf.svelte';
	import DiscoveryTrackTable from './DiscoveryTrackTable.svelte';

	export type BrowseTrack = {
		id: string;
		title: string;
		artist_name: string;
		album_name: string;
		duration_seconds: number;
		image_url?: string | null;
	};

	type Props = {
		genres: string[];
		fetchSongs: (
			genres: string[],
			limit: number,
			offset: number,
			signal?: AbortSignal
		) => Promise<BrowseTrack[]>;
		buildQueue: (tracks: BrowseTrack[]) => QueueItem[];
		multiSelect?: boolean;
	};

	let { genres, fetchSongs, buildQueue, multiSelect = false }: Props = $props();

	let selectedGenres = $state.raw<string[]>([]);
	let songs = $state.raw<BrowseTrack[]>([]);
	let loading = $state(false);
	let error = $state<string | null>(null);
	let offset = $state(0);
	let hasMore = $state(false);
	const PAGE_SIZE = 50;

	let requestGen = 0;
	let activeController: AbortController | null = null;

	function cancelPending() {
		requestGen += 1;
		activeController?.abort();
		activeController = null;
		loading = false;
	}

	onDestroy(cancelPending);

	async function loadSongs(genreList: string[], append = false) {
		if (genreList.length === 0) return;
		if (append && loading) return;
		const nextOffset = append ? offset + PAGE_SIZE : 0;
		if (!append) {
			activeController?.abort();
			offset = 0;
			songs = [];
			hasMore = false;
		}
		const gen = ++requestGen;
		const controller = new AbortController();
		activeController = controller;
		error = null;
		loading = true;
		try {
			const result = await fetchSongs([...genreList], PAGE_SIZE, nextOffset, controller.signal);
			if (gen !== requestGen || controller.signal.aborted) return;
			offset = nextOffset;
			songs = append ? [...songs, ...result] : result;
			hasMore = result.length >= PAGE_SIZE;
		} catch (err) {
			if (gen !== requestGen || controller.signal.aborted) return;
			error = err instanceof Error && err.message ? err.message : "Couldn't load songs.";
		} finally {
			if (gen === requestGen) {
				loading = false;
				if (activeController === controller) activeController = null;
			}
		}
	}

	function handleSelect(genre: string | undefined) {
		if (!genre) {
			selectedGenres = [];
			cancelPending();
			songs = [];
			offset = 0;
			hasMore = false;
			error = null;
			return;
		}
		if (multiSelect) {
			const idx = selectedGenres.indexOf(genre);
			if (idx >= 0) {
				selectedGenres = selectedGenres.filter((g) => g !== genre);
			} else {
				selectedGenres = [...selectedGenres, genre];
			}
			if (selectedGenres.length > 0) {
				void loadSongs(selectedGenres);
			} else {
				cancelPending();
				songs = [];
				offset = 0;
				hasMore = false;
				error = null;
			}
		} else {
			if (selectedGenres[0] === genre && loading) return;
			selectedGenres = [genre];
			void loadSongs([genre]);
		}
	}

	function loadMore() {
		if (loading || selectedGenres.length === 0) return;
		void loadSongs(selectedGenres, true);
	}

	function playSongs(startIndex = 0) {
		if (songs.length === 0) return;
		const items = buildQueue(songs);
		playerStore.playQueue(items, startIndex);
	}

	function shuffleSongs() {
		if (songs.length === 0) return;
		const items = buildQueue(songs);
		playerStore.playQueue(items, 0, true);
	}
</script>

<DiscoveryShelf
	title="Browse by Genre"
	icon={Layers}
	sub={multiSelect ? 'Pick one genre or several.' : 'One genre at a time.'}
	loading={loading && songs.length === 0}
	empty={songs.length === 0 && !error}
	emptyMessage={selectedGenres.length > 0
		? `No songs found for ${selectedGenres.join(', ')}.`
		: 'Pick a genre to browse tracks.'}
	onplayall={songs.length > 0 ? () => playSongs() : undefined}
	playAllLabel="Play All"
	onshuffle={songs.length > 0 ? shuffleSongs : undefined}
>
	{#snippet filters()}
		<GenrePillFilter
			{genres}
			selected={multiSelect ? undefined : selectedGenres[0]}
			selectedMultiple={multiSelect ? selectedGenres : undefined}
			{multiSelect}
			onselect={handleSelect}
		/>
	{/snippet}
	{#if songs.length > 0}
		<DiscoveryTrackTable tracks={songs} onplay={(i) => playSongs(i)} />
	{/if}
	{#if error}
		<div role="alert" class="alert alert-error alert-soft my-2">
			<span>{error}</span>
			<Button
				variant="outline"
				size="sm"
				onclick={() => void loadSongs(selectedGenres, songs.length > 0)}
			>
				Try again
			</Button>
		</div>
	{/if}
	{#if !error && hasMore}
		<div class="flex justify-center py-2">
			<Button variant="outline" size="display-sm" {loading} disabled={loading} onclick={loadMore}>
				Show more
			</Button>
		</div>
	{/if}
</DiscoveryShelf>

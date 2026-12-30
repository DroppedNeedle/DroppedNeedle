<script lang="ts">
	import { Search, X, Music2, Play, ArrowUpRight } from 'lucide-svelte';
	import { fly } from '$lib/ui/motion';
	import { getLibrarySearchQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import type { TrackView } from '$lib/features/library/queries/types';
	import { artistHref, libraryAlbumHref } from '$lib/utils/entityRoutes';
	import { trackCountLabel } from '$lib/utils/trackCount';
	import { withBasePath } from '$lib/utils/basePath';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';

	let term = $state('');
	let debounced = $state('');
	let focused = $state(false);
	let inputEl = $state<HTMLInputElement | null>(null);
	let rootEl = $state<HTMLElement>();

	// debounce so each keystroke doesn't fire three endpoints
	$effect(() => {
		const next = term;
		const handle = setTimeout(() => (debounced = next.trim()), 180);
		return () => clearTimeout(handle);
	});

	const searchQuery = getLibrarySearchQuery(() => debounced);
	const results = $derived(searchQuery.data);
	const open = $derived(focused && debounced.length >= 2);
	const total = $derived(
		results ? results.artists.length + results.albums.length + results.tracks.length : 0
	);
	const showSkeleton = $derived(searchQuery.isLoading && !results);
	const discoverHref = $derived(withBasePath(`/search?q=${encodeURIComponent(term.trim())}`));

	function clear() {
		term = '';
		debounced = '';
		inputEl?.focus();
	}

	function onInputKeydown(e: KeyboardEvent) {
		if (e.key !== 'Escape') return;
		if (term) clear();
		else inputEl?.blur();
	}

	function playTrack(t: TrackView) {
		playerStore.playQueue(
			withPlayedFrom(buildDiscoveryQueueFromLocal([t]), { kind: 'search' }),
			0,
			false
		);
		focused = false;
	}

	// close the panel on pointer/focus outside the search root
	$effect(() => {
		if (!focused) return;
		const onAway = (e: Event) => {
			if (rootEl && !rootEl.contains(e.target as Node)) focused = false;
		};
		window.addEventListener('pointerdown', onAway, true);
		window.addEventListener('focusin', onAway, true);
		return () => {
			window.removeEventListener('pointerdown', onAway, true);
			window.removeEventListener('focusin', onAway, true);
		};
	});
</script>

<div class="relative z-30" bind:this={rootEl}>
	<div class="lib-search">
		<div class="relative flex items-center gap-3 px-3 py-2.5 sm:gap-5 sm:px-6 sm:py-3.5">
			<label
				for="library-search-input"
				class="flex min-w-0 flex-1 cursor-text items-center gap-4 sm:gap-6"
			>
				<span class="lib-search__well">
					<Search class="size-6 sm:size-7" />
				</span>
				<span class="min-w-0 flex-1">
					<span class="lib-search__line relative flex items-center">
						<Input
							id="library-search-input"
							label="Search your library"
							placeholder="Search artists, albums, or tracks"
							borderless
							bind:ref={inputEl}
							bind:value={term}
							onfocus={() => (focused = true)}
							onkeydown={onInputKeydown}
							autocomplete="off"
							spellcheck="false"
							class="w-full text-lg font-semibold text-base-content sm:text-xl"
						/>
					</span>
				</span>
			</label>
			{#if term}
				<IconButton label="Clear search" icon={X} class="shrink-0" onclick={clear} />
			{/if}
		</div>
	</div>

	{#if open}
		<div
			transition:fly={{ y: -6, duration: 140 }}
			class="absolute inset-x-0 top-full z-40 mt-2 overflow-hidden rounded-box border border-edge bg-base-200 shadow-lg"
		>
			{#if showSkeleton}
				<div class="space-y-2 p-3">
					{#each Array(4) as _, i (i)}
						<div class="flex items-center gap-3">
							<div class="skeleton h-10 w-10 shrink-0 rounded-lg"></div>
							<div class="flex-1 space-y-1.5">
								<div class="skeleton h-3 w-1/2 rounded"></div>
								<div class="skeleton h-2.5 w-1/3 rounded"></div>
							</div>
						</div>
					{/each}
				</div>
			{:else if total > 0 && results}
				<div class="max-h-[58vh] overflow-y-auto p-2">
					{#if results.artists.length}
						<div
							class="px-2.5 pt-2 pb-1 font-mono text-[11px] font-semibold tracking-widest text-muted uppercase"
						>
							Artists
						</div>
						{#each results.artists as artist (artist.id)}
							<a
								href={artistHref(artist.artist_mbid ?? artist.id)}
								class="flex min-h-11 items-center gap-3 rounded-field border border-transparent px-2.5 py-2 transition-colors hover:border-action-edge hover:bg-selected"
							>
								<div class="h-10 w-10 shrink-0 overflow-hidden rounded-full">
									<ArtistImage
										mbid={artist.artist_mbid ?? ''}
										localId={artist.id}
										alt={artist.name}
										size="xs"
										className="h-full w-full object-cover"
									/>
								</div>
								<div class="min-w-0 flex-1">
									<div class="truncate text-sm font-semibold">{artist.name}</div>
									<div class="truncate font-mono text-xs text-muted">
										{artist.album_count}
										{artist.album_count === 1 ? 'album' : 'albums'}<span aria-hidden="true">
											&nbsp;·&nbsp;
										</span>{artist.led_track_count}
										{artist.led_track_count === 1 ? 'track' : 'tracks'}
									</div>
								</div>
								<ArrowUpRight class="h-4 w-4 shrink-0 text-muted" aria-hidden="true" />
							</a>
						{/each}
					{/if}

					{#if results.albums.length}
						<div
							class="px-2.5 pt-3 pb-1 font-mono text-[11px] font-semibold tracking-widest text-muted uppercase"
						>
							Albums
						</div>
						{#each results.albums as album (album.id)}
							<a
								href={libraryAlbumHref(album)}
								class="flex min-h-11 items-center gap-3 rounded-field border border-transparent px-2.5 py-2 transition-colors hover:border-action-edge hover:bg-selected"
							>
								<div class="h-10 w-10 shrink-0 overflow-hidden rounded-sm">
									<AlbumImage
										albumId={album.id}
										mbid={album.release_group_mbid ?? ''}
										available={album.cover_available}
										alt={album.title}
										size="xs"
										requestSize={250}
										rounded="none"
										className="h-full w-full object-cover"
									/>
								</div>
								<div class="min-w-0 flex-1">
									<div class="truncate text-sm font-semibold">{album.title}</div>
									<div class="truncate font-mono text-xs text-muted">
										{album.year ?? 'Unknown'}{#if album.artist_name}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>{album.artist_name}{/if}
									</div>
								</div>
								<span class="shrink-0 font-mono text-xs text-muted">
									{trackCountLabel(album.track_count, null, album.mine_track_count)}
								</span>
							</a>
						{/each}
					{/if}

					{#if results.tracks.length}
						<div
							class="px-2.5 pt-3 pb-1 font-mono text-[11px] font-semibold tracking-widest text-muted uppercase"
						>
							Tracks
						</div>
						{#each results.tracks as track (track.id)}
							<button
								onclick={() => playTrack(track)}
								class="group/track flex min-h-11 w-full items-center gap-3 rounded-field border border-transparent px-2.5 py-2 text-left transition-colors hover:border-action-edge hover:bg-selected"
							>
								<div class="relative h-10 w-10 shrink-0 overflow-hidden rounded-sm">
									<AlbumImage
										albumId={track.album_id}
										mbid={track.release_group_mbid ?? ''}
										available={track.cover_available}
										alt={track.album_title}
										size="xs"
										requestSize={250}
										rounded="none"
										className="h-full w-full object-cover"
									/>
									<div
										class="absolute inset-0 flex items-center justify-center bg-base-200/80 opacity-0 transition-opacity group-hover/track:opacity-100"
									>
										<Play class="h-4 w-4 text-base-content" />
									</div>
								</div>
								<div class="min-w-0 flex-1">
									<div class="truncate text-sm font-semibold">{track.title}</div>
									<div class="truncate font-mono text-xs text-muted">
										{track.artist_name}{#if track.album_title}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>{track.album_title}{/if}
									</div>
								</div>
								<Music2 class="h-4 w-4 shrink-0 text-muted" aria-hidden="true" />
							</button>
						{/each}
					{/if}
				</div>
			{:else}
				<div class="px-4 py-6 text-center text-sm text-muted">
					No matches in your library for "<span class="font-medium text-base-content">
						{debounced}
					</span>".
				</div>
			{/if}

			<a
				href={discoverHref}
				class="flex items-center justify-between gap-2 border-t border-line bg-base-100 px-4 py-3 text-sm transition-colors hover:bg-base-300"
			>
				<span class="text-muted">Not in your library?</span>
				<span class="flex items-center gap-1.5 font-semibold text-primary">
					Search everywhere <ArrowUpRight class="h-4 w-4" />
				</span>
			</a>
		</div>
	{/if}
</div>

<style>
	.lib-search {
		position: relative;
		overflow: hidden;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
		transition: border-color 150ms;
	}
	.lib-search:focus-within {
		border-color: var(--dn-focus);
		box-shadow: 0 0 0 1px var(--dn-focus);
	}

	.lib-search__well {
		display: grid;
		flex: none;
		place-items: center;
		width: 3rem;
		height: 3rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background-color: var(--color-base-100);
		color: var(--color-base-content);
	}

	.lib-search__line {
		min-height: 2.25rem;
	}

	@media (max-width: 639px) {
		.lib-search__well {
			width: 2.5rem;
			height: 2.5rem;
		}
		.lib-search__line {
			min-height: 2.25rem;
		}
	}
</style>

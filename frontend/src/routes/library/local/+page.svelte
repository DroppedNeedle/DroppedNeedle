<script lang="ts">
	import { settingsPath } from '$lib/features/settings/state/settingsPages';
	import { onMount, onDestroy, type Component } from 'svelte';
	import { browser } from '$app/environment';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { getLyricsQuery } from '$lib/features/player/queries/lyrics.svelte';
	import type { LyricAgent, LyricLayer, LyricLine } from '$lib/features/player/queries/types';
	import { navidromeFolderScope } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { queueMenuItems } from '$lib/features/player/state/queueMenu';
	import { soundTrackMenuItems } from '$lib/features/sound/state/soundMenu';
	import { toastStore } from '$lib/stores/toast';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { setQueueMutationToastsSuppressed } from '$lib/features/player/state/playerUtils';
	import { deckFocus } from '$lib/features/player/state/deckFocus.svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { artistHref, libraryAlbumHref, localArtistHref } from '$lib/utils/entityRoutes';
	import { withBasePath } from '$lib/utils/basePath';
	import { count, formatBytes } from '$lib/utils/formatting';
	import type { CrateTrack } from '$lib/features/library/queries/types';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { slide } from '$lib/ui/motion';
	import Turntable from '$lib/features/library/components/local/Turntable.svelte';
	import Crate from '$lib/features/library/components/local/Crate.svelte';
	import PlayerDrawer from '$lib/features/player/components/PlayerDrawer.svelte';
	import {
		playerDrawer,
		type PlayerDrawerTab
	} from '$lib/features/player/state/playerDrawer.svelte';
	import SearchCard from '$lib/features/library/components/local/SearchCard.svelte';
	import HorizontalCarousel from '$lib/ui/HorizontalCarousel.svelte';
	import Button from '$lib/ui/Button.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import { menuTrigger, type MenuPoint } from '$lib/ui/menuTrigger';
	import {
		getLocalRecentV3Query,
		getLocalAlbumsV3Query,
		getLocalSuggestionsV3Query,
		getLocalDecadesV3Query,
		getLocalStatsV3Query,
		fetchLocalAlbumTracksV3,
		fetchLocalSuggestionBatchV3,
		type AlbumCardV3
	} from '$lib/features/library/queries/LocalV3Queries.svelte';
	import {
		albumCoverUrl,
		crateCoverUrl,
		matchTrackToQueueItem,
		suggestionToCrateTrack,
		type SpinAlbum
	} from '$lib/features/library/queries/LocalV3Adapters';
	import { ChevronDown, LoaderCircle, Play } from 'lucide-svelte';
	import LocalFilesIcon from '$lib/media/icons/LocalFilesIcon.svelte';

	let reducedMotion = $state(false);
	playerDrawer.roomMounted = true;

	function openDrawer(tab: PlayerDrawerTab) {
		playerDrawer.tab = tab;
		playerDrawer.open = true;
	}
	// biases the crate toward the era of whatever was last dropped on the deck
	let eraDecade = $state<number | undefined>(undefined);

	const CRATE_REFRESH_MS = 35_000;
	let cratePaused = $state(browser ? document.hidden : false);
	let crateDeadline = 0;
	let crateRemainingMs = CRATE_REFRESH_MS;
	let refreshTimer: ReturnType<typeof setTimeout> | null = null;

	function clearCrateTimer() {
		if (refreshTimer) {
			clearTimeout(refreshTimer);
			refreshTimer = null;
		}
	}

	function scheduleCrateRefresh(delayMs: number) {
		clearCrateTimer();
		if (!browser || document.hidden) {
			crateRemainingMs = Math.max(0, delayMs);
			return;
		}
		const waitMs = Math.max(0, delayMs);
		crateDeadline = Date.now() + waitMs;
		crateRemainingMs = waitMs;
		refreshTimer = setTimeout(() => {
			refreshTimer = null;
			if (document.hidden) {
				crateRemainingMs = 0;
				return;
			}
			// Set again first: an answer moves it on, and one that never comes still leaves a next.
			scheduleCrateRefresh(CRATE_REFRESH_MS);
			if (!suggestionsQuery.isFetching) void suggestionsQuery.refetch();
		}, waitMs);
	}

	const integrations = useIntegrationStatus();
	const localEnabled = $derived(integrations.current.localfiles);
	const soundAnalysisEnabled = $derived(integrations.current.sound_analysis);
	const crateSeedTrackId = $derived(
		soundAnalysisEnabled &&
			playerStore.nowPlaying?.sourceType === 'local' &&
			playerStore.nowPlaying.trackSourceId
			? playerStore.nowPlaying.trackSourceId
			: undefined
	);
	const crateTunedTo = $derived(
		crateSeedTrackId ? (playerStore.nowPlaying?.trackName ?? null) : null
	);

	const recentQuery = getLocalRecentV3Query(() => 20);
	const rediscoverQuery = getLocalAlbumsV3Query(() => ({
		limit: 20,
		sort: 'rediscover',
		order: 'asc'
	}));
	const suggestionsQuery = getLocalSuggestionsV3Query(
		() => eraDecade,
		undefined,
		() => crateSeedTrackId
	);
	// When the crate was last answered, with a mix or an error: the countdown runs from there.
	const crateAnsweredAt = $derived(
		Math.max(suggestionsQuery.dataUpdatedAt, suggestionsQuery.errorUpdatedAt)
	);
	const decadesQuery = getLocalDecadesV3Query();
	const statsQuery = getLocalStatsV3Query();

	function parseDecade(raw: string | null): number | null {
		if (!raw) return null;
		const parsed = Number(raw);
		return Number.isInteger(parsed) && parsed >= 1900 && parsed <= 2100 ? parsed : null;
	}

	let openDecade = $derived(parseDecade(page.url.searchParams.get('decade')));

	function toggleDecade(decade: number) {
		const next = openDecade === decade ? null : decade;
		openDecade = next;
		const url = new URL(page.url);
		if (next === null) url.searchParams.delete('decade');
		else url.searchParams.set('decade', String(next));
		if (url.href !== page.url.href) {
			void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
		}
	}

	const shelfQuery = getLocalAlbumsV3Query(
		() => ({ limit: 50, sort: 'name', order: 'asc', decade: openDecade ?? undefined }),
		() => openDecade !== null
	);

	const recentAlbums = $derived(recentQuery.data ?? []);
	const rediscoverAlbums = $derived(rediscoverQuery.data?.items ?? []);
	const decades = $derived(decadesQuery.data?.items ?? []);
	const stats = $derived(statsQuery.data ?? null);
	const plateStats = $derived(
		stats
			? {
					tracks: stats.total_tracks,
					artists: stats.total_artists,
					size: formatBytes(stats.total_size_bytes)
				}
			: null
	);
	const shelfAlbums = $derived(shelfQuery.data?.items ?? []);
	const openShelf = $derived.by(() => {
		const shelf = decades.find((d) => d.decade === openDecade) ?? null;
		if (!shelf) return null;
		return { ...shelf, albums: shelfAlbums };
	});

	const shelvesLoading = $derived(
		recentQuery.isLoading || rediscoverQuery.isLoading || decadesQuery.isLoading
	);
	const shelvesError = $derived(
		recentQuery.isError || rediscoverQuery.isError || decadesQuery.isError
			? (recentQuery.error ?? rediscoverQuery.error ?? decadesQuery.error)
			: null
	);

	const crateTracks = $derived((suggestionsQuery.data?.items ?? []).map(suggestionToCrateTrack));

	const upcomingCount = $derived(playerStore.upcomingQueueLength);

	// Listening Room right-column theater switcher: Crate | Lyrics (lazy-loaded).
	let rightTab = $state<'crate' | 'lyrics'>('crate');
	const RIGHT_TAB_OPTIONS: { value: 'crate' | 'lyrics'; label: string }[] = [
		{ value: 'crate', label: 'Crate' },
		{ value: 'lyrics', label: 'Lyrics' }
	];
	type LyricsViewComponent = Component<{
		lyricsText: string;
		lines?: LyricLine[];
		agents?: LyricAgent[];
		layers?: LyricLayer[];
		isSynced?: boolean;
		isLoading?: boolean;
		hasError?: boolean;
		currentTime?: number;
		isPlaying?: boolean;
		isSeekable?: boolean;
		onseek?: (seconds: number) => void;
		getPlaybackTime?: () => number;
		trackKey?: string | number;
		trackName?: string;
		artistName?: string;
	}>;
	let RoomLyricsView = $state.raw<LyricsViewComponent | null>(null);
	const roomLyricsQuery = getLyricsQuery(
		() => (rightTab === 'lyrics' ? playerStore.nowPlaying : null),
		() => authStore.user?.id,
		() => navidromeFolderScope(authStore.user?.id)
	);
	$effect(() => {
		if (rightTab === 'lyrics' && !RoomLyricsView) {
			void import('$lib/features/player/components/LyricsView.svelte').then((mod) => {
				RoomLyricsView = mod.default;
			});
		}
	});

	// measured because the deck is content-sized, so a fixed rem value can't track it
	let deckHeight = $state(0);

	function crateToQueueItem(t: CrateTrack): QueueItem {
		const coverUrl = crateCoverUrl(t);
		return {
			trackSourceId: t.track_file_id,
			trackName: t.title,
			artistName: t.artist_name,
			artistId: t.artist_id ?? undefined,
			trackNumber: t.track_number ?? 0,
			discNumber: t.disc_number ?? 1,
			albumId: t.album_mbid ?? t.album_id,
			albumName: t.album_name,
			coverUrl,
			sourceType: 'local',
			format: (t.format ?? '').toLowerCase(),
			bitDepth: t.bit_depth ?? null,
			bitRate: t.bit_rate ?? null,
			sampleRate: t.sample_rate ?? null,
			audioChannels: t.channels ?? null,
			duration: t.duration_seconds ?? undefined,
			playedFrom: { kind: 'library' },
			localAlbumId: t.album_id,
			artMissing: !coverUrl
		};
	}

	function rememberEra(t: CrateTrack) {
		if (t.year) eraDecade = Math.floor(t.year / 10) * 10;
	}

	function playCrateTrack(t: CrateTrack) {
		const prevSeed = crateSeedTrackId;
		const prevDecade = eraDecade;
		rememberEra(t);
		playerStore.playQueue([crateToQueueItem(t)], 0, false);
		// Avoid double-fetching by_ear_suggestions when changing the seed track or
		// decade already switches the TanStack Query key and triggers a fetch.
		const seedChanged = soundAnalysisEnabled && prevSeed !== t.track_file_id;
		const decadeChanged = eraDecade !== prevDecade;
		if (!seedChanged && !decadeChanged) {
			void suggestionsQuery.refetch();
		}
	}

	function searchTrackMenu(t: CrateTrack) {
		return [
			...queueMenuItems(() => [crateToQueueItem(t)], { nextFirst: true, library: true }),
			...soundTrackMenuItems(t.track_file_id, integrations.current.sound_analysis, {
				title: t.title,
				artist_name: t.artist_name,
				album_id: t.album_id,
				album_title: t.album_name || null,
				art_missing: !crateCoverUrl(t),
				duration_seconds: t.duration_seconds ?? null
			})
		];
	}

	function queueCrateTrack(t: CrateTrack) {
		playerStore.addMultipleToQueue([crateToQueueItem(t)]);
		void suggestionsQuery.refetch();
	}

	function crateQueueMenu(t: CrateTrack) {
		const take = () => {
			void suggestionsQuery.refetch();
			return [crateToQueueItem(t)];
		};
		return [
			...queueMenuItems(take, { nextFirst: true, library: true }),
			...soundTrackMenuItems(t.track_file_id, integrations.current.sound_analysis, {
				title: t.title,
				artist_name: t.artist_name,
				album_id: t.album_id,
				album_title: t.album_name || null,
				art_missing: !crateCoverUrl(t),
				duration_seconds: t.duration_seconds ?? null
			})
		];
	}

	async function playAlbum(album: SpinAlbum, shuffle = false) {
		try {
			const items = await albumQueueItems(album);
			if (!items.length) return;
			playerStore.playQueue(items, 0, shuffle);
			if (album.year) eraDecade = Math.floor(album.year / 10) * 10;
		} catch (error) {
			toastStore.fromError(error, "Couldn't load that album");
		}
	}

	// plays/queues a single track without reshuffling the crate
	function searchPlayTrack(t: CrateTrack) {
		rememberEra(t);
		playerStore.playQueue([crateToQueueItem(t)], 0, false);
	}
	function searchQueueTrack(t: CrateTrack) {
		playerStore.addMultipleToQueue([crateToQueueItem(t)]);
	}

	async function albumQueueItems(album: SpinAlbum): Promise<QueueItem[]> {
		const match = await fetchLocalAlbumTracksV3(album.id);
		const tracks = [...match.items].sort(
			(a, b) => a.disc_number - b.disc_number || a.track_number - b.track_number
		);
		const cover = albumCoverUrl(album);
		return tracks.map((t) => ({
			...matchTrackToQueueItem(t, cover),
			playedFrom: { kind: 'album', id: album.id }
		}));
	}

	/** An album's songs for the queue, or none once it has said that they couldn't be read. */
	async function albumToQueue(album: SpinAlbum): Promise<QueueItem[]> {
		try {
			return await albumQueueItems(album);
		} catch (error) {
			toastStore.fromError(error, "Couldn't queue that album");
			return [];
		}
	}

	async function queueAlbum(album: SpinAlbum) {
		playerStore.addMultipleToQueue(await albumToQueue(album));
	}

	// one menu for every album tile, opened from a tile
	let albumMenu = $state<(MenuPoint & { album: AlbumCardV3 }) | null>(null);

	function albumMenuItems(album: AlbumCardV3) {
		return [
			{ label: 'Play', icon: Play, onclick: () => void playAlbum(album) },
			...queueMenuItems(() => albumToQueue(album), { nextFirst: true, library: true })
		];
	}

	// A shelf tile drags the same album payload as search, so the deck and
	// Up Next take it. Dragging the tile's link bubbles here too.
	function onAlbumDragStart(e: DragEvent, album: AlbumCardV3) {
		if (!e.dataTransfer) return;
		const spin: SpinAlbum = {
			id: album.id,
			title: album.title,
			artist_name: album.artist_name,
			release_group_mbid: album.release_group_mbid,
			year: album.year,
			art_missing: album.art_missing
		};
		e.dataTransfer.setData('application/x-crate-album', JSON.stringify(spin));
		e.dataTransfer.effectAllowed = 'copy';
	}

	async function fetchBatch(): Promise<QueueItem[]> {
		try {
			const res = await fetchLocalSuggestionBatchV3();
			return res.items.map((s) => crateToQueueItem(suggestionToCrateTrack(s)));
		} catch {
			return crateTracks.map(crateToQueueItem);
		}
	}

	async function playAll() {
		const items = await fetchBatch();
		if (items.length) playerStore.playQueue(items, 0, false);
	}
	async function shuffleAll() {
		const items = await fetchBatch();
		if (items.length) playerStore.playQueue(items, 0, true);
	}
	function surprise() {
		const pool = crateTracks;
		if (!pool.length) {
			void suggestionsQuery.refetch();
			return;
		}
		const pick = pool[Math.floor(Math.random() * pool.length)];
		playCrateTrack(pick);
	}

	let heroEl: HTMLElement;
	let observer: IntersectionObserver | null = null;

	onMount(() => {
		if (!browser) return;
		// queue mutations happen inline here (drag to Up Next, search, etc.) so the toast is redundant
		setQueueMutationToastsSuppressed(true);
		const mq = window.matchMedia('(prefers-reduced-motion: reduce)');
		reducedMotion = mq.matches;
		const onMq = (e: MediaQueryListEvent) => (reducedMotion = e.matches);
		mq.addEventListener('change', onMq);

		observer = new IntersectionObserver(
			(entries) => {
				const entry = entries.at(-1);
				if (!entry) return;
				deckFocus.set(entry.isIntersecting && entry.intersectionRatio > 0.45);
			},
			{ threshold: [0, 0.45, 0.8] }
		);
		if (heroEl) observer.observe(heroEl);

		// countdown freezes while the tab is hidden so a refresh never fires unseen
		const onVisibility = () => {
			cratePaused = document.hidden;
			if (document.hidden) {
				if (crateDeadline > 0) crateRemainingMs = Math.max(0, crateDeadline - Date.now());
				clearCrateTimer();
			} else {
				scheduleCrateRefresh(crateRemainingMs);
			}
		};
		cratePaused = document.hidden;
		document.addEventListener('visibilitychange', onVisibility);

		return () => {
			mq.removeEventListener('change', onMq);
			document.removeEventListener('visibilitychange', onVisibility);
		};
	});

	// Starts with the page, then over on each answer. It writes no state, so it can't run itself.
	$effect(() => {
		void crateAnsweredAt;
		scheduleCrateRefresh(CRATE_REFRESH_MS);
	});

	onDestroy(() => {
		setQueueMutationToastsSuppressed(false);
		observer?.disconnect();
		clearCrateTimer();
		deckFocus.set(false);
		playerDrawer.roomMounted = false;
		if (!playerDrawer.hosted) playerDrawer.open = false;
	});
</script>

<svelte:head><title>Listening Room - DroppedNeedle</title></svelte:head>

<div class="listening-room px-4 pt-4 pb-16 sm:px-6 sm:pt-6 lg:px-8">
	<div
		class="grid grid-cols-1 gap-5 lg:grid-cols-[minmax(0,1fr)_20rem] 2xl:grid-cols-[minmax(0,1fr)_24rem]"
	>
		<div bind:this={heroEl} bind:clientHeight={deckHeight} class="min-w-0 self-start">
			<Turntable
				stats={plateStats}
				{reducedMotion}
				{soundAnalysisEnabled}
				onDropPlay={playCrateTrack}
				onDropAlbum={(a) => playAlbum(a)}
				onPlayAll={playAll}
				onShuffleAll={shuffleAll}
				onSurprise={surprise}
				onOpenQueue={() => openDrawer('queue')}
				onOpenSound={() => openDrawer('eq')}
			/>
		</div>
		<div
			class="flex flex-col gap-4 lg:h-[var(--deck-h)]"
			style:--deck-h={deckHeight ? `${deckHeight}px` : '44rem'}
		>
			<div class="flex h-[30rem] min-h-0 flex-col gap-2 lg:h-auto lg:flex-[5]">
				<div class="flex items-center justify-between gap-2">
					<SegmentedChoice
						label="Listening Room side panel"
						size="xs"
						options={RIGHT_TAB_OPTIONS}
						bind:value={rightTab}
					/>
				</div>
				{#if rightTab === 'crate'}
					<div class="min-h-0 flex-1">
						<Crate
							tracks={crateTracks}
							isLoading={suggestionsQuery.isLoading || suggestionsQuery.isFetching}
							{reducedMotion}
							countdownPaused={cratePaused}
							refreshNonce={crateAnsweredAt}
							refreshIntervalMs={CRATE_REFRESH_MS}
							{upcomingCount}
							tunedTo={crateTunedTo}
							onRefresh={() => suggestionsQuery.refetch()}
							onPlay={playCrateTrack}
							onQueue={queueCrateTrack}
							queueMenu={crateQueueMenu}
							onQueueAlbum={queueAlbum}
						/>
					</div>
				{:else}
					<section
						class="flex min-h-0 flex-1 flex-col overflow-hidden rounded-box border border-line bg-base-200"
						aria-label="Listening Room lyrics"
						data-testid="listening-room-lyrics"
					>
						{#if !playerStore.nowPlaying}
							<p class="m-auto p-6 text-center text-sm text-muted">
								Play a track on the turntable to follow lyrics here.
							</p>
						{:else if RoomLyricsView}
							<RoomLyricsView
								lyricsText={roomLyricsQuery.data?.text ?? ''}
								lines={roomLyricsQuery.data?.lines ?? []}
								agents={roomLyricsQuery.data?.agents ?? []}
								layers={roomLyricsQuery.data?.layers ?? []}
								isSynced={roomLyricsQuery.data?.is_synced ?? false}
								isLoading={roomLyricsQuery.isLoading}
								hasError={roomLyricsQuery.isError}
								currentTime={playerStore.progress}
								isPlaying={playerStore.isPlaying}
								isSeekable={playerStore.isSeekable && !playerStore.shared?.locked}
								onseek={(seconds) => playerStore.seekTo(seconds)}
								getPlaybackTime={() => playerStore.currentPosition()}
								trackKey={playerStore.playId}
								trackName={playerStore.nowPlaying.trackName ?? ''}
								artistName={playerStore.nowPlaying.artistName ?? ''}
							/>
						{:else}
							<div class="flex flex-1 items-center justify-center p-6">
								<LoaderCircle
									class="motion-keep size-5 animate-spin text-primary"
									aria-hidden="true"
								/>
							</div>
						{/if}
					</section>
				{/if}
			</div>
			<div class="h-[22rem] min-h-0 lg:h-auto lg:flex-[4]">
				<SearchCard
					{reducedMotion}
					onPlayTrack={searchPlayTrack}
					onQueueTrack={searchQueueTrack}
					onPlayAlbum={(a) => playAlbum(a)}
					onQueueAlbum={queueAlbum}
					trackMenu={searchTrackMenu}
				/>
			</div>
		</div>
	</div>

	<div class="mt-12 space-y-12">
		{#snippet shelf(title: string, albums: AlbumCardV3[])}
			{#if albums.length}
				<section>
					<SectionHead {title} />
					<HorizontalCarousel>
						{#each albums as album, i (`${album.id}:${i}`)}
							{@render albumTile(album)}
						{/each}
					</HorizontalCarousel>
				</section>
			{/if}
		{/snippet}

		{#snippet albumTile(album: AlbumCardV3)}
			{@const artistUrl = album.artist_mbid
				? artistHref(album.artist_mbid)
				: album.artist_id
					? localArtistHref(album.artist_id)
					: undefined}
			<div
				class="w-36 shrink-0 sm:w-40 lg:w-44"
				draggable="true"
				role="group"
				aria-label="{album.title} by {album.artist_name}"
				ondragstart={(e) => onAlbumDragStart(e, album)}
				use:menuTrigger={{
					open: (at) => (albumMenu = { ...at, album }),
					close: () => (albumMenu = null)
				}}
			>
				<MediaTile title={album.title} href={libraryAlbumHref(album)} class="w-full">
					{#snippet art()}
						<AlbumImage
							customUrl={albumCoverUrl(album)}
							alt={album.title}
							size="full"
							requestSize={250}
							rounded="md"
							className="h-full w-full object-cover"
						/>
					{/snippet}
					{#snippet overlay()}
						<IconButton
							variant="primary"
							size="sm"
							icon={Play}
							label="Play {album.title}"
							class="tile-play absolute right-2 bottom-2 shadow-lg"
							onclick={() => playAlbum(album)}
						/>
					{/snippet}
				</MediaTile>
				{#if artistUrl}
					<a href={artistUrl} class="tile-artist">
						{album.artist_name}
					</a>
				{:else}
					<p class="tile-artist">{album.artist_name}</p>
				{/if}
			</div>
		{/snippet}

		{@render shelf('Recently Added', recentAlbums)}
		{@render shelf('Rediscover', rediscoverAlbums)}

		{#if decades.length}
			<section>
				<SectionHead title="By Decade" />
				<div class="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-4 2xl:grid-cols-6">
					{#each decades as shelfData (shelfData.decade)}
						{@const active = openDecade === shelfData.decade}
						<button
							type="button"
							class="decade-card"
							class:is-open={active}
							onclick={() => toggleDecade(shelfData.decade)}
							aria-expanded={active}
							title="Browse {shelfData.label}"
						>
							<span class="decade-card__label">{shelfData.label}</span>
							<span class="decade-card__count">
								{count(shelfData.album_count, 'album', 'albums')}
							</span>
							<ChevronDown class="decade-card__chevron" aria-hidden="true" />
							{#if shelfData.cover_album_id}
								<span class="decade-card__sleeve" aria-hidden="true">
									<AlbumImage
										albumId={shelfData.cover_album_id}
										alt=""
										size="full"
										requestSize={250}
										rounded="none"
										showPlaceholder={false}
										className="h-full w-full object-cover"
									/>
								</span>
							{/if}
						</button>
					{/each}
				</div>

				{#if openShelf}
					<div class="decade-shelf" transition:slide={{ duration: reducedMotion ? 0 : 280 }}>
						<SectionHead title={openShelf.label} as="h3">
							{#snippet chips()}
								<span class="decade-card__count">
									{count(openShelf.album_count, 'album', 'albums')}
								</span>
							{/snippet}
						</SectionHead>
						{#if shelfQuery.isLoading}
							<div class="flex gap-4 overflow-hidden">
								{#each Array(6) as _, i (`shelf-skeleton-${i}`)}
									<div class="w-36 shrink-0 sm:w-40 lg:w-44">
										<div class="skeleton aspect-square w-full rounded-md"></div>
										<div class="skeleton mt-2.5 h-3.5 w-3/4"></div>
										<div class="skeleton mt-1.5 h-3 w-1/2"></div>
									</div>
								{/each}
							</div>
						{:else}
							<HorizontalCarousel>
								{#each openShelf.albums as album, i (`${album.id}:${i}`)}
									{@render albumTile(album)}
								{/each}
							</HorizontalCarousel>
						{/if}
					</div>
				{/if}
			</section>
		{/if}

		{#if !recentAlbums.length && !rediscoverAlbums.length && !decades.length && !shelvesLoading}
			{#if shelvesError}
				<ServiceErrorState
					error={shelvesError}
					what="your local library"
					onretry={() => {
						void recentQuery.refetch();
						void rediscoverQuery.refetch();
						void decadesQuery.refetch();
					}}
				/>
			{:else if authStore.isAdmin}
				<EmptyState
					icon={LocalFilesIcon}
					title="No local music yet"
					description="Add a music folder in Settings, then run a scan."
					ctaLabel="Open Library settings"
					ctaHref={settingsPath('library-folders')}
				/>
			{:else}
				<EmptyState
					icon={LocalFilesIcon}
					title="Your library is empty"
					description={localEnabled
						? 'Search for music or add albums already on the server.'
						: 'Search for music and add it to your library.'}
				>
					{#snippet actions()}
						<Button variant="primary" size="sm" href={withBasePath('/search')}>Search</Button>
						{#if localEnabled}
							<Button
								variant="outline"
								size="sm"
								href={withBasePath('/library/albums?show=server')}
							>
								On the server
							</Button>
						{/if}
					{/snippet}
				</EmptyState>
			{/if}
		{/if}
	</div>
</div>

{#if albumMenu}
	<ContextMenu
		trigger="point"
		at={albumMenu}
		label="{albumMenu.album.title} by {albumMenu.album.artist_name}"
		items={albumMenuItems(albumMenu.album)}
		onclose={() => (albumMenu = null)}
	/>
{/if}

{#if !playerDrawer.hosted}
	<PlayerDrawer
		bind:open={playerDrawer.open}
		bind:tab={playerDrawer.tab}
		onclose={() => (playerDrawer.open = false)}
	/>
{/if}

<style>
	.tile-artist {
		display: block;
		margin-top: -0.125rem;
		padding-inline: 0.25rem;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		line-height: 1.35;
		color: var(--color-muted);
	}
	a.tile-artist {
		border-radius: 0.25rem;
		transition: color 150ms;
	}
	a.tile-artist:hover {
		color: var(--dn-title);
		text-decoration: underline;
	}

	/* on a mouse the play button shows on hover and focus; on touch it stays */
	@media (hover: hover) {
		.listening-room :global(.tile-play) {
			opacity: 0;
			transition: opacity 150ms;
		}
		.listening-room :global(.dn-tile:hover .tile-play),
		.listening-room :global(.tile-play:focus-visible) {
			opacity: 1;
		}
	}

	/* a decade is a crate divider: the years big, the count in mono, one sleeve standing up */
	.decade-card {
		position: relative;
		display: flex;
		min-height: 8.5rem;
		flex-direction: column;
		align-items: flex-start;
		justify-content: flex-end;
		overflow: hidden;
		padding: 1rem;
		border: 1px solid var(--dn-line);
		border-radius: 0.875rem;
		background-color: var(--color-base-200);
		text-align: left;
		transition:
			border-color 150ms,
			background-color 150ms,
			translate 200ms var(--ease-spring);
	}
	.decade-card:hover {
		border-color: var(--dn-edge);
		translate: 0 -1px;
	}
	.decade-card:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	.decade-card.is-open {
		border-color: var(--color-primary);
		background-color: var(--dn-selected);
	}
	.decade-card__label {
		position: relative;
		z-index: 1;
		font-family: var(--font-display);
		font-size: 2.25rem;
		line-height: 1;
		letter-spacing: 0.01em;
		text-transform: uppercase;
		font-synthesis: none;
		color: var(--dn-title);
	}
	.decade-card__count {
		position: relative;
		z-index: 1;
		margin-top: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--color-muted);
	}
	.decade-card :global(.decade-card__chevron) {
		position: absolute;
		top: 0.875rem;
		left: 1rem;
		width: 1.125rem;
		height: 1.125rem;
		color: var(--color-muted);
		transition: rotate 250ms var(--ease-spring);
	}
	.decade-card.is-open :global(.decade-card__chevron) {
		rotate: 180deg;
		color: var(--color-primary);
	}
	.decade-card__sleeve {
		position: absolute;
		top: 0.875rem;
		right: 0.875rem;
		width: 4.25rem;
		height: 4.25rem;
		overflow: hidden;
		border-radius: 0.25rem;
		rotate: 5deg;
		box-shadow:
			0 0 0 1px color-mix(in oklab, var(--color-base-content) 14%, transparent),
			0 10px 18px -10px rgb(0 0 0 / 0.7);
		transition: rotate 200ms var(--ease-spring);
	}
	@media (max-width: 639px) {
		.decade-card {
			min-height: 7.5rem;
			padding: 0.875rem;
		}
		.decade-card__label {
			font-size: 1.875rem;
		}
		.decade-card__sleeve {
			width: 3.25rem;
			height: 3.25rem;
			top: 0.75rem;
			right: 0.75rem;
		}
	}
	.decade-card:hover .decade-card__sleeve {
		rotate: 1deg;
	}

	.decade-shelf {
		margin-top: 1rem;
		padding: 1.25rem 1.25rem 0.5rem;
		border: 1px solid var(--dn-line);
		border-radius: 1rem;
		background-color: var(--color-base-200);
	}
</style>

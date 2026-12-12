<!--
	The player bar: a bordered panel along the bottom of every signed-in page
	while a track is loaded. Left, what is playing, with its heart and stars;
	middle, skip by rating, the transport (shuffle, previous, play, next,
	repeat) and the seek bar; right (medium width and up), the buttons that
	open the drawer on its Queue, Lyrics and Sound tabs, the volume and
	where the track comes from. "Close player" is a tab on the bar's top
	edge. Phones get the cover, the names, the heart and previous, play
	and next, and a queue tab beside "Close player" that opens the drawer
	(its own tabs hold the lyrics and the sound settings). While a station plays (not on a phone), the track's
	reason, the "Found by sound" mark on a track found by sound, More like
	this and Not this for a library track, and Keep for one the library lacks,
	which asks for its album at once.
-->
<script lang="ts">
	import { formatDurationSec, isValidMbid } from '$lib/utils/formatting';
	import { part } from '$lib/ui/parts';
	import { formatLabel } from '$lib/features/player/state/failureNotes';
	import { playerStore, REPEAT_LABELS } from '$lib/features/player/state/player.svelte';
	import { deckFocus } from '$lib/features/player/state/deckFocus.svelte';
	import { eqStore } from '$lib/features/player/state/eq.svelte';
	import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
	import {
		playerDrawer,
		type PlayerDrawerTab
	} from '$lib/features/player/state/playerDrawer.svelte';
	import YouTubePlayer from '$lib/features/player/components/YouTubePlayer.svelte';
	import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
	import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
	import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
	import YouTubeIcon from '$lib/media/icons/YouTubeIcon.svelte';
	import PlayerDrawer from '$lib/features/player/components/PlayerDrawer.svelte';
	import AudioQualityBadge from '$lib/features/player/components/AudioQualityBadge.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import PlayerTrackMarks from '$lib/features/player/components/PlayerTrackMarks.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import {
		isStationItem,
		playingStation,
		steerRadio
	} from '$lib/features/player/playback/launchRadio';
	import {
		createRequestAlbumMutation,
		createRequestTrackMutation
	} from '$lib/features/downloads/queries/DownloadMutations.svelte';
	import { libraryStore } from '$lib/stores/library';
	import { skipByRating } from '$lib/features/player/state/skipByRating.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { servicePath } from '$lib/shell/navItems';
	import { useServiceEntries } from '$lib/shell/serviceEntries.svelte';
	import { playedAlbumHref, playedArtistHref } from '$lib/utils/entityRoutes';
	import { getLyricsQuery } from '$lib/features/player/queries/lyrics.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { navidromeFolderScope } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import {
		X,
		Music,
		Shuffle,
		Repeat,
		Repeat1,
		SkipBack,
		CircleAlert,
		Pause,
		Play,
		LoaderCircle,
		SkipForward,
		ExternalLink,
		Check,
		CircleX,
		ListMusic,
		SlidersHorizontal,
		FileText,
		ListFilter,
		Star,
		Plus,
		Ban,
		Download
	} from 'lucide-svelte';

	// the cover and the title open the Listening Room while it has a navigation entry
	const services = useServiceEntries();
	const roomHref = $derived(
		services.hasEntry('localfiles') ? withBasePath(servicePath('localfiles')) : null
	);

	const floor = $derived(skipByRating.floor);
	const floorLabel = $derived(
		floor.minStars > 0 ? `Skip by rating: ${floor.minStars} stars and up` : 'Skip by rating'
	);
	const floorStopped = $derived(
		playerStore.floorStopped && !playerStore.hasNext && floor.minStars > 0
	);

	const lyricsQuery = getLyricsQuery(
		() => playerStore.nowPlaying,
		() => authStore.user?.id,
		() => navidromeFolderScope(authStore.user?.id)
	);

	const supportsLyrics = $derived(lyricsQuery.isSuccess && lyricsQuery.data !== null);
	const barShowing = $derived(
		playerStore.isPlayerVisible && !!playerStore.nowPlaying && !deckFocus.inView
	);
	const shownTab = $derived<PlayerDrawerTab>(
		playerDrawer.tab === 'lyrics' && !supportsLyrics ? 'queue' : playerDrawer.tab
	);

	// The drawer hangs off the bar, so it goes when the bar does.
	$effect(() => {
		if (!barShowing) playerDrawer.open = false;
	});

	function isOpenOn(tab: PlayerDrawerTab): boolean {
		return playerDrawer.open && shownTab === tab;
	}

	// A bar button opens the drawer on its tab, or shuts it when that tab is already showing.
	function toggleTab(tab: PlayerDrawerTab): void {
		if (isOpenOn(tab)) {
			playerDrawer.open = false;
			return;
		}
		playerDrawer.tab = tab;
		playerDrawer.open = true;
	}

	function formatTime(seconds: number): string {
		return formatDurationSec(seconds, '0:00');
	}

	// A drag moves only the thumb; the seek happens once, on release, so a
	// conversion starts one new pipe per drag rather than one per step. The
	// drag value stays until `change` reads it: pointerup comes first, and
	// clearing it there put the old position back, so nothing seeked.
	let scrub = $state<number | null>(null);

	function handleScrub(e: Event): void {
		scrub = Number((e.target as HTMLInputElement).value);
	}

	function handleSeek(e: Event): void {
		scrub = null;
		playerStore.seekTo(Number((e.target as HTMLInputElement).value));
	}

	function handleVolume(e: Event): void {
		playerStore.setVolume(Number((e.target as HTMLInputElement).value));
	}

	const albumLink = $derived(
		playedAlbumHref(playerStore.nowPlaying?.albumId, playerStore.nowPlaying?.sourceType === 'local')
	);
	const artistLink = $derived(playedArtistHref(playerStore.nowPlaying?.artistId));

	function openInYouTube(): void {
		const trackSourceId = playerStore.nowPlaying?.trackSourceId;
		if (trackSourceId) {
			window.open(`https://www.youtube.com/watch?v=${trackSourceId}`, '_blank');
		}
	}

	const isYouTube = $derived(playerStore.nowPlaying?.sourceType === 'youtube');
	const isError = $derived(playerStore.playbackState === 'error');
	// A queue that is not the person's own: its line and its number, and no Shuffle, Repeat
	// or Skip by rating. Where it plays elsewhere, Play alone is left, which brings it here.
	const shared = $derived(playerStore.shared);
	const locked = $derived(shared?.locked ?? null);
	const queueCount = $derived(shared ? shared.count : playerStore.upcomingQueueLength);
	// Play tries a shared queue's song again. A queue of one's own that stopped is closed.
	const closes = $derived(isError && !shared);
	const serverNote = $derived(playerStore.serverNote);
	// A phone has room for the title and a note. A shared queue's own line is one too many.
	const noteAlone = $derived(!!serverNote || (isError && !!shared));
	const unplayableReason = $derived(
		isError && playerStore.currentQueueItem
			? playerStore.unplayableReasonFor(playerStore.currentQueueItem)
			: null
	);
	const unplayableNote = $derived.by(() => {
		const format = formatLabel(playerStore.currentQueueItem?.format);
		switch (unplayableReason) {
			case 'converting_off':
				return `This browser can't play ${format}, and transcoding is off.`;
			case 'cannot_convert':
				return `This browser can't play ${format}, and this server can't convert it.`;
			case 'conversion_failed':
				return "This track couldn't be converted for this browser.";
			default:
				return "This track isn't available right now.";
		}
	});
	// What fits beside the cover on a phone; the full note is its accessible text.
	const unplayableShort = $derived.by(() => {
		if (!unplayableReason) return null;
		if (unplayableReason === 'conversion_failed') return "Couldn't convert it";
		return `Can't play ${formatLabel(playerStore.currentQueueItem?.format)} here`;
	});
	const shownProgress = $derived(scrub ?? playerStore.progress);
	const progressPct = $derived(
		playerStore.duration > 0 ? Math.min(100, (shownProgress / playerStore.duration) * 100) : 0
	);

	// ---------- a station ----------

	// What the bar shows of a station is about the station's own track
	// playing now, never one queued beside it.
	const onStation = $derived(playingStation() !== null);
	const stationItem = $derived.by(() => {
		const item = onStation ? playerStore.currentQueueItem : null;
		return item && isStationItem(item) ? item : null;
	});
	const reason = $derived(stationItem?.reason ?? null);
	const bySound = $derived(!!reason?.seed_track_id);
	const steerable = $derived(stationItem?.sourceType === 'local' && !!stationItem.trackSourceId);
	// Keep asks for the album of a track the library lacks, or for the song
	// itself when only its recording is known; with neither there is no Keep.
	const keepWhat = $derived.by((): { album?: string; recording?: string } | null => {
		if (!stationItem || stationItem.sourceType === 'local') return null;
		if (isValidMbid(stationItem.albumId)) return { album: stationItem.albumId };
		const recording = stationItem.recordingIds?.youtube;
		return recording && isValidMbid(recording) ? { recording } : null;
	});
	const albumRequest = createRequestAlbumMutation();
	const songRequest = createRequestTrackMutation();
	let asked = $state<string[]>([]);
	const keptId = $derived(keepWhat ? (keepWhat.album ?? keepWhat.recording) : null);
	const kept = $derived(
		!!keptId && (asked.includes(keptId) || libraryStore.isRequested(keepWhat?.album))
	);

	function keep(): void {
		const item = stationItem;
		const what = keepWhat;
		const id = keptId;
		if (!item || !what || !id || kept) return;
		// Marked at once; a refused request takes the mark back.
		asked = [...asked, id];
		const undo = () => (asked = asked.filter((one) => one !== id));
		if (what.album) {
			albumRequest
				.mutateAsync({
					release_group_mbid: what.album,
					artist_name: item.artistName || undefined,
					album_title: item.albumName,
					artist_mbid: item.artistId,
					made_from: 'radio'
				})
				.then((answer) => {
					if (!answer.success) undo();
				})
				.catch(undo);
		} else if (what.recording) {
			songRequest
				.mutateAsync({
					recording_mbid: what.recording,
					artist_name: item.artistName,
					track_title: item.trackName,
					album_title: item.albumName || null,
					artist_mbid: item.artistId ?? null
				})
				.catch(undo);
		}
	}

	const playPauseIcon = $derived(
		closes
			? CircleAlert
			: playerStore.isBuffering
				? LoaderCircle
				: playerStore.isPlaying
					? Pause
					: Play
	);
</script>

{#snippet albumName()}
	{#if albumLink}
		<a href={albumLink} class="dn-player__link">{playerStore.nowPlaying?.albumName}</a>
	{:else}
		{playerStore.nowPlaying?.albumName}
	{/if}
{/snippet}

<!-- A star the size of the text around it, for the floor's 4★+. -->
{#snippet floorStar()}<Star
		class="mx-px inline size-[1em] -translate-y-px fill-current align-middle"
		aria-hidden="true"
	/>{/snippet}

{#snippet floorTag()}{floor.minStars}{@render floorStar()}+{/snippet}

{#snippet artistName()}
	{#if artistLink}
		<a href={artistLink} class="dn-player__link">{playerStore.nowPlaying?.artistName}</a>
	{:else}
		{playerStore.nowPlaying?.artistName}
	{/if}
{/snippet}

{#if barShowing && playerStore.nowPlaying}
	{@const np = playerStore.nowPlaying}
	<div class="droppedneedle-player-bar dn-player" data-part={part('player-bar')}>
		<div class="dn-player__tabs">
			<!-- Phones have no room in the bar for the tools, so one tab opens the drawer,
			     whose own tabs hold the queue, the lyrics and the sound settings. -->
			<Button
				variant={isOpenOn('queue') ? 'primary' : 'neutral'}
				size="xs"
				icon={ListMusic}
				aria-label="Toggle queue"
				aria-pressed={isOpenOn('queue')}
				class="dn-player__tab md:hidden"
				onclick={() => toggleTab('queue')}
			>
				{#if shared?.count && !isOpenOn('queue')}
					<span class="font-mono text-[0.6875rem] font-bold">{shared.count}</span>
				{/if}
			</Button>
			<Button
				variant="neutral"
				size="xs"
				icon={X}
				aria-label="Close player"
				class="dn-player__tab"
				onclick={() => playerStore.stop()}
			>
				<span class="hidden md:inline">Close player</span>
			</Button>
		</div>

		<span class="dn-player__phone-progress" style:--progress="{progressPct}%" aria-hidden="true"
		></span>

		<div class="dn-player__grid">
			<div class="dn-player__now" data-part={part('player-bar-now')}>
				{#snippet cover()}
					<AlbumImage
						mbid={!np.coverUrl && np.sourceType !== 'local' && isValidMbid(np.albumId)
							? np.albumId
							: ''}
						customUrl={np.coverUrl ?? null}
						alt={np.albumName}
						size="full"
						requestSize={250}
						lazy={false}
						rounded="sm"
						className="dn-player__cover"
					/>
				{/snippet}
				{#if roomHref}
					<a href={roomHref} class="dn-player__cover-link" aria-label="Open the Listening Room">
						{@render cover()}
					</a>
				{:else}
					{@render cover()}
				{/if}
				<div class="min-w-0">
					<p class="truncate text-[0.9375rem] leading-tight font-bold md:text-base">
						{#if np.trackName && roomHref}
							<a
								href={roomHref}
								class="dn-player__link dn-player__title-link inline-block max-w-full truncate align-top"
								title="Open the Listening Room"
							>
								{np.trackName}
							</a>
						{:else if np.trackName}{np.trackName}{:else}{@render albumName()}{/if}
					</p>
					<!-- The note takes this line's place on a phone. -->
					<p
						class={[
							'truncate text-xs text-muted md:text-[0.8125rem]',
							noteAlone && 'max-sm:hidden'
						]}
					>
						{#if np.trackName}{@render albumName()}<span class="px-1" aria-hidden="true">
								·
							</span>{/if}{@render artistName()}
					</p>
					{#if floorStopped}
						<p class="dn-player__mono mt-0.5" role="status">
							<span aria-hidden="true">No more {floor.minStars}{@render floorStar()}+ tracks.</span>
							<span class="sr-only">No more tracks rated {floor.minStars} stars and up.</span>
						</p>
					{:else if shared}
						<p class={['dn-player__mono mt-0.5 truncate', noteAlone && 'max-sm:hidden']}>
							{shared.line}{#if !locked}<span class="hidden sm:inline">
									&nbsp;· {playerStore.currentTrackNumber} of {playerStore.queue.length}
								</span>{/if}
						</p>
					{:else if playerStore.hasQueue}
						<p class="dn-player__mono mt-0.5 hidden sm:block">
							Track {playerStore.currentTrackNumber} of {playerStore.queue.length}
						</p>
					{/if}
					{#if stationItem && (bySound || reason || steerable || keepWhat)}
						<div class="dn-player__station">
							{#if bySound || reason}
								<p class="dn-player__station-why">
									{#if bySound}
										<Tape look="embossed" size="sm">Found by sound</Tape>
									{/if}
									{#if reason}
										<span class="truncate" title={reason.line}>{reason.line}</span>
									{/if}
								</p>
							{/if}
							{#if steerable}
								<Button
									variant="neutral"
									size="xs"
									icon={Plus}
									class="dn-player__tab"
									onclick={() => stationItem && void steerRadio('more_like', stationItem)}
								>
									More like this
								</Button>
								<Button
									variant="neutral"
									size="xs"
									icon={Ban}
									class="dn-player__tab"
									onclick={() => stationItem && void steerRadio('not_this', stationItem)}
								>
									Not this
								</Button>
							{:else if keepWhat}
								<Button
									variant="primary"
									size="xs"
									icon={kept ? Check : Download}
									disabled={kept}
									class="dn-player__tab"
									onclick={keep}
								>
									{kept ? 'Requested' : 'Keep'}
								</Button>
							{/if}
						</div>
					{/if}
					{#if isError}
						<p class="line-clamp-2 text-xs font-semibold text-error" title={unplayableNote}>
							{#if unplayableShort}
								<span class="sm:hidden" aria-hidden="true">{unplayableShort}</span>
								<span class="sr-only sm:not-sr-only">{unplayableNote}</span>
							{:else}
								{unplayableNote}
							{/if}
							{#if unplayableReason === 'converting_off' && authStore.isAdmin}
								<a href={withBasePath('/settings?tab=connect-apps')} class="dn-player__link">
									Turn on
								</a>
							{/if}
						</p>
					{:else if serverNote}
						<p class="line-clamp-2 text-xs font-semibold text-muted" role="status">
							{serverNote}
						</p>
					{:else}
						<div class="mt-1 hidden items-center gap-1.5 sm:flex">
							<PlayerTrackMarks class="-ml-1.5" />
							{#if np.format}
								<AudioQualityBadge
									codec={np.format}
									bitrate={np.bitRate}
									sampleRate={np.sampleRate}
									audioChannels={np.audioChannels}
									converted={playerStore.converting}
									compact
								/>
							{/if}
							{#if scrobbleManager.enabled && scrobbleManager.status !== 'idle'}
								<span class="tooltip tooltip-top" data-tip={scrobbleManager.tooltip}>
									{#if scrobbleManager.status === 'scrobbled'}
										<StatusChip size="xs" tone="success" icon={Check}>
											<span class="sr-only">{scrobbleManager.tooltip}</span>
										</StatusChip>
									{:else if scrobbleManager.status === 'error'}
										<StatusChip size="xs" tone="error" icon={CircleX}>
											<span class="sr-only">{scrobbleManager.tooltip}</span>
										</StatusChip>
									{:else}
										<StatusChip size="xs" icon={Check}>Tracking</StatusChip>
									{/if}
								</span>
							{/if}
						</div>
					{/if}
				</div>
			</div>

			<div class="dn-player__transport" data-part={part('player-bar-controls')}>
				<div class="flex items-center gap-1 sm:gap-2.5">
					{#if playerStore.hasQueue && !shared}
						<Popover
							look="icon"
							side="above"
							align="start"
							icon={ListFilter}
							label={floorLabel}
							title="Skip by rating"
							tag={floor.minStars > 0 ? floorTag : undefined}
							on={floor.minStars > 0}
							class="hidden sm:block"
						>
							{#snippet children(close)}
								<div class="flex flex-wrap items-center gap-x-2 gap-y-1">
									<span class="text-sm font-semibold">Only play</span>
									<RatingStars
										label="Only play"
										groupLabel={floor.minStars > 0
											? `Only play tracks rated ${floor.minStars} stars and up`
											: 'Only play tracks rated: off'}
										min={2}
										value={floor.minStars}
										onchange={(stars) =>
											stars > 0 ? skipByRating.setMinStars(stars) : skipByRating.turnOff()}
									/>
									<span class="text-sm font-semibold">and up</span>
								</div>
								<ToggleRow
									label="Play unrated"
									bind:checked={
										() => floor.playUnrated, (value) => skipByRating.setPlayUnrated(value)
									}
								/>
								<Button
									variant="outline"
									size="sm"
									disabled={floor.minStars === 0}
									onclick={() => {
										skipByRating.turnOff();
										close();
									}}
								>
									Turn off
								</Button>
							{/snippet}
						</Popover>
						<IconButton
							icon={Shuffle}
							label="Toggle shuffle"
							active={playerStore.shuffleEnabled}
							aria-pressed={playerStore.shuffleEnabled}
							class="hidden sm:inline-flex"
							onclick={() => playerStore.toggleShuffle()}
						/>
					{/if}
					<PlayerTrackMarks stars={false} class="sm:hidden" />
					<IconButton
						icon={SkipBack}
						label="Previous"
						class="[&_svg]:fill-current"
						disabled={!playerStore.hasPrevious}
						{locked}
						onclick={() => playerStore.previousTrack()}
					/>
					<!-- Buffering shows a spinning icon rather than `loading`, which would block a pause. -->
					<IconButton
						variant="primary"
						size="lg"
						icon={playPauseIcon}
						label={closes ? 'Close' : playerStore.isPlaying ? 'Pause' : 'Play'}
						locked={shared?.playLocked}
						class={closes
							? ''
							: playerStore.isBuffering
								? 'motion-safe:[&_svg]:animate-spin'
								: '[&_svg]:fill-current'}
						onclick={() => (closes ? playerStore.stop() : playerStore.togglePlay())}
					/>
					<IconButton
						icon={SkipForward}
						label="Next"
						class="[&_svg]:fill-current"
						disabled={!playerStore.hasNext}
						{locked}
						onclick={() => playerStore.nextTrack()}
					/>
					{#if playerStore.hasQueue && !shared}
						<IconButton
							icon={playerStore.repeatMode === 'one' ? Repeat1 : Repeat}
							label={REPEAT_LABELS[playerStore.repeatMode]}
							active={playerStore.repeatMode !== 'off'}
							aria-pressed={playerStore.repeatMode !== 'off'}
							disabled={!playerStore.canRepeat}
							class="hidden sm:inline-flex"
							onclick={() => playerStore.cycleRepeat()}
						/>
					{/if}
				</div>

				<div class="hidden w-full items-center gap-2.5 sm:flex">
					<span class="dn-player__time text-right">{formatTime(shownProgress)}</span>
					<input
						type="range"
						class="dn-range min-w-0 flex-1"
						style:--fill="{progressPct}%"
						min="0"
						max={playerStore.duration || 1}
						step="any"
						value={shownProgress}
						disabled={!playerStore.isSeekable || !!locked}
						title={locked}
						oninput={handleScrub}
						onchange={handleSeek}
						onpointercancel={() => (scrub = null)}
						onblur={() => (scrub = null)}
						aria-label="Seek"
						aria-valuetext="{formatTime(shownProgress)} of {formatTime(playerStore.duration)}"
					/>
					<span class="dn-player__time">{formatTime(playerStore.duration)}</span>
				</div>
				{#if !playerStore.isSeekable}
					<p class="hidden text-[0.6875rem] text-muted sm:block">
						This stream doesn't support seeking.
					</p>
				{/if}
			</div>

			<div class="dn-player__tools">
				<div class="flex items-center gap-2">
					<span class="relative inline-flex">
						<IconButton
							variant={isOpenOn('queue') ? 'primary' : 'neutral'}
							shape="square"
							icon={ListMusic}
							label="Toggle queue"
							aria-pressed={isOpenOn('queue')}
							onclick={() => toggleTab('queue')}
						/>
						{#if queueCount > 0}
							<span
								class="dn-player__count"
								class:dn-player__count--on={isOpenOn('queue')}
								aria-label="{queueCount} {shared ? 'waiting' : 'upcoming'}"
							>
								{queueCount}
							</span>
						{/if}
					</span>
					{#if supportsLyrics}
						<IconButton
							variant={isOpenOn('lyrics') ? 'primary' : 'neutral'}
							shape="square"
							icon={FileText}
							label="Toggle lyrics"
							aria-pressed={isOpenOn('lyrics')}
							onclick={() => toggleTab('lyrics')}
						/>
					{/if}
					<span class="relative inline-flex">
						<IconButton
							variant={isOpenOn('eq') ? 'primary' : 'neutral'}
							shape="square"
							icon={SlidersHorizontal}
							label="Toggle sound"
							aria-pressed={isOpenOn('eq')}
							onclick={() => toggleTab('eq')}
						/>
						{#if eqStore.enabled && !isYouTube && !isOpenOn('eq')}
							<span class="dn-player__dot" aria-hidden="true"></span>
						{/if}
					</span>
				</div>

				<span class="dn-player__rule"></span>

				<div class="flex flex-col gap-1">
					<span class="hidden items-baseline justify-between lg:flex" aria-hidden="true">
						<span class="text-xs font-semibold">Volume</span>
						<span class="dn-player__mono">{playerStore.volume}</span>
					</span>
					<input
						type="range"
						class="dn-range w-20 lg:w-28"
						style:--fill="{playerStore.volume}%"
						min="0"
						max="100"
						value={playerStore.volume}
						oninput={handleVolume}
						aria-label="Volume"
					/>
				</div>

				<span class="dn-player__rule"></span>

				{#if np.sourceType === 'youtube'}
					<span class="dn-player__source text-[var(--color-youtube)]">
						<YouTubeIcon class="size-4" />
						<span class="dn-player__source-name">YouTube</span>
					</span>
					<IconButton
						size="sm"
						icon={ExternalLink}
						label="Open in YouTube"
						onclick={openInYouTube}
					/>
				{:else if np.sourceType === 'jellyfin'}
					<span class="dn-player__source text-jellyfin">
						<JellyfinIcon class="size-4" />
						<span class="dn-player__source-name">Jellyfin</span>
					</span>
				{:else if np.sourceType === 'navidrome'}
					<span class="dn-player__source text-navidrome">
						<NavidromeIcon class="size-4" />
						<span class="dn-player__source-name">Navidrome</span>
					</span>
				{:else if np.sourceType === 'plex'}
					<span class="dn-player__source text-plex">
						<PlexIcon class="size-4" />
						<span class="dn-player__source-name">Plex</span>
					</span>
				{:else if np.sourceType === 'local'}
					<span class="dn-player__source text-localfiles">
						<Music class="size-4" aria-hidden="true" />
						<span class="dn-player__source-name">Local</span>
						{#if playerStore.currentQueueItem?.format}
							<span class="dn-player__source-name" aria-hidden="true">·</span>
							<span class="dn-player__source-name font-mono uppercase">
								{playerStore.currentQueueItem.format}
							</span>
						{/if}
					</span>
				{/if}
			</div>
		</div>
	</div>

	<!-- A video that waits for Play has no player yet, so no empty box shows for it. -->
	{#if isYouTube && playerStore.currentSource}
		<YouTubePlayer />
	{/if}

	<PlayerDrawer
		bind:open={playerDrawer.open}
		bind:tab={playerDrawer.tab}
		onclose={() => (playerDrawer.open = false)}
	/>
{/if}

<style>
	/* Pinned above the phone's bottom bar; a little in from the edges. The
	   bar fills --ms-player-height less its inset, so the page, toasts and
	   the drawer all keep clear of it. */
	.dn-player {
		position: fixed;
		z-index: 56;
		left: 0.5rem;
		right: 0.5rem;
		bottom: calc(var(--ms-bottom-nav-offset) + 0.375rem);
		height: calc(var(--ms-player-height) - 0.75rem);
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background: var(--color-base-200);
		box-shadow: 0 -10px 36px -12px rgb(0 0 0 / 0.55);
	}

	/* tabs on the bar's top edge, clear of the bar's own grid */
	.dn-player__tabs {
		position: absolute;
		right: 1rem;
		bottom: 100%;
		display: flex;
	}
	:is(.dn-player__tabs, .dn-player__station) :global(.dn-player__tab) {
		flex: none;
		border-bottom-width: 0;
		border-bottom-right-radius: 0;
		border-bottom-left-radius: 0;
	}
	:is(.dn-player__tabs, .dn-player__station) :global(.dn-player__tab:is(:hover, :focus-visible)) {
		position: relative;
		z-index: 1;
	}
	:is(.dn-player__tabs, .dn-player__station) > :global(* + *) {
		margin-left: -1px;
	}

	.dn-player__grid {
		display: grid;
		height: 100%;
		grid-template-columns: minmax(0, 1fr) auto;
		align-items: center;
		gap: 0.75rem;
		padding: 0 0.5rem 0 0.5rem;
	}

	.dn-player__now {
		display: flex;
		min-width: 0;
		align-items: center;
		gap: 0.75rem;
	}
	/* rounded like the cover, so the kit's focus ring follows its corners */
	.dn-player__cover-link {
		display: block;
		flex-shrink: 0;
		border-radius: var(--radius-sm);
	}

	.dn-player__now :global(.dn-player__cover) {
		width: 3.25rem;
		height: 3.25rem;
		flex-shrink: 0;
	}

	/* room inside the clipped title row for the title link's focus ring */
	.dn-player__now p:has(> .dn-player__title-link) {
		margin: -0.25rem;
		padding: 0.25rem;
	}

	.dn-player__link:hover {
		text-decoration: underline;
	}

	.dn-player__mono {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	/* a station's line and its steering, perched on the bar's top-left edge
	   mirroring Close player on the top-right so the bar keeps its fixed height */
	.dn-player__station {
		position: absolute;
		bottom: 100%;
		left: 1rem;
		display: none;
		max-width: min(calc(100% - 7rem), 44rem);
	}
	@media (min-width: 640px) {
		.dn-player__station {
			display: flex;
		}
	}
	@media (min-width: 768px) {
		.dn-player__station {
			max-width: min(calc(100% - 11rem), 44rem);
		}
	}
	.dn-player__station-why {
		display: flex;
		align-items: center;
		gap: 0.375rem;
		min-width: 0;
		height: var(--ms-player-tabs-height);
		margin: 0;
		padding: 0 0.5rem;
		border: 1px solid var(--dn-edge);
		border-bottom-width: 0;
		border-radius: var(--radius-field) var(--radius-field) 0 0;
		background: var(--color-base-200);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}
	.dn-player__station-why :global(.dn-tape) {
		flex: none;
	}

	.dn-player__transport {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 0.25rem;
	}

	.dn-player__time {
		width: 2.75rem;
		flex-shrink: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}

	.dn-player__tools {
		display: none;
	}

	.dn-player__rule {
		width: 1px;
		height: 2.5rem;
		background: var(--dn-line);
	}

	.dn-player__count {
		position: absolute;
		top: -0.4375rem;
		right: -0.4375rem;
		display: grid;
		min-width: 1.25rem;
		height: 1.25rem;
		place-items: center;
		padding: 0 0.3125rem;
		border: 1px solid var(--dn-action-edge);
		border-radius: 999px;
		background: var(--dn-action);
		color: var(--dn-action-content);
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		pointer-events: none;
	}
	.dn-player__count--on {
		border-color: var(--dn-title);
		background: var(--color-base-200);
		color: var(--dn-title);
	}

	/* the equalizer is on */
	.dn-player__dot {
		position: absolute;
		top: 0.375rem;
		right: 0.375rem;
		width: 0.4375rem;
		height: 0.4375rem;
		border-radius: 999px;
		background: var(--dn-title);
		pointer-events: none;
	}

	.dn-player__source {
		display: inline-flex;
		height: 2rem;
		align-items: center;
		gap: 0.375rem;
		padding: 0 0.75rem;
		border: 1px solid var(--dn-edge);
		border-radius: 999px;
		font-size: 0.8125rem;
		font-weight: 600;
		white-space: nowrap;
	}

	/* phones show how far along the track is as a line on the bar's top edge */
	.dn-player__phone-progress {
		position: absolute;
		top: -1px;
		left: var(--radius-box);
		right: var(--radius-box);
		height: 2px;
		background: linear-gradient(
			to right,
			var(--dn-title) var(--progress),
			transparent var(--progress)
		);
	}

	/* the seek and volume bars: a thin rail, filled to the value, with the action thumb */
	.dn-range {
		--fill: 0%;
		height: 1.25rem;
		appearance: none;
		background: transparent;
		cursor: pointer;
	}
	.dn-range::-webkit-slider-runnable-track {
		height: 4px;
		border-radius: 2px;
		background: linear-gradient(to right, var(--dn-title) var(--fill), var(--dn-line) var(--fill));
	}
	.dn-range::-moz-range-track {
		height: 4px;
		border-radius: 2px;
		background: var(--dn-line);
	}
	.dn-range::-moz-range-progress {
		height: 4px;
		border-radius: 2px;
		background: var(--dn-title);
	}
	.dn-range::-webkit-slider-thumb {
		width: 14px;
		height: 14px;
		margin-top: -5px;
		appearance: none;
		border: 2px solid var(--dn-action-edge);
		border-radius: 999px;
		background: var(--dn-action);
		box-shadow: 0 0 0 3px var(--color-base-200);
	}
	.dn-range::-moz-range-thumb {
		width: 10px;
		height: 10px;
		border: 2px solid var(--dn-action-edge);
		border-radius: 999px;
		background: var(--dn-action);
		box-shadow: 0 0 0 3px var(--color-base-200);
	}
	.dn-range:disabled {
		cursor: not-allowed;
		opacity: 0.5;
	}
	@media (forced-colors: active) {
		.dn-range {
			forced-color-adjust: none;
		}
		.dn-range::-webkit-slider-runnable-track {
			background: linear-gradient(to right, Highlight var(--fill), CanvasText var(--fill));
		}
		.dn-range::-webkit-slider-thumb {
			border-color: Canvas;
			background: Highlight;
		}
	}
	.dn-player__source-name {
		color: var(--color-base-content);
	}

	@media (min-width: 640px) {
		.dn-player__grid {
			gap: 1.25rem;
			padding: 0 0.75rem;
		}
		.dn-player__transport {
			width: clamp(15rem, 34vw, 30rem);
		}
		.dn-player__phone-progress {
			display: none;
		}
	}

	@media (min-width: 768px) {
		.dn-player {
			left: 0.75rem;
			right: 0.75rem;
			bottom: 0.75rem;
			height: calc(var(--ms-player-height) - 1.5rem);
		}
		.dn-player__grid {
			grid-template-columns: minmax(0, 1fr) auto auto;
			padding: 0 1rem 0 0.4375rem;
		}
		.dn-player__now :global(.dn-player__cover) {
			width: 4.5rem;
			height: 4.5rem;
		}
		.dn-player__transport {
			width: clamp(12rem, 26vw, 30rem);
		}
		.dn-player__tools {
			display: flex;
			align-items: center;
			justify-content: flex-end;
			gap: 0.75rem;
		}
	}

	/* Up to the large width the tools keep to their controls: the source
	   shows its mark alone (its name stays for screen readers), no rules. */
	@media (min-width: 768px) and (max-width: 1023.98px) {
		.dn-player__rule {
			display: none;
		}
		.dn-player__source {
			padding: 0 0.5rem;
		}
		.dn-player__source-name {
			position: absolute;
			width: 1px;
			height: 1px;
			overflow: hidden;
			clip-path: inset(50%);
			white-space: nowrap;
		}
	}

	@media (min-width: 1024px) {
		.dn-player__tools {
			gap: 1rem;
		}
	}

	@media (min-width: 1280px) {
		.dn-player__grid {
			grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
		}
		.dn-player__tools {
			gap: 1.25rem;
		}
	}
</style>

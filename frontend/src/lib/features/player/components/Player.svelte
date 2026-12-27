<!--
	The player bar: a bordered panel along the bottom of every signed-in page
	while a track is loaded. Left, what is playing, with its heart and stars;
	middle, skip by rating, the transport (shuffle, previous, play, next,
	repeat) and the seek bar; right (medium width and up), the buttons that
	open the drawer on its Queue, Lyrics and Sound tabs, the volume and
	where the track comes from. "Close player" is a tab on the bar's top
	edge. Phones get the seek bar along the top, the cover, the names, the
	heart and previous, play and next, and a queue tab beside "Close player"
	that opens the drawer (its own tabs hold the lyrics and the sound
	settings). While a station plays (not on a phone), the track's reason,
	the "Found by sound" mark on a track found by sound, More like
	this and Not this for a library track, and Keep for one the library lacks,
	which asks for its album at once.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { onDestroy } from 'svelte';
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
	import LocalFilesIcon from '$lib/media/icons/LocalFilesIcon.svelte';
	import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
	import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
	import YouTubeIcon from '$lib/media/icons/YouTubeIcon.svelte';
	import PlayerDrawer from '$lib/features/player/components/PlayerDrawer.svelte';
	import AudioQualityBadge from '$lib/features/player/components/AudioQualityBadge.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SeekBar from '$lib/ui/SeekBar.svelte';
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
	import { createKeepActions, keepTargetFor } from '$lib/features/player/state/keepTrack.svelte';
	import { queueDjLabel, queueDjModeChoice } from '$lib/features/player/state/queueDjMode.svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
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
		Download,
		AudioWaveform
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

	// Claim the single PlayerDrawer instance while mounted so the Listening Room
	// shares it instead of mounting a second one.
	playerDrawer.hosted = true;
	onDestroy(() => {
		playerDrawer.hosted = false;
	});

	// The drawer hangs off the bar, so it goes when the bar does - except while
	// the Listening Room is open, which drives the same drawer itself.
	$effect(() => {
		if (!barShowing && !playerDrawer.roomMounted) playerDrawer.open = false;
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

	let seekBar = $state<SeekBar | undefined>(undefined);
	const shownProgress = $derived(seekBar?.position() ?? playerStore.progress);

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
			window.open(
				`https://www.youtube.com/watch?v=${encodeURIComponent(trackSourceId)}`,
				'_blank',
				'noopener,noreferrer'
			);
		}
	}

	const isYouTube = $derived(playerStore.nowPlaying?.sourceType === 'youtube');
	const isPreview = $derived(
		playerStore.nowPlaying?.sourceType === 'preview' || Boolean(playerStore.nowPlaying?.isPreview)
	);
	const integrations = useIntegrationStatus();

	// Wake up a persisted non-Off Queue DJ lazily without pulling it into the Home bundle.
	let djRestoredForUser: string | null = null;
	$effect(() => {
		const userId = authStore.user?.id ?? null;
		if (djRestoredForUser !== userId) {
			djRestoredForUser = null;
		}
		if (
			!userId ||
			djRestoredForUser === userId ||
			!integrations.current.sound_analysis ||
			!playerStore.hasQueue
		) {
			return;
		}
		if (queueDjModeChoice.value === 'off') return;
		djRestoredForUser = userId;
		void import('$lib/features/player/state/queueDj.svelte').then((mod) =>
			mod.queueDj.ensureRunning()
		);
	});
	const isError = $derived(playerStore.playbackState === 'error');
	// A queue that is not the person's own: its line and its number, and no Shuffle, Repeat
	// or Skip by rating. Where it plays elsewhere, Play alone is left, which brings it here.
	const shared = $derived(playerStore.shared);
	const djActive = $derived(
		integrations.current.sound_analysis && queueDjModeChoice.value !== 'off' && !shared
	);
	const djActiveLabel = $derived(queueDjLabel(queueDjModeChoice.value));
	const queueButtonLabel = $derived(
		djActive ? `Toggle queue (Queue DJ: ${djActiveLabel})` : 'Toggle queue'
	);
	const locked = $derived(shared?.locked ?? null);
	const queueCount = $derived(shared ? shared.count : playerStore.upcomingQueueLength);
	// Play tries a shared queue's song again. A queue of one's own that stopped is closed.
	const closes = $derived(isError && !shared);
	const serverNote = $derived(playerStore.serverNote);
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
	// What fits in the seek bar's row on a phone; the full note is its accessible text.
	const unplayableShort = $derived.by(() => {
		if (!unplayableReason) return null;
		if (unplayableReason === 'conversion_failed') return "Couldn't convert it";
		return `Can't play ${formatLabel(playerStore.currentQueueItem?.format)} here`;
	});

	// ---------- a station ----------

	// What the bar shows of a station is about the station's own track
	// playing now, never one queued beside it. Scout DJ picks share the same
	// perched action slot for one-click Keep or Add to my library.
	const onStation = $derived(playingStation() !== null);
	const stationItem = $derived.by(() => {
		const item = onStation ? playerStore.currentQueueItem : null;
		return item && isStationItem(item) ? item : null;
	});
	const scoutItem = $derived.by(() => {
		if (stationItem) return null;
		const item = playerStore.currentQueueItem;
		return item?.djMode === 'scout' ? item : null;
	});
	const actionableItem = $derived(stationItem ?? scoutItem);
	const reason = $derived(stationItem?.reason ?? null);
	const bySound = $derived(!!reason?.seed_track_id);
	const steerable = $derived(stationItem?.sourceType === 'local' && !!stationItem.trackSourceId);
	const keepWhat = $derived(keepTargetFor(actionableItem, Boolean(scoutItem)));
	const keepActions = createKeepActions();
	const kept = $derived(keepActions.isKept(keepWhat));
	let steering = $state<'more_like' | 'not_this' | null>(null);

	async function steer(kind: 'more_like' | 'not_this'): Promise<void> {
		if (!stationItem || steering) return;
		steering = kind;
		try {
			await steerRadio(kind, stationItem);
		} finally {
			steering = null;
		}
	}

	function keep(): void {
		keepActions.trigger(actionableItem, keepWhat);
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
				aria-label={queueButtonLabel}
				aria-pressed={isOpenOn('queue')}
				class="dn-player__tab md:hidden"
				onclick={() => toggleTab('queue')}
			>
				{#if djActive && !isOpenOn('queue')}
					<span class="size-1.5 rounded-full bg-secondary" aria-hidden="true"></span>
				{/if}
				{#if shared?.count && !isOpenOn('queue')}
					<span class="font-mono text-xs font-bold tabular-nums">{shared.count}</span>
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
					<p class="truncate text-xs text-muted md:text-[0.8125rem]">
						{#if np.trackName}{@render albumName()}<span class="px-1" aria-hidden="true">
								·
							</span>{/if}{@render artistName()}
					</p>
					{#if (stationItem && (bySound || reason || steerable || keepWhat)) || (scoutItem && keepWhat)}
						<div class="dn-player__station">
							{#if stationItem && (bySound || reason)}
								<p class="dn-player__station-why">
									{#if bySound}
										<Tape look="embossed" size="sm">Found by sound</Tape>
									{/if}
									{#if reason}
										<span class="truncate" title={reason.line}>{reason.line}</span>
									{/if}
								</p>
							{:else if scoutItem?.djTrace}
								<p class="dn-player__station-why">
									<Tape look="embossed" size="sm">Scout</Tape>
									<span class="truncate" title={scoutItem.djTrace}>{scoutItem.djTrace}</span>
								</p>
							{/if}
							{#if steerable}
								<Button
									variant="neutral"
									size="xs"
									icon={Plus}
									loading={steering === 'more_like'}
									disabled={steering !== null}
									class="dn-player__tab"
									onclick={() => void steer('more_like')}
								>
									More like this
								</Button>
								<Button
									variant="neutral"
									size="xs"
									icon={Ban}
									loading={steering === 'not_this'}
									disabled={steering !== null}
									class="dn-player__tab"
									onclick={() => void steer('not_this')}
								>
									Not this
								</Button>
							{:else if keepWhat}
								<Button
									variant="primary"
									size="xs"
									icon={kept ? Check : keepWhat.addLocalAlbum ? Plus : Download}
									disabled={kept}
									class="dn-player__tab"
									onclick={keep}
								>
									{#if keepWhat.addLocalAlbum}
										{kept
											? authStore.restricted
												? 'Requested'
												: 'Added'
											: authStore.restricted
												? 'Ask to add'
												: 'Add to my library'}
									{:else}
										{kept ? 'Requested' : 'Keep'}
									{/if}
								</Button>
							{/if}
						</div>
					{/if}
					<div class:dn-player__meta--inline={!isError && !serverNote}>
						{#if floorStopped}
							<p
								class="dn-player__mono dn-player__queue truncate"
								role="status"
								title="No more tracks rated {floor.minStars} stars and up."
							>
								<span aria-hidden="true">
									No more {floor.minStars}{@render floorStar()}+ tracks.
								</span>
								<span class="sr-only">No more tracks rated {floor.minStars} stars and up.</span>
							</p>
						{:else if shared}
							<p class="dn-player__mono dn-player__queue truncate">
								{shared.line}{#if !locked}<span class="hidden sm:inline">
										&nbsp;· {playerStore.currentTrackNumber} of {playerStore.queue.length}
									</span>{/if}
							</p>
						{:else if playerStore.hasQueue}
							<p class="dn-player__mono dn-player__queue hidden truncate sm:block">
								Track {playerStore.currentTrackNumber} of {playerStore.queue.length}
							</p>
							{#if isPreview && !isError && !serverNote}
								<StatusChip size="xs" tone="info" class="mt-0.5 sm:hidden">30s Preview</StatusChip>
							{/if}
						{/if}
						{#if isError}
							<p
								class="dn-player__note line-clamp-2 text-xs font-semibold text-error"
								title={unplayableNote}
							>
								{#if unplayableShort}
									<span class="sm:hidden" aria-hidden="true">{unplayableShort}</span>
									<span class="sr-only sm:not-sr-only">{unplayableNote}</span>
								{:else}
									{unplayableNote}
								{/if}
								{#if unplayableReason === 'converting_off' && authStore.isAdmin}
									<a
										href={settingsHref('music-apps')}
										class="dn-player__link max-sm:inline-flex max-sm:items-center max-sm:self-stretch max-sm:underline"
									>
										Turn on<span class="sm:hidden">&nbsp;transcoding</span>
									</a>
								{/if}
							</p>
						{:else if serverNote}
							<p
								class="dn-player__note line-clamp-2 text-xs font-semibold text-muted"
								role="status"
							>
								{serverNote}
							</p>
						{:else}
							<div class="dn-player__marks hidden items-center gap-1.5 sm:flex">
								<PlayerTrackMarks class="-ml-1.5 shrink-0" />
								{#if isPreview}
									<StatusChip size="xs" tone="info">30s Preview</StatusChip>
								{/if}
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
									<span class="inline-flex" title={scrobbleManager.tooltip}>
										{#if scrobbleManager.status === 'scrobbled'}
											<StatusChip size="xs" tone="success" icon={Check}>Scrobbled</StatusChip>
										{:else if scrobbleManager.status === 'error'}
											<StatusChip size="xs" tone="error" icon={CircleX}>Scrobble failed</StatusChip>
										{:else}
											<StatusChip size="xs" icon={Check}>Tracking</StatusChip>
										{/if}
									</span>
								{/if}
							</div>
						{/if}
					</div>
				</div>
			</div>

			<div class="dn-player__transport" data-part={part('player-bar-controls')}>
				<div class="dn-player__buttons flex items-center gap-1">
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

				<div
					class={[
						'dn-player__seek flex items-center gap-2.5 sm:w-full',
						(isError || serverNote) && 'max-sm:hidden'
					]}
				>
					<span class="dn-player__time text-right">{formatTime(shownProgress)}</span>
					<SeekBar
						bind:this={seekBar}
						trackKey={playerStore.playId}
						value={playerStore.progress}
						duration={playerStore.duration}
						disabled={!playerStore.isSeekable || !!locked}
						title={locked}
						class="min-w-0 flex-1"
						onseek={(at) => playerStore.seekTo(at)}
					/>
					<span class="dn-player__time">{formatTime(playerStore.duration)}</span>
				</div>
				{#if !playerStore.isSeekable}
					<p class="hidden text-xs text-muted sm:block">This stream doesn't support seeking.</p>
				{/if}
			</div>

			<div class="dn-player__tools">
				<div class="dn-player__tool-buttons flex items-center gap-2">
					<span class="relative inline-flex">
						<IconButton
							variant={isOpenOn('queue') ? 'primary' : 'neutral'}
							shape="square"
							icon={ListMusic}
							label={queueButtonLabel}
							aria-pressed={isOpenOn('queue')}
							onclick={() => toggleTab('queue')}
						/>
						{#if djActive && !isOpenOn('queue')}
							<span class="dn-player__dot dn-player__dot--dj" aria-hidden="true"></span>
						{/if}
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
						{#if eqStore.enabled && !isYouTube && !isPreview && !isOpenOn('eq')}
							<span class="dn-player__dot" aria-hidden="true"></span>
						{/if}
					</span>
				</div>

				<span class="dn-player__rule"></span>

				<div class="dn-player__tool-meta">
					<div class="flex flex-col gap-1">
						<span class="dn-player__volume-head items-baseline justify-between" aria-hidden="true">
							<span class="text-xs font-semibold">Volume</span>
							<span class="dn-player__mono">{playerStore.volume}</span>
						</span>
						<input
							type="range"
							class="dn-range dn-player__volume-slider"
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
					{:else if np.sourceType === 'preview'}
						<span class="dn-player__source text-info">
							<AudioWaveform class="size-4" aria-hidden="true" />
							<span class="dn-player__source-name">Preview</span>
						</span>
					{:else if np.sourceType === 'local'}
						<span class="dn-player__source text-localfiles">
							<LocalFilesIcon class="size-4" />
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
	</div>
{/if}

<PlayerDrawer
	bind:open={playerDrawer.open}
	bind:tab={playerDrawer.tab}
	onclose={() => (playerDrawer.open = false)}
/>

<!-- Keep the iframe mounted when the Listening Room takes over the controls.
     A video waiting for Play has no source yet. -->
{#if isYouTube && playerStore.currentSource}
	<YouTubePlayer />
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
		border: 1px solid var(--dn-edge);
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
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	.dn-player__queue {
		margin-top: 0.125rem;
	}

	/* From 40rem up, heart (and stars from 80rem), format and "Track N of M" share
	   one third row so the bar breathes vertically at every width. */
	@media (width >= 40rem) {
		.dn-player__meta--inline {
			display: flex;
			align-items: center;
			gap: 0.375rem;
			min-width: 0;
			margin-top: 0.125rem;
			overflow: hidden;
		}
		.dn-player__meta--inline .dn-player__queue {
			margin-top: 0;
			min-width: 0;
		}
		.dn-player__meta--inline .dn-player__marks {
			order: -1;
			flex-shrink: 0;
		}
		.dn-player__meta--inline .dn-player__marks:not(:has(*)) {
			display: none;
		}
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
	@media (width >= 40rem) {
		.dn-player__station {
			display: flex;
		}
	}
	@media (width >= 48rem) {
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

	.dn-player__volume-head {
		display: none;
	}

	.dn-player__volume-slider {
		width: 5rem;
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
		font-size: 0.75rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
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
	/* a Queue DJ personality is active (sits opposite the top-right count pill) */
	.dn-player__dot--dj {
		right: auto;
		left: 0.375rem;
		background: var(--color-secondary);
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

	.dn-player__source-name {
		color: var(--color-base-content);
	}

	@media (width < 40rem) {
		.dn-player__grid {
			padding-top: 1.5rem;
		}
		/* The bar's top row: the seek bar, or a note in its place when nothing plays to seek in. */
		.dn-player__seek,
		.dn-player__note {
			position: absolute;
			inset: 0 0.75rem auto;
			height: 1.75rem;
		}
		.dn-player__note {
			display: flex;
			align-items: center;
			gap: 0.5rem;
			overflow: visible;
			white-space: nowrap;
		}
	}

	@media (width >= 40rem) {
		.dn-player__grid {
			gap: 0.75rem;
			padding: 0 0.75rem;
		}
		.dn-player__transport {
			width: clamp(15rem, 34vw, 30rem);
			min-width: max-content;
		}
	}

	/* On touch, Play (52.8px) + seek (28px) leave ~1.6px over Play with a gap.
	   Pulling 4px of the seek bar's bottom transparent touch padding gives Play
	   4.6px of air without growing the 88px bar or shrinking any touch target. */
	@media (width >= 40rem) and (pointer: coarse) {
		.dn-player__transport {
			gap: 0;
		}
		.dn-player__seek {
			margin-bottom: -0.25rem;
		}
	}

	@media (width >= 48rem) {
		.dn-player {
			left: 0.75rem;
			right: 0.75rem;
			bottom: 0.75rem;
			height: calc(var(--ms-player-height) - 1.5rem);
		}
		.dn-player__grid {
			grid-template-columns: minmax(0, 1fr) auto auto;
			gap: 0.5rem;
			padding: 0 0.5rem;
		}
		.dn-player__transport {
			width: clamp(12rem, 32vw, 30rem);
		}
		.dn-player__tools {
			display: flex;
			align-items: center;
			justify-content: flex-end;
		}
		.dn-player__tool-meta {
			display: contents;
		}
	}

	/* Below 80rem the bar stacks the drawer buttons over volume and source (matching
	   transport's two rows), leaving room for track info and 44px touch targets with
	   no overlap. From 80rem up, one-row tools + stars + Track N of M fit side by side. */
	@media (width >= 48rem) and (width < 80rem) {
		.dn-player__now {
			gap: 0.5rem;
		}
		.dn-player__buttons {
			gap: 0.125rem;
		}
		.dn-player__tools {
			flex-direction: column;
			align-items: flex-end;
			justify-content: center;
			gap: 0.125rem;
		}
		.dn-player__tool-buttons {
			gap: 0.25rem;
		}
		.dn-player__tool-meta {
			display: flex;
			align-items: center;
			gap: 0.375rem;
		}
		.dn-player__count {
			top: 0;
			right: -0.1875rem;
		}
		.dn-player__rule {
			display: none;
		}
		.dn-player__source {
			height: 1.75rem;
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

	/* From 64rem up, center the transport in the bar instead of pushing it right. */
	@media (width >= 64rem) {
		.dn-player__grid {
			grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
		}
	}

	/* Full bar from 80rem up. Tighter gaps, transport and volume at 80rem ramp smoothly
	   to their full sizes at 90rem so 80rem clears touch targets and 90rem+ stay put. */
	@media (width >= 80rem) {
		.dn-player__grid {
			gap: clamp(0.75rem, 5vw - 3.25rem, 1.25rem);
			padding: 0 1rem 0 0.4375rem;
		}
		.dn-player__now :global(.dn-player__cover) {
			width: 4.5rem;
			height: 4.5rem;
		}
		.dn-player__transport {
			width: clamp(19rem, min(26vw, 42vw - 14.375rem), 30rem);
		}
		.dn-player__buttons {
			gap: clamp(0.25rem, 3.75vw - 2.75rem, 0.625rem);
		}
		.dn-player__tools {
			gap: clamp(0.625rem, 6.25vw - 4.375rem, 1.25rem);
		}
		.dn-player__volume-head {
			display: flex;
		}
		.dn-player__volume-slider {
			width: clamp(5.5rem, 15vw - 6.5rem, 7rem);
		}
	}
</style>

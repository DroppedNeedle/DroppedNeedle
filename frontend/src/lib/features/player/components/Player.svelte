<!--
	The player bar: a bordered panel along the bottom of every signed-in page
	while a track is loaded. Below 768px it collapses to a calm 68px mini-bar
	with a 2px progress hairline, track/artist expand trigger, Play/Pause, Next,
	and Expand, lazily opening the full-screen MobileNowPlayingSheet. From
	768px up it shows the full desktop bar with perched Close/station tabs and
	the right-hand PlayerDrawer.
-->
<script lang="ts">
	import { onDestroy, onMount, type Component } from 'svelte';
	import {
		AudioWaveform,
		Check,
		ChevronUp,
		CircleAlert,
		CircleX,
		FileText,
		ListMusic,
		LoaderCircle,
		Pause,
		Play,
		Repeat,
		Repeat1,
		Shuffle,
		SkipBack,
		SkipForward,
		SlidersHorizontal,
		Star,
		X
	} from 'lucide-svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { jamDrawer } from '$lib/features/jam/state/jamDrawer.svelte';
	import { isStationItem, playingStation } from '$lib/features/player/playback/launchRadio';
	import { deckFocus } from '$lib/features/player/state/deckFocus.svelte';
	import { dspActiveHint } from '$lib/features/player/state/dspActiveHint.svelte';
	import { playbackTelemetry } from '$lib/features/player/state/playbackTelemetry.svelte';
	import { playerStore, REPEAT_LABELS } from '$lib/features/player/state/player.svelte';
	import {
		formatPlayerTime,
		unplayableCopy,
		verticalSwipe
	} from '$lib/features/player/state/playerBarHelpers';
	import {
		playerDrawer,
		type MobileSheetTab,
		type PlayerDrawerTab
	} from '$lib/features/player/state/playerDrawer.svelte';
	import { queueDjLabel, queueDjModeChoice } from '$lib/features/player/state/queueDjMode.svelte';
	import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
	import { skipByRating } from '$lib/features/player/state/skipByRating.svelte';
	import SignalPathBadge from '$lib/features/player/components/SignalPathBadge.svelte';
	import PlayerGenre from '$lib/features/player/components/PlayerGenre.svelte';
	import PlayerSourcePill from '$lib/features/player/components/PlayerSourcePill.svelte';
	import PlayerSpeakerControl from '$lib/features/player/components/PlayerSpeakerControl.svelte';
	import PlayerStationBar from '$lib/features/player/components/PlayerStationBar.svelte';
	import PlayerTrackMarks from '$lib/features/player/components/PlayerTrackMarks.svelte';
	import SkipByRatingPopover from '$lib/features/player/components/SkipByRatingPopover.svelte';
	import YouTubePlayer from '$lib/features/player/components/YouTubePlayer.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { servicePath } from '$lib/shell/navItems';
	import { handlePlayerShortcut } from '$lib/shell/playerSession';
	import { useServiceEntries } from '$lib/shell/serviceEntries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import SeekBar from '$lib/ui/SeekBar.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { part } from '$lib/ui/parts';
	import { withBasePath } from '$lib/utils/basePath';
	import { playedAlbumHref, playedArtistHref } from '$lib/utils/entityRoutes';
	import { isValidMbid } from '$lib/utils/formatting';

	interface MobileSheetProps {
		open: boolean;
		tab: MobileSheetTab;
		onclose: () => void;
		onselecttab: (next: MobileSheetTab) => void;
	}

	const DESKTOP_QUERY = '(min-width: 768px)';
	let isMobile = $state(
		typeof window !== 'undefined' && typeof window.matchMedia === 'function'
			? !window.matchMedia(DESKTOP_QUERY).matches
			: false
	);
	type DrawerComponent = (typeof import('./PlayerDrawer.svelte'))['default'];
	let MobileSheet = $state.raw<Component<MobileSheetProps> | null>(null);
	let DrawerComp = $state.raw<DrawerComponent | null>(null);
	let drawerLoadFailed = $state(false);
	let drawerRetryNonce = $state(0);

	$effect(() => {
		if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
		const mq = window.matchMedia(DESKTOP_QUERY);
		isMobile = !mq.matches;
		const onChange = (event: MediaQueryListEvent) => {
			isMobile = !event.matches;
		};
		mq.addEventListener('change', onChange);
		return () => {
			mq.removeEventListener('change', onChange);
		};
	});

	// The cover and the title open the Listening Room while it has a navigation entry.
	const services = useServiceEntries();
	const roomHref = $derived(
		services.hasEntry('localfiles') ? withBasePath(servicePath('localfiles')) : null
	);

	const floor = $derived(skipByRating.floor);
	const floorStopped = $derived(
		playerStore.floorStopped && !playerStore.hasNext && floor.minStars > 0
	);

	const barShowing = $derived(
		playerStore.isPlayerVisible && !!playerStore.nowPlaying && !deckFocus.inView
	);
	const shownTab = $derived<PlayerDrawerTab>(
		playerDrawer.tab === 'lyrics' && !playerStore.nowPlaying ? 'queue' : playerDrawer.tab
	);
	const anyDspActive = $derived(dspActiveHint.active);
	const drawerSuppressed = $derived(
		isMobile && playerStore.isPlayerVisible && Boolean(playerStore.nowPlaying)
	);
	const progressRatio = $derived(
		playerStore.duration > 0
			? Math.min(1, Math.max(0, playerStore.progress / playerStore.duration))
			: 0
	);

	// Claim the single PlayerDrawer instance while mounted so the Listening Room
	// shares it instead of mounting a second one.
	playerDrawer.hosted = true;
	onMount(() => {
		document.addEventListener('keydown', handlePlayerShortcut);
		return () => document.removeEventListener('keydown', handlePlayerShortcut);
	});
	onDestroy(() => {
		playerDrawer.hosted = false;
		playerDrawer.sheetOpen = false;
	});

	// Lazily load the desktop PlayerDrawer (Queue, Lyrics, Sound/EQ) only on first open.
	$effect(() => {
		void drawerRetryNonce;
		if (!playerDrawer.open || drawerSuppressed || DrawerComp) return;
		let cancelled = false;
		drawerLoadFailed = false;
		void import('./PlayerDrawer.svelte')
			.then((mod) => {
				if (!cancelled) DrawerComp = mod.default;
			})
			.catch((error: unknown) => {
				console.error('Failed to load PlayerDrawer', error);
				if (!cancelled) drawerLoadFailed = true;
			});
		return () => {
			cancelled = true;
		};
	});

	// Lazily load the full-screen mobile Now Playing sheet only on first open.
	$effect(() => {
		if (!playerDrawer.sheetOpen || MobileSheet) return;
		let cancelled = false;
		void import('./MobileNowPlayingSheet.svelte')
			.then((mod) => {
				if (!cancelled) MobileSheet = mod.default;
			})
			.catch((error: unknown) => {
				if (cancelled) return;
				playerDrawer.sheetOpen = false;
				playerDrawer.open = false;
				toastStore.fromError(error, 'Could not load Now Playing. Try again.');
			});
		return () => {
			cancelled = true;
		};
	});

	// Route external playerDrawer opens (e.g. Listening Room Lyrics/Sound) into the
	// mobile sheet while a track is loaded on phones.
	$effect(() => {
		if (
			isMobile &&
			playerDrawer.open &&
			playerStore.isPlayerVisible &&
			playerStore.nowPlaying &&
			!playerDrawer.sheetOpen
		) {
			jamDrawer.open = false;
			playerDrawer.sheetTab = playerDrawer.tab;
			playerDrawer.sheetOpen = true;
		}
	});

	// Enforce mutual exclusion with JamDrawer.
	$effect(() => {
		if (!jamDrawer.open) return;
		playerDrawer.sheetOpen = false;
		playerDrawer.open = false;
	});

	// Close the sheet on stop/logout/clear, and close the desktop drawer when the bar hides.
	$effect(() => {
		if (!playerStore.isPlayerVisible || !playerStore.nowPlaying) {
			if (playerDrawer.sheetOpen) playerDrawer.open = false;
			playerDrawer.sheetOpen = false;
		}
		if (!barShowing && !playerDrawer.roomMounted) {
			playerDrawer.open = false;
		}
	});

	// Hand off cleanly to desktop PlayerDrawer when resizing across 768px.
	$effect(() => {
		if (!isMobile && playerDrawer.sheetOpen) {
			const restoreTab = playerDrawer.sheetTab !== 'playing' ? playerDrawer.sheetTab : null;
			playerDrawer.sheetOpen = false;
			if (restoreTab) {
				playerDrawer.tab = restoreTab;
				playerDrawer.open = true;
			} else {
				playerDrawer.open = false;
			}
		}
	});

	function openMobileSheet(tab: MobileSheetTab = 'playing'): void {
		jamDrawer.open = false;
		playerDrawer.sheetTab = tab;
		playerDrawer.sheetOpen = true;
		if (tab !== 'playing') {
			playerDrawer.tab = tab;
			playerDrawer.open = true;
		} else {
			playerDrawer.open = false;
		}
	}

	function closeMobileSheet(): void {
		playerDrawer.sheetOpen = false;
		playerDrawer.open = false;
	}

	function selectMobileSheetTab(next: MobileSheetTab): void {
		playerDrawer.sheetTab = next;
		if (next === 'playing') {
			playerDrawer.open = false;
		} else {
			playerDrawer.tab = next;
			playerDrawer.open = true;
		}
	}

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

	let seekBar = $state<SeekBar | undefined>(undefined);
	const shownProgress = $derived(seekBar?.position() ?? playerStore.progress);

	function handleVolume(e: Event): void {
		playerStore.setVolume(Number((e.target as HTMLInputElement).value));
	}

	const albumLink = $derived(
		playedAlbumHref(playerStore.nowPlaying?.albumId, playerStore.nowPlaying?.sourceType === 'local')
	);
	const artistLink = $derived(playedArtistHref(playerStore.nowPlaying?.artistId));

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
		void import('$lib/features/player/state/queueDj.svelte')
			.then((mod) => mod.queueDj.ensureRunning())
			.catch((error: unknown) => {
				djRestoredForUser = null;
				console.warn('Could not restore Queue DJ', error);
			});
	});

	type DjPopoverComponent = Component<{ onopenqueue?: () => void; onclose?: () => void }>;
	let DjPopover = $state<DjPopoverComponent | null>(null);
	let djPopoverLoading = $state(false);
	function loadDjPopover(): void {
		if (DjPopover || djPopoverLoading) return;
		djPopoverLoading = true;
		void import('./QueueDjPopover.svelte')
			.then((mod) => {
				DjPopover = mod.default;
			})
			.catch((error: unknown) => {
				toastStore.fromError(error, 'Could not load Queue DJ controls');
			})
			.finally(() => {
				djPopoverLoading = false;
			});
	}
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
	const unplayable = $derived(
		unplayableCopy(unplayableReason, playerStore.currentQueueItem?.format)
	);
	const hasStationTrack = $derived(
		playingStation() !== null &&
			Boolean(playerStore.currentQueueItem && isStationItem(playerStore.currentQueueItem))
	);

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

<!-- A star the size of the text around it, for the floor's 4-star+ status. -->
{#snippet floorStar()}<Star
		class="mx-px inline size-[1em] -translate-y-px fill-current align-middle"
		aria-hidden="true"
	/>{/snippet}

{#snippet artistName()}
	{#if artistLink}
		<a href={artistLink} class="dn-player__link">{playerStore.nowPlaying?.artistName}</a>
	{:else}
		{playerStore.nowPlaying?.artistName}
	{/if}
{/snippet}

{#if barShowing && playerStore.nowPlaying}
	{@const np = playerStore.nowPlaying}
	{@const coverMbid =
		!np.coverUrl && np.sourceType !== 'local' && isValidMbid(np.albumId) ? np.albumId : ''}
	<div
		class="droppedneedle-player-bar dn-player"
		class:dn-player--mini={isMobile}
		data-part={part('player-bar')}
	>
		{#if isMobile}
			<div class="dn-player__hairline" aria-hidden="true">
				<span class="dn-player__hairline-fill" style:transform="scaleX({progressRatio})"></span>
			</div>
			<div
				class="dn-player__mini"
				use:verticalSwipe={{
					direction: 'up',
					threshold: 40,
					ignoreClosest: '.dn-player__mini-actions',
					onSwipe: () => openMobileSheet('playing')
				}}
			>
				<div class="min-w-0 flex-1" data-part={part('player-bar-now')}>
					<button
						type="button"
						class="dn-player__expand"
						aria-label="Open Now Playing"
						aria-expanded={playerDrawer.sheetOpen}
						aria-haspopup="dialog"
						onclick={() => openMobileSheet('playing')}
					>
						<AlbumImage
							mbid={coverMbid}
							customUrl={np.coverUrl ?? null}
							remoteUrl={np.coverRemoteUrl ?? null}
							alt={np.albumName}
							size="full"
							requestSize={250}
							lazy={false}
							rounded="sm"
							className="size-12 shrink-0"
						/>
						<span class="min-w-0 flex-1 text-left">
							<span class="block truncate text-sm leading-tight font-bold text-base-content">
								{np.trackName || np.albumName}
							</span>
							{#if isError}
								<span class="block truncate text-xs font-semibold text-error">
									{unplayable.short ?? unplayable.note}
								</span>
							{:else if serverNote}
								<span class="block truncate text-xs font-semibold text-muted">{serverNote}</span>
							{:else if floorStopped}
								<span class="block truncate font-mono text-xs text-muted">
									No more {floor.minStars}{@render floorStar()}+ tracks
								</span>
							{:else}
								<span class="flex items-center gap-1.5 truncate text-xs text-muted">
									<span class="truncate">{np.artistName || np.albumName}</span>
									{#if isPreview}
										<StatusChip size="xs" tone="info">30s</StatusChip>
									{:else if hasStationTrack || djActive}
										<span class="size-1.5 shrink-0 rounded-full bg-secondary" aria-hidden="true">
										</span>
									{/if}
								</span>
							{/if}
						</span>
					</button>
				</div>

				<div class="dn-player__mini-actions" data-part={part('player-bar-controls')}>
					<IconButton
						variant="primary"
						size="md"
						class="size-11 {closes
							? ''
							: playerStore.isBuffering
								? 'motion-safe:[&_svg]:animate-spin'
								: '[&_svg]:fill-current'}"
						icon={playPauseIcon}
						label={closes ? 'Close' : playerStore.isPlaying ? 'Pause' : 'Play'}
						locked={shared?.playLocked}
						onclick={() => (closes ? playerStore.stop() : playerStore.togglePlay())}
					/>
					<IconButton
						variant="ghost"
						size="md"
						class="size-11 [&_svg]:fill-current"
						icon={SkipForward}
						label="Next"
						disabled={!playerStore.hasNext}
						{locked}
						onclick={() => playerStore.nextTrack()}
					/>
					<IconButton
						variant="ghost"
						size="md"
						class="size-11"
						icon={ChevronUp}
						label="Expand player"
						aria-expanded={playerDrawer.sheetOpen}
						aria-haspopup="dialog"
						onclick={() => openMobileSheet('playing')}
					/>
				</div>
			</div>
		{:else}
			<div class="dn-player__tabs">
				<PlayerSpeakerControl variant="tab" />
				<Button
					variant="neutral"
					size="xs"
					icon={X}
					aria-label="Close player"
					class="dn-player__tab"
					onclick={() => playerStore.stop()}
				>
					Close player
				</Button>
			</div>

			<div class="dn-player__grid">
				<div class="dn-player__now" data-part={part('player-bar-now')}>
					{#snippet cover()}
						<AlbumImage
							mbid={coverMbid}
							customUrl={np.coverUrl ?? null}
							remoteUrl={np.coverRemoteUrl ?? null}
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
						<p class="truncate text-base leading-tight font-bold">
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
						<p class="truncate text-[0.8125rem] text-muted">
							{#if np.trackName}{@render albumName()}<span class="px-1" aria-hidden="true">
									·
								</span>{/if}{@render artistName()}
						</p>
						<PlayerStationBar layout="bar" />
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
									{shared.line}{#if !locked}<span>
											&nbsp;· {playerStore.currentTrackNumber} of {playerStore.queue.length}
										</span>{/if}
								</p>
							{:else if playerStore.hasQueue}
								<p class="dn-player__mono dn-player__queue truncate">
									Track {playerStore.currentTrackNumber} of {playerStore.queue.length}
								</p>
							{/if}
							{#if isError}
								<p
									class="dn-player__note line-clamp-2 text-xs font-semibold text-error"
									title={unplayable.note}
								>
									{unplayable.note}
									{#if unplayableReason === 'converting_off' && authStore.isAdmin}
										<a href={settingsHref('music-apps')} class="dn-player__link">Turn on</a>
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
								<div class="dn-player__marks flex items-center gap-1.5">
									<PlayerTrackMarks class="-ml-1.5 shrink-0" />
									<span class="inline-flex shrink-0">
										<SignalPathBadge
											codec={np.format}
											bitDepth={np.bitDepth}
											bitrate={np.bitRate}
											sampleRate={np.sampleRate}
											audioChannels={np.audioChannels}
											converted={playerStore.converting}
											sourceType={np.sourceType}
											{isPreview}
											compact
											side="above"
										/>
									</span>
									<span class="hidden min-w-0 empty:hidden lg:inline-flex"><PlayerGenre /></span>
									{#if scrobbleManager.enabled && scrobbleManager.status !== 'idle'}
										<span class="inline-flex shrink-0" title={scrobbleManager.tooltip}>
											{#if scrobbleManager.status === 'scrobbled'}
												<StatusChip size="xs" tone="success" icon={Check}>Scrobbled</StatusChip>
											{:else if scrobbleManager.status === 'error'}
												<StatusChip size="xs" tone="error" icon={CircleX}>
													Scrobble failed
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
				</div>

				<div class="dn-player__transport" data-part={part('player-bar-controls')}>
					<div class="dn-player__buttons flex items-center gap-1">
						{#if playerStore.hasQueue && !shared}
							<SkipByRatingPopover align="start" side="above" />
							<IconButton
								icon={Shuffle}
								label="Toggle shuffle"
								active={playerStore.shuffleEnabled}
								aria-pressed={playerStore.shuffleEnabled}
								onclick={() => playerStore.toggleShuffle()}
							/>
						{/if}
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
								onclick={() => playerStore.cycleRepeat()}
							/>
						{/if}
					</div>

					<div class="dn-player__seek flex w-full items-center gap-2.5">
						<span class="dn-player__time text-right">{formatPlayerTime(shownProgress)}</span>
						<SeekBar
							bind:this={seekBar}
							trackKey={playerStore.playId}
							value={playerStore.progress}
							duration={playerStore.duration}
							peaks={playbackTelemetry.waveformPeaks}
							fadeZone={playbackTelemetry.activeFadeZone}
							disabled={!playerStore.isSeekable || !!locked}
							title={locked}
							class="min-w-0 flex-1"
							onseek={(at) => playerStore.seekTo(at)}
						/>
						<span class="dn-player__time">{formatPlayerTime(playerStore.duration)}</span>
					</div>
					{#if !playerStore.isSeekable}
						<p class="text-xs text-muted">This stream doesn't support seeking.</p>
					{/if}
				</div>

				<div class="dn-player__tools">
					<div class="dn-player__tool-buttons flex items-center gap-2">
						{#if integrations.current.sound_analysis && playerStore.hasQueue && !shared}
							<Popover
								look="icon"
								variant="neutral"
								icon={AudioWaveform}
								label={djActive ? `Queue DJ: ${djActiveLabel}` : 'Queue DJ: Off'}
								title="Steerable Queue DJ"
								side="above"
								align="end"
								buttonClass="btn-square rounded-field {djActive ? 'dn-player__dj--active' : ''}"
								onopen={loadDjPopover}
							>
								{#snippet children(close)}
									{#if DjPopover}
										<DjPopover
											onopenqueue={() => {
												playerDrawer.tab = 'queue';
												playerDrawer.open = true;
											}}
											onclose={close}
										/>
									{:else}
										<p class="py-2 text-xs text-muted">
											{djPopoverLoading ? 'Loading Queue DJ...' : 'Queue DJ unavailable.'}
										</p>
									{/if}
								{/snippet}
							</Popover>
						{/if}
						<PlayerSpeakerControl variant="bar" />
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
						<IconButton
							variant={isOpenOn('lyrics') ? 'primary' : 'neutral'}
							shape="square"
							icon={FileText}
							label="Toggle lyrics"
							aria-pressed={isOpenOn('lyrics')}
							onclick={() => toggleTab('lyrics')}
						/>
						<span class="relative inline-flex">
							<IconButton
								variant={isOpenOn('eq') ? 'primary' : 'neutral'}
								shape="square"
								icon={SlidersHorizontal}
								label="Toggle sound"
								aria-pressed={isOpenOn('eq')}
								onclick={() => toggleTab('eq')}
							/>
							{#if anyDspActive && !isYouTube && !isPreview && !isOpenOn('eq')}
								<span class="dn-player__dot" aria-hidden="true"></span>
							{/if}
						</span>
					</div>

					<span class="dn-player__rule"></span>

					<div class="dn-player__tool-meta">
						<div class="flex flex-col gap-1">
							<span
								class="dn-player__volume-head items-baseline justify-between"
								aria-hidden="true"
							>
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

						<PlayerSourcePill
							nowPlaying={np}
							format={playerStore.currentQueueItem?.format}
							{isPreview}
							layout="bar"
						/>
					</div>
				</div>
			</div>
		{/if}
	</div>
{/if}

{#if MobileSheet && isMobile && playerStore.isPlayerVisible && playerStore.nowPlaying}
	<MobileSheet
		open={playerDrawer.sheetOpen}
		tab={playerDrawer.sheetTab}
		onclose={closeMobileSheet}
		onselecttab={selectMobileSheetTab}
	/>
{/if}

{#if DrawerComp}
	<DrawerComp
		bind:open={playerDrawer.open}
		bind:tab={playerDrawer.tab}
		suppressed={drawerSuppressed}
		onclose={() => (playerDrawer.open = false)}
	/>
{:else if drawerLoadFailed && playerDrawer.open && !drawerSuppressed}
	<div class="dn-player__drawer-error" role="alert">
		<span>Couldn't load the player drawer.</span>
		<Button variant="caps-link" size="xs" onclick={() => (drawerRetryNonce += 1)}>Retry</Button>
		<Button variant="ghost" size="xs" onclick={() => (playerDrawer.open = false)}>Close</Button>
	</div>
{/if}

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

	/* Calm < 768px mini-bar with a 2px top progress hairline. */
	.dn-player__hairline {
		position: absolute;
		inset: 0 0 auto;
		height: 2px;
		overflow: hidden;
		border-radius: var(--radius-box) var(--radius-box) 0 0;
		background: var(--dn-line);
		pointer-events: none;
	}
	.dn-player__hairline-fill {
		display: block;
		width: 100%;
		height: 100%;
		transform-origin: left center;
		background: var(--dn-title);
	}
	.dn-player__mini {
		display: flex;
		height: 100%;
		align-items: center;
		gap: 0.375rem;
		padding: 0 0.375rem 0 0.5rem;
	}
	.dn-player__expand {
		display: flex;
		width: 100%;
		min-width: 0;
		min-height: 2.75rem;
		height: 100%;
		align-items: center;
		gap: 0.625rem;
		padding: 0.25rem 0.125rem;
		border-radius: var(--radius-field);
		text-align: left;
		cursor: pointer;
		touch-action: pan-x;
	}
	.dn-player__expand:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-player__mini-actions {
		display: flex;
		flex-shrink: 0;
		align-items: center;
		gap: 0.125rem;
	}

	/* Tabs perched on the desktop bar's top edge, clear of the bar's own grid. */
	.dn-player__tabs {
		position: absolute;
		right: 1rem;
		bottom: 100%;
		display: flex;
		gap: 0.5rem;
	}
	.dn-player__tabs :global(.dn-player__tab) {
		flex: none;
		border-bottom-width: 0;
		border-bottom-right-radius: 0;
		border-bottom-left-radius: 0;
	}
	.dn-player__tabs :global(.dn-player__tab:is(:hover, :focus-visible)) {
		position: relative;
		z-index: 1;
	}

	.dn-player__tools :global(.dn-player__dj--active) {
		color: var(--color-secondary);
		border-color: var(--color-secondary);
		background-color: var(--dn-selected);
	}
	.dn-player__drawer-error {
		position: fixed;
		right: 1rem;
		bottom: calc(var(--ms-player-clearance, 5.5rem) + 0.75rem);
		z-index: 45;
		display: flex;
		align-items: center;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box);
		background-color: var(--color-base-100);
		font-size: 0.8125rem;
	}

	.dn-player__grid {
		display: grid;
		height: 100%;
		grid-template-columns: minmax(0, 1fr) auto auto;
		align-items: center;
		gap: 0.5rem;
		padding: 0 0.5rem;
	}

	.dn-player__now {
		display: flex;
		min-width: 0;
		align-items: center;
		gap: 0.75rem;
	}
	/* Rounded like the cover, so the kit's focus ring follows its corners. */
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

	/* Room inside the clipped title row for the title link's focus ring. */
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

	.dn-player__meta--inline {
		display: flex;
		min-width: 0;
		align-items: center;
		gap: 0.375rem;
		margin: -0.125rem -0.25rem -0.25rem;
		padding: 0.25rem;
		overflow-x: clip;
	}
	.dn-player__meta--inline .dn-player__queue {
		flex-shrink: 0;
		margin-top: 0;
	}
	.dn-player__meta--inline .dn-player__marks {
		order: -1;
		min-width: 0;
		flex-shrink: 1;
	}
	.dn-player__meta--inline .dn-player__marks:not(:has(> :not(:empty))) {
		display: none;
	}

	.dn-player__transport {
		display: flex;
		width: clamp(12rem, 32vw, 30rem);
		min-width: max-content;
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
		display: flex;
		align-items: center;
		justify-content: flex-end;
	}
	.dn-player__tool-meta {
		display: contents;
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
	/* The equalizer is on. */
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
	/* A Queue DJ personality is active (sits opposite the top-right count pill). */
	.dn-player__dot--dj {
		right: auto;
		left: 0.375rem;
		background: var(--color-secondary);
	}
	/* Pull 4px of touch seek padding so Play clears the top without growing the 88px bar. */
	@media (width >= 48rem) and (pointer: coarse) {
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

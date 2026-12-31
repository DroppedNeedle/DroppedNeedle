<!--
	Full-screen mobile Now Playing sleeve sheet (< 768px), lazily loaded by
	Player.svelte on first open. Uses a fixed modal dialog at z-[65] (never
	<dialog>.showModal()) so YouTubePlayer (z-[70]) and Toaster (z-80) remain
	visible and unobstructed.
-->
<script lang="ts">
	import {
		Check,
		ChevronDown,
		CircleAlert,
		CircleX,
		Clock,
		LoaderCircle,
		Pause,
		Play,
		Repeat,
		Repeat1,
		Shuffle,
		SkipBack,
		SkipForward,
		X
	} from 'lucide-svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { navidromeFolderScope } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { isStationItem, playingStation } from '$lib/features/player/playback/launchRadio';
	import { getLyricsQuery } from '$lib/features/player/queries/lyrics.svelte';
	import { autoEqStore } from '$lib/features/player/state/autoEq.svelte';
	import { crossfeedStore } from '$lib/features/player/state/crossfeed.svelte';
	import { eqStore } from '$lib/features/player/state/eq.svelte';
	import { playbackTelemetry } from '$lib/features/player/state/playbackTelemetry.svelte';
	import { playerStore, REPEAT_LABELS } from '$lib/features/player/state/player.svelte';
	import {
		formatPlayerTime,
		mobileContextLabel,
		unplayableCopy,
		verticalSwipe
	} from '$lib/features/player/state/playerBarHelpers';
	import type { MobileSheetTab } from '$lib/features/player/state/playerDrawer.svelte';
	import { queueDjModeChoice } from '$lib/features/player/state/queueDjMode.svelte';
	import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
	import { skipByRating } from '$lib/features/player/state/skipByRating.svelte';
	import SignalPathBadge from '$lib/features/player/components/SignalPathBadge.svelte';
	import EqView from '$lib/features/player/components/EqView.svelte';
	import LyricsView from '$lib/features/player/components/LyricsView.svelte';
	import PlayerGenre from '$lib/features/player/components/PlayerGenre.svelte';
	import PlayerSourcePill from '$lib/features/player/components/PlayerSourcePill.svelte';
	import PlayerSpeakerControl from '$lib/features/player/components/PlayerSpeakerControl.svelte';
	import PlayerStationBar from '$lib/features/player/components/PlayerStationBar.svelte';
	import PlayerTrackMarks from '$lib/features/player/components/PlayerTrackMarks.svelte';
	import QueueList from '$lib/features/player/components/QueueList.svelte';
	import SkipByRatingPopover from '$lib/features/player/components/SkipByRatingPopover.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { servicePath } from '$lib/shell/navItems';
	import { useServiceEntries } from '$lib/shell/serviceEntries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SeekBar from '$lib/ui/SeekBar.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import { fly } from '$lib/ui/motion';
	import { withBasePath } from '$lib/utils/basePath';
	import { playedAlbumHref, playedArtistHref } from '$lib/utils/entityRoutes';
	import { FOCUSABLE_SELECTOR, getFocusableElements, trapFocusKeydown } from '$lib/utils/focusTrap';
	import { isValidMbid } from '$lib/utils/formatting';

	interface Props {
		open: boolean;
		tab: MobileSheetTab;
		onclose: () => void;
		onselecttab: (next: MobileSheetTab) => void;
	}

	let { open, tab, onclose, onselecttab }: Props = $props();

	const headingId = $props.id();
	let panel = $state<HTMLDivElement | null>(null);
	let returnTo: HTMLElement | null = null;
	let sheetSeekBar = $state<SeekBar | undefined>(undefined);

	const services = useServiceEntries();
	const roomHref = $derived(
		services.hasEntry('localfiles') ? withBasePath(servicePath('localfiles')) : null
	);
	const integrations = useIntegrationStatus();

	const lyricsQuery = getLyricsQuery(
		() => playerStore.nowPlaying,
		() => authStore.user?.id,
		() => navidromeFolderScope(authStore.user?.id)
	);
	const shownTab = $derived<MobileSheetTab>(tab);
	const anyDspActive = $derived(eqStore.enabled || autoEqStore.active || crossfeedStore.active);

	const shared = $derived(playerStore.shared);
	const locked = $derived(shared?.locked ?? null);
	const isYouTube = $derived(playerStore.nowPlaying?.sourceType === 'youtube');
	const isPreview = $derived(
		playerStore.nowPlaying?.sourceType === 'preview' || Boolean(playerStore.nowPlaying?.isPreview)
	);
	const isError = $derived(playerStore.playbackState === 'error');
	const closes = $derived(isError && !shared);
	const serverNote = $derived(playerStore.serverNote);
	const queueCount = $derived(shared ? shared.count : playerStore.upcomingQueueLength);
	const djActive = $derived(
		integrations.current.sound_analysis && queueDjModeChoice.value !== 'off' && !shared
	);

	const floor = $derived(skipByRating.floor);
	const floorStopped = $derived(
		playerStore.floorStopped && !playerStore.hasNext && floor.minStars > 0
	);
	const unplayableReason = $derived(
		isError && playerStore.currentQueueItem
			? playerStore.unplayableReasonFor(playerStore.currentQueueItem)
			: null
	);
	const unplayable = $derived(
		unplayableCopy(unplayableReason, playerStore.currentQueueItem?.format)
	);

	const albumLink = $derived(
		playedAlbumHref(playerStore.nowPlaying?.albumId, playerStore.nowPlaying?.sourceType === 'local')
	);
	const artistLink = $derived(playedArtistHref(playerStore.nowPlaying?.artistId));
	const shownProgress = $derived(sheetSeekBar?.position() ?? playerStore.progress);

	const onStation = $derived(playingStation() !== null);
	const isScout = $derived.by(() => {
		const item = playerStore.currentQueueItem;
		if (onStation && item && isStationItem(item)) return false;
		return item?.djMode === 'scout';
	});

	const contextLabel = $derived(
		mobileContextLabel({
			sharedName: shared?.name,
			onStation,
			isScout,
			isPreview
		})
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

	const tabs = $derived<TabItem<MobileSheetTab>[]>([
		{ id: 'playing', label: 'Playing' },
		{ id: 'queue', label: shared?.name ?? 'Up Next', count: queueCount || null },
		{ id: 'lyrics', label: 'Lyrics' },
		{ id: 'eq', label: 'Sound' }
	]);

	function stopAndClose(): void {
		onclose();
		playerStore.stop();
	}

	function onWindowKeydown(event: KeyboardEvent): void {
		if (
			open &&
			event.key === 'Escape' &&
			!event.defaultPrevented &&
			!document.querySelector('dialog:modal')
		) {
			event.preventDefault();
			onclose();
		}
	}

	function onSheetKeydown(event: KeyboardEvent): void {
		if (event.key === 'Tab' && panel && !document.querySelector('dialog:modal')) {
			trapFocusKeydown(event, panel, FOCUSABLE_SELECTOR);
		}
	}

	$effect(() => {
		if (!open || !panel) return;
		returnTo = document.activeElement instanceof HTMLElement ? document.activeElement : null;
		(getFocusableElements(panel, FOCUSABLE_SELECTOR)[0] ?? panel).focus();
		document.body.classList.add('overflow-hidden');
		const node = panel;
		return () => {
			if (!document.querySelector('.dn-side-drawer')) {
				document.body.classList.remove('overflow-hidden');
			}
			const active = document.activeElement;
			if (!active || active === document.body || node.contains(active)) {
				if (returnTo && document.contains(returnTo)) returnTo.focus();
			}
			returnTo = null;
		};
	});
</script>

<svelte:window onkeydown={onWindowKeydown} />

{#if open && playerStore.nowPlaying}
	{@const np = playerStore.nowPlaying}
	{@const coverMbid =
		!np.coverUrl && np.sourceType !== 'local' && isValidMbid(np.albumId) ? np.albumId : ''}
	<div
		bind:this={panel}
		class="dn-mobile-sheet"
		role="dialog"
		aria-modal="true"
		aria-labelledby={headingId}
		data-player-drawer
		tabindex="-1"
		onkeydown={onSheetKeydown}
		transition:fly={{ y: 48, duration: 220 }}
	>
		<h2 id={headingId} class="sr-only">Now playing: {np.trackName || np.albumName}</h2>

		<header
			class="dn-mobile-sheet__head flex shrink-0 items-center gap-2 border-b border-line bg-base-100 px-3 pb-2"
			use:verticalSwipe={{ direction: 'down', threshold: 60, onSwipe: onclose }}
		>
			<IconButton
				size="md"
				class="size-11 shrink-0"
				icon={ChevronDown}
				label="Collapse Now Playing"
				onclick={onclose}
			/>
			<div class="min-w-0 flex-1 text-center">
				<p class="truncate font-mono text-xs font-semibold tracking-[0.16em] text-muted uppercase">
					{contextLabel}
				</p>
				{#if shared && !locked}
					<p class="truncate font-mono text-xs text-muted tabular-nums">
						Track {playerStore.currentTrackNumber} of {playerStore.queue.length}
					</p>
				{:else if shared}
					<p class="truncate font-mono text-xs text-muted">{shared.line}</p>
				{:else if playerStore.hasQueue}
					<p class="truncate font-mono text-xs text-muted tabular-nums">
						Track {playerStore.currentTrackNumber} of {playerStore.queue.length}
					</p>
				{/if}
			</div>
			<Button
				variant="danger-ghost"
				size="sm"
				icon={X}
				class="min-h-11 shrink-0"
				aria-label="Stop and close player"
				onclick={stopAndClose}
			>
				Stop
			</Button>
		</header>

		<Tabs
			{tabs}
			selected={shownTab}
			onselect={onselecttab}
			label="Now Playing sections"
			idPrefix="mobile-player-sheet"
			look="box"
			placement="bottom"
			scroll
			class="dn-mobile-sheet__tabs w-full shrink-0"
			panelClass="dn-mobile-sheet__panel flex min-h-0 flex-1 flex-col overflow-hidden"
		>
			{#snippet tab(item, active)}
				<span class="inline-flex items-center justify-center gap-1.5">
					{#if item.id === 'queue' && djActive && !active}
						<span class="size-1.5 shrink-0 rounded-full bg-secondary" aria-hidden="true"></span>
					{:else if item.id === 'eq' && anyDspActive && !isYouTube && !isPreview && !active}
						<span class="size-1.5 shrink-0 rounded-full bg-primary" aria-hidden="true"></span>
					{/if}
					<span>{item.label}</span>
					{#if item.count != null}
						<span class={['font-mono text-xs tabular-nums', !active && 'text-muted']}>
							{item.count.toLocaleString()}
						</span>
					{/if}
				</span>
			{/snippet}

			{#if shownTab === 'playing'}
				<div
					class="dn-mobile-sheet__playing flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-5 py-4"
				>
					{#snippet titleMeta()}
						<div class="min-w-0">
							<p class="text-xl leading-snug font-bold break-words text-base-content">
								{#if np.trackName && roomHref}
									<a href={roomHref} class="hover:underline" onclick={onclose}>
										{np.trackName}
									</a>
								{:else if np.trackName}
									{np.trackName}
								{:else if albumLink}
									<a href={albumLink} class="hover:underline" onclick={onclose}>
										{np.albumName}
									</a>
								{:else}
									{np.albumName}
								{/if}
							</p>
							<p class="mt-0.5 flex flex-wrap items-baseline text-sm text-muted">
								{#if np.trackName && np.albumName}
									{#if albumLink}
										<a href={albumLink} class="hover:underline" onclick={onclose}>
											{np.albumName}
										</a>
									{:else}
										<span>{np.albumName}</span>
									{/if}
									{#if np.artistName}
										<span aria-hidden="true">&nbsp;·&nbsp;</span>
									{/if}
								{/if}
								{#if np.artistName}
									{#if artistLink}
										<a href={artistLink} class="hover:underline" onclick={onclose}>
											{np.artistName}
										</a>
									{:else}
										<span>{np.artistName}</span>
									{/if}
								{/if}
							</p>
						</div>
					{/snippet}

					{#if isYouTube}
						<div class="flex items-center gap-3">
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
							{@render titleMeta()}
						</div>
					{:else}
						<div
							class="dn-mobile-sheet__sleeve mx-auto aspect-square w-full overflow-hidden rounded-md border border-edge bg-base-200 sleeve-shadow"
						>
							<AlbumImage
								mbid={coverMbid}
								customUrl={np.coverUrl ?? null}
								remoteUrl={np.coverRemoteUrl ?? null}
								alt={np.albumName}
								size="full"
								requestSize={500}
								lazy={false}
								rounded="none"
								className="size-full"
							/>
						</div>
						{@render titleMeta()}
					{/if}

					<div class="flex flex-wrap items-center gap-1.5 pointer-coarse:gap-y-5">
						<SignalPathBadge
							codec={np.format}
							bitDepth={np.bitDepth}
							bitrate={np.bitRate}
							sampleRate={np.sampleRate}
							audioChannels={np.audioChannels}
							converted={playerStore.converting}
							sourceType={np.sourceType}
							{isPreview}
							fallbackLabel="Signal path"
							placement="sheet"
						/>
						<PlayerSourcePill nowPlaying={np} {isPreview} layout="sheet" />
						<PlayerGenre onnavigate={onclose} />
						{#if scrobbleManager.enabled && scrobbleManager.status !== 'idle'}
							<span class="inline-flex" title={scrobbleManager.tooltip}>
								{#if scrobbleManager.status === 'scrobbled'}
									<StatusChip size="xs" tone="success" icon={Check}>Scrobbled</StatusChip>
								{:else if scrobbleManager.status === 'error'}
									<StatusChip size="xs" tone="error" icon={CircleX}>Scrobble failed</StatusChip>
								{:else}
									<StatusChip size="xs" icon={Clock}>Tracking</StatusChip>
								{/if}
							</span>
						{/if}
					</div>

					{#if isError}
						<p
							class="rounded-field border border-error bg-base-200 px-3 py-2 text-xs font-semibold text-error"
							role="status"
						>
							{unplayable.note}
							{#if unplayableReason === 'converting_off' && authStore.isAdmin}
								<a href={settingsHref('music-apps')} class="ml-1 underline" onclick={onclose}>
									Turn on transcoding
								</a>
							{/if}
						</p>
					{:else if serverNote}
						<p
							class="rounded-field border border-line bg-base-200 px-3 py-2 text-xs text-muted"
							role="status"
						>
							{serverNote}
						</p>
					{/if}

					{#if floorStopped}
						<p
							class="rounded-field border border-line bg-base-200 px-3 py-2 font-mono text-xs text-muted"
							role="status"
						>
							No more tracks rated {floor.minStars} stars and up.
						</p>
					{/if}

					{#if shared && (locked || shared.playLocked)}
						<p
							class="rounded-field border border-line bg-base-200 px-3 py-2 text-xs text-muted"
							role="status"
						>
							{shared.playLocked ?? locked}
						</p>
					{/if}

					<PlayerStationBar layout="sheet" />

					<div class="flex flex-col gap-1">
						<SeekBar
							bind:this={sheetSeekBar}
							trackKey={playerStore.playId}
							value={playerStore.progress}
							duration={playerStore.duration}
							peaks={playbackTelemetry.waveformPeaks}
							fadeZone={playbackTelemetry.activeFadeZone}
							disabled={!playerStore.isSeekable || !!locked}
							title={locked}
							class="w-full"
							onseek={(at) => playerStore.seekTo(at)}
						/>
						<div class="flex justify-between font-mono text-xs text-muted tabular-nums">
							<span>{formatPlayerTime(shownProgress)}</span>
							<span>{formatPlayerTime(playerStore.duration)}</span>
						</div>
						{#if !playerStore.isSeekable}
							<p class="text-xs text-muted">This stream doesn't support seeking.</p>
						{/if}
					</div>

					<div
						class={[
							'flex items-center',
							playerStore.hasQueue && !shared ? 'justify-between gap-2' : 'justify-center gap-6'
						]}
					>
						{#if playerStore.hasQueue && !shared}
							<IconButton
								size="md"
								class="size-11"
								icon={Shuffle}
								label="Toggle shuffle"
								active={playerStore.shuffleEnabled}
								aria-pressed={playerStore.shuffleEnabled}
								onclick={() => playerStore.toggleShuffle()}
							/>
						{/if}
						<IconButton
							size="md"
							class="size-11 [&_svg]:fill-current"
							icon={SkipBack}
							label="Previous"
							disabled={!playerStore.hasPrevious}
							{locked}
							onclick={() => playerStore.previousTrack()}
						/>
						<IconButton
							variant="primary"
							size="lg"
							icon={playPauseIcon}
							label={closes ? 'Close' : playerStore.isPlaying ? 'Pause' : 'Play'}
							locked={shared?.playLocked}
							class="size-14 {closes
								? ''
								: playerStore.isBuffering
									? 'motion-safe:[&_svg]:animate-spin'
									: '[&_svg]:fill-current'}"
							onclick={() => (closes ? playerStore.stop() : playerStore.togglePlay())}
						/>
						<IconButton
							size="md"
							class="size-11 [&_svg]:fill-current"
							icon={SkipForward}
							label="Next"
							disabled={!playerStore.hasNext}
							{locked}
							onclick={() => playerStore.nextTrack()}
						/>
						{#if playerStore.hasQueue && !shared}
							<IconButton
								size="md"
								class="size-11"
								icon={playerStore.repeatMode === 'one' ? Repeat1 : Repeat}
								label={REPEAT_LABELS[playerStore.repeatMode]}
								active={playerStore.repeatMode !== 'off'}
								aria-pressed={playerStore.repeatMode !== 'off'}
								disabled={!playerStore.canRepeat}
								onclick={() => playerStore.cycleRepeat()}
							/>
						{/if}
					</div>

					<div class="flex items-center justify-between gap-2 border-t border-line pt-3">
						<div class="dn-mobile-sheet__marks min-w-0">
							<PlayerTrackMarks alwaysStars />
						</div>
						{#if playerStore.hasQueue && !shared}
							<SkipByRatingPopover align="end" side="above" buttonClass="min-h-11 min-w-11" />
						{/if}
					</div>
					<PlayerSpeakerControl variant="sheet" />
				</div>
			{:else if shownTab === 'queue'}
				{#if shared}
					<shared.Panel />
				{:else}
					<QueueList oncleared={() => onselecttab('playing')} />
				{/if}
			{:else if shownTab === 'lyrics'}
				<LyricsView
					lyricsText={lyricsQuery.data?.text ?? ''}
					lines={lyricsQuery.data?.lines ?? []}
					agents={lyricsQuery.data?.agents ?? []}
					layers={lyricsQuery.data?.layers ?? []}
					isSynced={lyricsQuery.data?.is_synced ?? false}
					isLoading={lyricsQuery.isLoading}
					hasError={lyricsQuery.isError}
					currentTime={playerStore.progress}
					isPlaying={playerStore.isPlaying}
					isSeekable={playerStore.isSeekable && !locked}
					onseek={(seconds) => playerStore.seekTo(seconds)}
					getPlaybackTime={() => playerStore.currentPosition()}
					trackKey={playerStore.playId}
					trackName={np.trackName ?? ''}
					artistName={np.artistName ?? ''}
				/>
			{:else}
				<div class="min-h-0 flex-1 overflow-x-auto overflow-y-auto">
					<EqView />
				</div>
			{/if}
		</Tabs>
	</div>
{/if}

<style>
	.dn-mobile-sheet {
		position: fixed;
		inset: 0;
		z-index: 65;
		display: flex;
		flex-direction: column;
		overflow: hidden;
		background: var(--color-base-100);
		outline: none;
	}

	.dn-mobile-sheet__head {
		padding-top: calc(var(--ms-safe-top) + 0.5rem);
		touch-action: pan-x;
	}

	.dn-mobile-sheet :global(.dn-mobile-sheet__panel) {
		margin-bottom: var(--dn-video-above, 0px);
	}

	.dn-mobile-sheet :global(.dn-mobile-sheet__tabs) {
		min-height: calc(4.25rem + var(--ms-safe-bottom));
		gap: 0.25rem;
		border-width: 1px 0 0;
		border-color: var(--dn-line);
		border-radius: 0;
		background: var(--color-base-200);
		padding: 0.5rem 0.75rem calc(var(--ms-safe-bottom) + 0.5rem);
	}

	.dn-mobile-sheet :global(.dn-mobile-sheet__tabs > [role='tab']) {
		flex: 1 0 auto;
		min-height: 2.75rem;
		padding-inline: 0.625rem;
		font-size: 0.8125rem;
		white-space: nowrap;
	}

	.dn-mobile-sheet__playing {
		--dn-range-surface: var(--color-base-100);
	}

	.dn-mobile-sheet__sleeve {
		max-width: min(20rem, 34dvh);
	}

	@media (pointer: coarse) {
		.dn-mobile-sheet__marks :global(button) {
			min-width: 2.25rem;
			min-height: 2.75rem;
		}
	}
</style>

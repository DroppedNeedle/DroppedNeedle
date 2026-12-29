<!--
	The Listening Room's deck: one brushed-metal panel holding the room's
	title plate, the platter with its tonearm, and the controls (volume and
	tone knobs, the transport tray, Spectrum/Stereo VU visualiser, inline
	Radio steering, and Jam trigger). Dropping a crate or search row anywhere
	on the deck plays it.
-->
<script lang="ts">
	import { type Component } from 'svelte';
	import '$lib/features/player/components/now-playing.css';
	import { currentJam } from '$lib/features/jam/queries/jam.svelte';
	import { jamDrawer } from '$lib/features/jam/state/jamDrawer.svelte';
	import StartJam from '$lib/features/jam/components/StartJam.svelte';
	import { dspActiveHint } from '$lib/features/player/state/dspActiveHint.svelte';
	import { eqStore } from '$lib/features/player/state/eq.svelte';
	import { playbackTelemetry } from '$lib/features/player/state/playbackTelemetry.svelte';
	import { playerStore, REPEAT_LABELS } from '$lib/features/player/state/player.svelte';
	import { playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
	import { queueDjLabel, queueDjModeChoice } from '$lib/features/player/state/queueDjMode.svelte';
	import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
	import SignalPathBadge from '$lib/features/player/components/SignalPathBadge.svelte';
	import PlayerGenre from '$lib/features/player/components/PlayerGenre.svelte';
	import PlayerStationBar from '$lib/features/player/components/PlayerStationBar.svelte';
	import PlayerTrackMarks from '$lib/features/player/components/PlayerTrackMarks.svelte';
	import DeckPlate from '$lib/features/library/components/local/DeckPlate.svelte';
	import DeckVisualiser from '$lib/features/library/components/local/DeckVisualiser.svelte';
	import TurntableKnobs from '$lib/features/library/components/local/TurntableKnobs.svelte';
	import TurntablePlatter from '$lib/features/library/components/local/TurntablePlatter.svelte';
	import {
		deckVisualiserMode,
		type DeckVisualiserMode
	} from '$lib/features/library/components/local/deckVisualiserMode.svelte';
	import { recordLook } from '$lib/features/library/components/local/recordLook.svelte';
	import type { CrateTrack } from '$lib/features/library/queries/types';
	import type { SpinAlbum } from '$lib/features/library/queries/LocalV3Adapters';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Panel from '$lib/ui/Panel.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import SeekBar from '$lib/ui/SeekBar.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { playedAlbumHref, playedArtistHref } from '$lib/utils/entityRoutes';
	import { formatDurationSec, isValidMbid } from '$lib/utils/formatting';
	import {
		AudioWaveform,
		Check,
		ChevronsLeft,
		ChevronsRight,
		CircleX,
		Dices,
		Disc3,
		ListMusic,
		Music2,
		Pause,
		Play,
		Repeat,
		Repeat1,
		Shuffle,
		SkipBack,
		SkipForward,
		UsersRound
	} from 'lucide-svelte';

	interface Props {
		/** The library's counts for the title plate; null until they load. */
		stats: { tracks: number; artists: number; size: string } | null;
		reducedMotion?: boolean;
		soundAnalysisEnabled?: boolean;
		onDropPlay: (track: CrateTrack) => void;
		onDropAlbum: (album: SpinAlbum) => void;
		onPlayAll: () => void;
		onShuffleAll: () => void;
		onSurprise: () => void;
		onOpenQueue: () => void;
		onOpenSound: () => void;
	}

	let {
		stats,
		reducedMotion = false,
		soundAnalysisEnabled = false,
		onDropPlay,
		onDropAlbum,
		onPlayAll,
		onShuffleAll,
		onSurprise,
		onOpenQueue,
		onOpenSound
	}: Props = $props();

	const VISUALISER_OPTIONS: { value: DeckVisualiserMode; label: string }[] = [
		{ value: 'spectrum', label: 'Spectrum' },
		{ value: 'vu', label: 'Bar VU' },
		{ value: 'analog_vu', label: 'Analog' },
		{ value: 'phase', label: 'Phase' }
	];

	const np = $derived(playerStore.nowPlaying);
	const isLocal = $derived(np?.sourceType === 'local');
	const isPlaying = $derived(playerStore.isPlaying);
	const shared = $derived(playerStore.shared);
	const locked = $derived(shared?.locked ?? null);
	const queueCount = $derived(shared ? shared.count : playerStore.upcomingQueueLength);
	const format = $derived(np?.format ?? null);
	const bitDepth = $derived(np?.bitDepth ?? null);
	const bitRate = $derived(np?.bitRate ?? null);
	const sampleRate = $derived(np?.sampleRate ?? null);
	const audioChannels = $derived(np?.audioChannels ?? null);
	const isYouTube = $derived(np?.sourceType === 'youtube');
	const isPreview = $derived(np?.sourceType === 'preview' || Boolean(np?.isPreview));
	const eqBypassed = $derived(isYouTube || isPreview);
	const eqDisabledReason = $derived(
		isPreview ? 'EQ bypassed for 30s previews' : 'EQ unavailable for YouTube'
	);
	const soundActive = $derived(dspActiveHint.active);
	const artistLink = $derived(playedArtistHref(np?.artistId));
	const albumLink = $derived(playedAlbumHref(np?.albumId, isLocal));
	const activeJam = $derived(currentJam());

	// Lightweight DJ status from queueDjModeChoice; full QueueDjPopover loads strictly on click.
	type DjPopoverComponent = Component<{ onopenqueue?: () => void; onclose?: () => void }>;
	let DjPopover = $state<DjPopoverComponent | null>(null);
	let djPopoverLoading = $state(false);

	function loadDjPopover(): void {
		if (DjPopover || djPopoverLoading) return;
		djPopoverLoading = true;
		void import('$lib/features/player/components/QueueDjPopover.svelte')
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

	const djActive = $derived(!shared && queueDjModeChoice.value !== 'off');
	const djLabel = $derived(
		shared ? 'Queue DJ paused during Jam' : `Queue DJ: ${queueDjLabel(queueDjModeChoice.value)}`
	);

	let dragOver = $state(false);
	const lyricsOpen = $derived(playerDrawer.open && playerDrawer.tab === 'lyrics');

	function toggleLyrics(): void {
		if (lyricsOpen) {
			playerDrawer.open = false;
			return;
		}
		playerDrawer.tab = 'lyrics';
		playerDrawer.open = true;
	}

	let seekBar = $state<SeekBar | undefined>(undefined);
	const shownProgress = $derived(seekBar?.position() ?? playerStore.progress);
	const progressRatio = $derived(
		playerStore.duration > 0 ? Math.min(1, shownProgress / playerStore.duration) : 0
	);

	function fmt(seconds: number): string {
		return formatDurationSec(seconds, '0:00');
	}

	// Tone knobs drive one band each of the player's equaliser and switch it on.
	const BASS_BAND = 1;
	const TREBLE_BAND = 8;
	function setBand(band: number, dB: number) {
		if (!eqStore.enabled) eqStore.toggleEq();
		eqStore.setBandGain(band, dB);
	}

	function readJson<T>(e: DragEvent, type: string): T | null {
		const raw = e.dataTransfer?.getData(type);
		if (!raw) return null;
		try {
			return JSON.parse(raw) as T;
		} catch {
			return null;
		}
	}

	function handleDragOver(e: DragEvent) {
		const types = e.dataTransfer?.types;
		if (
			types?.includes('application/x-crate-track') ||
			types?.includes('application/x-crate-album')
		) {
			e.preventDefault();
			dragOver = true;
		}
	}

	function handleDragLeave(e: DragEvent) {
		const next = e.relatedTarget as Node | null;
		if (next && (e.currentTarget as HTMLElement).contains(next)) return;
		dragOver = false;
	}

	function handleDrop(e: DragEvent) {
		e.preventDefault();
		dragOver = false;
		const track = readJson<CrateTrack>(e, 'application/x-crate-track');
		if (track) {
			onDropPlay(track);
			return;
		}
		const album = readJson<SpinAlbum>(e, 'application/x-crate-album');
		if (album) onDropAlbum(album);
	}
</script>

<Panel
	as="section"
	look="metal"
	highlight={dragOver}
	aria-label="Now playing turntable - drop a track here to play it"
	ondragover={handleDragOver}
	ondragleave={handleDragLeave}
	ondrop={handleDrop}
>
	<div class="dn-deck">
		<div class="dn-deck__grid">
			<DeckPlate {stats} />

			<TurntablePlatter nowPlaying={np} {isPlaying} {reducedMotion} {progressRatio} {dragOver} />

			<div class="dn-deck__controls">
				<TurntableKnobs
					volume={playerStore.volume}
					onVolumeChange={(v) => playerStore.setVolume(v)}
					bassGain={eqStore.gains[BASS_BAND] ?? 0}
					trebleGain={eqStore.gains[TREBLE_BAND] ?? 0}
					onBassChange={(v) => setBand(BASS_BAND, v)}
					onTrebleChange={(v) => setBand(TREBLE_BAND, v)}
					{eqBypassed}
					{eqDisabledReason}
					{soundActive}
					{onOpenSound}
				/>

				<Panel look="tray" padding="none">
					<div class="dn-deck__tray">
						{#if np}
							<div class="dn-deck__display" data-theme="dark">
								<div class="dn-deck__now">
									<div class="dn-deck__thumb">
										<AlbumImage
											mbid={isValidMbid(np.albumId) ? np.albumId : ''}
											remoteUrl={np.coverRemoteUrl?.startsWith('http') ? np.coverRemoteUrl : null}
											customUrl={np.coverUrl}
											alt=""
											size="full"
											requestSize={250}
											lazy={false}
											rounded="none"
											className="h-full w-full object-cover"
										/>
									</div>
									<div class="min-w-0 flex-1">
										<p class="dn-deck__track">
											{#if isPlaying}
												<span class="now-playing-bars now-playing-bars--sm" aria-hidden="true">
													<span></span><span></span><span></span>
												</span>
											{/if}
											<span class="truncate">{np.trackName ?? np.albumName}</span>
										</p>
										<p class="dn-deck__artist">
											{#if artistLink}<a href={artistLink} class="dn-deck__link">
													{np.artistName}
												</a>{:else}{np.artistName}{/if}{#if np.albumName}<span>
													&nbsp;&middot;
													{#if albumLink}<a href={albumLink} class="dn-deck__link">
															{np.albumName}
														</a>{:else}{np.albumName}{/if}
												</span>{/if}
										</p>
									</div>
								</div>
								<DeckVisualiser {reducedMotion} mode={deckVisualiserMode.value} />
								<div class="flex flex-wrap items-center justify-between gap-2">
									<PlayerTrackMarks alwaysStars />
									<SegmentedChoice
										label="Deck visualiser mode"
										size="xs"
										options={VISUALISER_OPTIONS}
										bind:value={
											() => deckVisualiserMode.value, (next) => deckVisualiserMode.set(next)
										}
									/>
								</div>
							</div>

							<div class="dn-deck__seek">
								<span>{fmt(shownProgress)}</span>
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
								<span>{fmt(playerStore.duration)}</span>
							</div>

							<PlayerStationBar layout="sheet" />

							<div class="dn-deck__transport">
								<IconButton
									size="sm"
									icon={ChevronsLeft}
									label="Previous album"
									disabled={!playerStore.hasPreviousAlbum}
									{locked}
									onclick={() => playerStore.previousAlbum()}
								/>
								<IconButton
									icon={SkipBack}
									label="Previous"
									disabled={!playerStore.hasPrevious}
									{locked}
									onclick={() => playerStore.previousTrack()}
								/>
								<IconButton
									variant="primary"
									size="lg"
									icon={isPlaying ? Pause : Play}
									label={isPlaying ? 'Pause' : 'Play'}
									locked={shared?.playLocked}
									onclick={() => playerStore.togglePlay()}
								/>
								<IconButton
									icon={SkipForward}
									label="Next"
									disabled={!playerStore.hasNext}
									{locked}
									onclick={() => playerStore.nextTrack()}
								/>
								<IconButton
									size="sm"
									icon={ChevronsRight}
									label="Next album"
									disabled={!playerStore.hasNextAlbum}
									{locked}
									onclick={() => playerStore.nextAlbum()}
								/>
							</div>

							<div class="dn-deck__utility">
								{#if !shared}
									<IconButton
										size="sm"
										icon={Shuffle}
										label="Shuffle"
										active={playerStore.shuffleEnabled}
										aria-pressed={playerStore.shuffleEnabled}
										onclick={() => playerStore.toggleShuffle()}
									/>
									<IconButton
										size="sm"
										icon={playerStore.repeatMode === 'one' ? Repeat1 : Repeat}
										label={REPEAT_LABELS[playerStore.repeatMode]}
										active={playerStore.repeatMode !== 'off'}
										aria-pressed={playerStore.repeatMode !== 'off'}
										disabled={!playerStore.canRepeat}
										onclick={() => playerStore.cycleRepeat()}
									/>
								{/if}
								<div class="indicator">
									{#if queueCount > 0}
										<span class="badge indicator-item badge-xs badge-primary">
											{queueCount}
										</span>
									{/if}
									<IconButton size="sm" icon={ListMusic} label="Open queue" onclick={onOpenQueue} />
								</div>
								{#if soundAnalysisEnabled}
									{#if shared}
										<div class="tooltip tooltip-top" data-tip={djLabel}>
											<IconButton
												size="sm"
												icon={AudioWaveform}
												label={djLabel}
												disabled
												onclick={() => {}}
											/>
										</div>
									{:else}
										<Popover
											look="icon"
											variant="ghost"
											icon={AudioWaveform}
											label={djLabel}
											title="Steerable Queue DJ"
											side="above"
											align="start"
											buttonClass="btn-sm {djActive ? 'dn-deck__dj--active' : ''}"
											onopen={loadDjPopover}
										>
											{#snippet children(close)}
												{#if DjPopover}
													<DjPopover onopenqueue={onOpenQueue} onclose={close} />
												{:else}
													<div class="space-y-2 py-2" role="status" aria-busy="true">
														<div class="skeleton h-4 w-24"></div>
														<div class="skeleton h-7 w-full"></div>
													</div>
												{/if}
											{/snippet}
										</Popover>
									{/if}
								{/if}
								<div class="tooltip tooltip-top" data-tip="Lyrics">
									<IconButton
										size="sm"
										icon={Music2}
										label="Toggle lyrics"
										active={lyricsOpen}
										aria-expanded={lyricsOpen}
										onclick={toggleLyrics}
									/>
								</div>
								<IconButton
									size="sm"
									icon={Disc3}
									label="Colour the record"
									active={recordLook.coloured}
									aria-pressed={recordLook.coloured}
									onclick={() => recordLook.toggle()}
								/>
								{#if activeJam}
									<Button
										variant="outline"
										size="sm"
										class="max-md:h-11"
										active={jamDrawer.open}
										icon={UsersRound}
										aria-expanded={jamDrawer.open}
										onclick={() => (jamDrawer.open = true)}
									>
										{activeJam.name}
									</Button>
								{:else}
									<StartJam />
								{/if}
								<div
									class="ml-auto flex max-w-full flex-wrap items-center gap-1.5 pointer-coarse:gap-y-5"
								>
									<SignalPathBadge
										codec={format}
										{bitDepth}
										bitrate={bitRate}
										{sampleRate}
										{audioChannels}
										converted={playerStore.converting}
										sourceType={np.sourceType}
										{isPreview}
										compact
										side="below"
									/>
									<PlayerGenre />
									{#if scrobbleManager.enabled && scrobbleManager.status !== 'idle'}
										<div class="tooltip tooltip-top" data-tip={scrobbleManager.tooltip}>
											{#if scrobbleManager.status === 'scrobbled'}
												<Check class="size-4 text-success" aria-label="Scrobbled" />
											{:else if scrobbleManager.status === 'error'}
												<CircleX class="size-4 text-error" aria-label="Scrobble failed" />
											{:else}
												<StatusChip tone="info" size="xs">Tracking</StatusChip>
											{/if}
										</div>
									{/if}
								</div>
							</div>

							{#if isLocal}
								<p class="dn-deck__hint">drag a record onto the deck</p>
							{/if}
						{:else}
							<h2 class="dn-deck__cue">Drop the needle</h2>
							<p class="dn-deck__lede">
								Drag a record from the crate onto the deck, or just hit play.
							</p>
							<div class="dn-deck__buttons">
								<Button variant="primary" size="display-sm" icon={Play} onclick={onPlayAll}>
									Play All
								</Button>
								<Button variant="outline" size="sm" icon={Shuffle} onclick={onShuffleAll}>
									Shuffle
								</Button>
								<Button variant="ghost" size="sm" icon={Dices} onclick={onSurprise}>
									Surprise me
								</Button>
							</div>
							<p class="dn-deck__hint">
								<Disc3 class="size-3" aria-hidden="true" /> your library, ready to spin
							</p>
						{/if}
					</div>
				</Panel>
			</div>
		</div>
	</div>
</Panel>

<style>
	.dn-deck {
		container: deck / inline-size;
	}

	.dn-deck__grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		grid-template-areas: 'plate' 'stage' 'controls';
		gap: 1.25rem;
	}
	.dn-deck__controls {
		grid-area: controls;
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	@container deck (min-width: 54rem) {
		.dn-deck__grid {
			grid-template-columns: 8.75rem minmax(0, 1fr) 17.25rem;
			grid-template-areas: 'plate stage controls';
			align-items: stretch;
			gap: 1.5rem;
		}
		.dn-deck__controls {
			justify-content: space-between;
		}
	}

	@container deck (min-width: 34rem) and (max-width: 53.99rem) {
		.dn-deck__controls {
			display: grid;
			grid-template-columns: auto minmax(0, 1fr);
			gap: 1.5rem;
			align-items: start;
		}
	}
	@container deck (min-width: 34rem) and (max-width: 40rem) {
		.dn-deck__controls {
			gap: 1rem;
		}
	}

	.dn-deck__tray {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		padding: 1rem;
	}
	@container deck (min-width: 54rem) {
		.dn-deck__tray {
			padding: 0.875rem;
		}
	}

	.dn-deck__cue {
		font-family: var(--font-display);
		font-weight: 400;
		font-size: 1.75rem;
		line-height: 1;
		letter-spacing: 0.01em;
		text-transform: uppercase;
		font-synthesis: none;
		color: var(--color-base-content);
	}
	.dn-deck__lede {
		margin-top: -0.25rem;
		font-size: 0.875rem;
		line-height: 1.4;
		color: var(--color-muted);
	}
	.dn-deck__buttons {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.375rem;
	}
	@container deck (min-width: 34rem) and (max-width: 53.99rem) {
		.dn-deck__buttons {
			grid-template-columns: 1fr 1fr;
		}
		.dn-deck__buttons > :global(:first-child) {
			grid-column: span 2;
		}
	}
	.dn-deck__hint {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 0.375rem;
		margin-top: auto;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		text-align: center;
		color: var(--color-muted);
	}

	.dn-deck__display {
		position: relative;
		isolation: isolate;
		overflow: hidden;
		display: flex;
		flex-direction: column;
		gap: 0.625rem;
		padding: 0.75rem;
		border-radius: 0.625rem;
		background:
			linear-gradient(180deg, rgb(255 255 255 / 0.04), transparent 40%), var(--color-base-100);
		color: var(--color-base-content);
		box-shadow: inset 0 0 0 1px rgb(255 255 255 / 0.06);
	}
	.dn-deck__now {
		display: flex;
		align-items: center;
		gap: 0.625rem;
		min-width: 0;
	}
	.dn-deck__thumb {
		width: 2.75rem;
		height: 2.75rem;
		flex: none;
		overflow: hidden;
		border-radius: 0.25rem;
		box-shadow: 0 0 0 1px rgb(255 255 255 / 0.12);
	}
	.dn-deck__track {
		display: flex;
		align-items: center;
		gap: 0.375rem;
		min-width: 0;
		font-size: 0.9375rem;
		font-weight: 700;
		line-height: 1.25;
	}
	.dn-deck__artist {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
	.dn-deck__link {
		color: inherit;
	}
	.dn-deck__link:hover,
	.dn-deck__link:focus-visible {
		text-decoration: underline;
	}
	.dn-deck__seek {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.dn-deck__seek span {
		min-width: 2.25rem;
	}
	.dn-deck__seek span:last-child {
		text-align: right;
	}

	.dn-deck__transport {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 0.25rem;
	}
	.dn-deck__utility {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.125rem;
		min-width: 0;
	}
	.dn-deck__utility :global(.dn-deck__dj--active) {
		color: var(--color-secondary);
		background-color: var(--dn-selected);
		border-color: var(--color-secondary);
	}
</style>

<script lang="ts">
	import { flushSync } from 'svelte';
	import {
		fetchRemoteMix,
		getRemoteAlbumInfoQuery,
		getRemoteAlbumTracksQuery
	} from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { Shuffle, Play, ListMusic, Info, Radio } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { queueMenuItems } from '$lib/features/player/state/queueMenu';
	import { launchRemotePlayback } from '$lib/features/player/playback/launchRemotePlayback';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
	import { openGlobalPlaylistModal } from '$lib/features/playlists/state/playlistModal.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import { formatDurationSec } from '$lib/utils/formatting';
	import {
		buildQueueItem,
		buildRemoteQueueItems,
		compareDiscTrack,
		normalizeDiscNumber,
		recordingFor,
		remoteStreamKey,
		type TrackMeta,
		type TrackSourceData
	} from '$lib/features/player/playback/queueHelpers';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { getCoverUrl } from '$lib/utils/errorHandling';
	import { withBasePath } from '$lib/utils/basePath';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import MetadataPanel from './MetadataPanel.svelte';
	import type {
		RemoteAlbum,
		RemoteSource,
		RemoteTrack
	} from '$lib/features/remote-library/queries/types';

	interface Props {
		open: boolean;
		sourceType: RemoteSource;
		album: RemoteAlbum | null;
		onclose: () => void;
	}

	type ModalTab = 'tracks' | 'info';

	let { open = $bindable(), sourceType, album, onclose }: Props = $props();

	let activeTab = $state<ModalTab>('tracks');
	let mixLoading = $state(false);

	const effectiveSource = $derived(album?.source ?? sourceType);
	const hasAlbumInfo = $derived(effectiveSource === 'navidrome');

	$effect(() => {
		const id = album?.id ?? '';
		const isOpen = open;
		void id;
		if (!isOpen) {
			activeTab = 'tracks';
			return;
		}
		activeTab = 'tracks';
	});

	const tracksQuery = getRemoteAlbumTracksQuery(
		() => effectiveSource,
		() => (open && album ? album.id : ''),
		() => open && Boolean(album)
	);
	const infoQuery = getRemoteAlbumInfoQuery(
		() => effectiveSource,
		() => (open && album ? album.id : ''),
		() => open && Boolean(album) && hasAlbumInfo && activeTab === 'info'
	);

	let remoteTracks = $derived(open && album ? (tracksQuery.data?.items ?? []) : []);
	let loadingTracks = $derived(
		open && Boolean(album) && tracksQuery.isFetching && remoteTracks.length === 0
	);
	let trackError = $derived(
		open && Boolean(album) && tracksQuery.isError
			? tracksQuery.error instanceof Error && tracksQuery.error.message
				? tracksQuery.error.message
				: "Couldn't load the track list."
			: ''
	);
	let infoError = $derived(
		open && Boolean(album) && infoQuery.isError
			? infoQuery.error instanceof Error && infoQuery.error.message
				? infoQuery.error.message
				: "Couldn't load album info."
			: ''
	);

	let albumName = $derived(album?.title ?? '');
	let artistName = $derived(album?.artist_name ?? '');
	let year = $derived(album?.year);
	let albumId = $derived(album?.id ?? '');
	let mbid = $derived(album?.release_group_mbid ?? null);
	let artistMbid = $derived(album?.artist_mbid ?? null);
	let albumCoverUrl = $derived(album?.image_url ?? '');
	let coverUrl = $derived(getCoverUrl(albumCoverUrl || null, mbid ?? albumId));
	let canNavigate = $derived(!!mbid || !!albumName);
	let albumHref = $derived(
		mbid
			? withBasePath(`/album/${mbid}`)
			: albumName
				? withBasePath(`/search?q=${encodeURIComponent(albumName)}`)
				: undefined
	);
	let canNavigateArtist = $derived(!!artistMbid);
	let trackCount = $derived(remoteTracks.length);

	const sourceBadge = $derived(
		effectiveSource === 'jellyfin'
			? { label: 'Jellyfin', tone: 'info' as const }
			: effectiveSource === 'navidrome'
				? { label: 'Navidrome', tone: 'neutral' as const }
				: { label: 'Plex', tone: 'neutral' as const }
	);

	const tabs = $derived<TabItem<ModalTab>[]>([
		{ id: 'tracks', label: 'Tracks', count: trackCount > 0 ? trackCount : null },
		{ id: 'info', label: 'Album info', icon: Info }
	]);

	function handleClose(): void {
		open = false;
		onclose();
	}

	function goToAlbum(): void {
		if (!albumHref) return;
		const target = albumHref;
		handleClose();
		goto(target);
	}

	function goToArtist(): void {
		if (!canNavigateArtist || !artistMbid) return;
		const target = artistMbid;
		handleClose();
		goto(withBasePath(`/artist/${target}`));
	}

	async function launchInstantMix() {
		const seed = album;
		if (seed?.source !== 'jellyfin') return;
		mixLoading = true;
		try {
			const mix = await fetchRemoteMix('jellyfin', seed.id, { limit: 50 });
			if (mix.items.length > 0) {
				const items: QueueItem[] = mix.items.map((t) => ({
					trackSourceId: t.id,
					trackName: t.title,
					artistName: t.artist_name,
					trackNumber: t.track_number ?? 0,
					discNumber: normalizeDiscNumber(t.disc_number),
					albumId: t.album_id || '',
					albumName: t.album_name,
					coverUrl: t.image_url ?? null,
					sourceType: 'jellyfin' as const,
					format: t.format ?? undefined,
					recordingIds: recordingFor('jellyfin', t.recording_mbid),
					duration: t.duration_secs ?? undefined,
					playedFrom: { kind: 'mix' }
				}));
				playerStore.playQueue(items, 0, false);
			}
		} catch {
			return;
		} finally {
			mixLoading = false;
		}
	}

	function playAll(shuffle: boolean = false): void {
		if (!album) return;
		const meta = {
			albumId: mbid ?? albumId,
			albumName,
			artistName,
			coverUrl
		};

		if (remoteTracks.length > 0) {
			launchRemotePlayback([...remoteTracks].sort(compareDiscTrack), 0, shuffle, meta);
		}
	}

	function playTrack(index: number): void {
		if (!album) return;
		const meta = {
			albumId: mbid ?? albumId,
			albumName,
			artistName,
			coverUrl
		};

		const track = remoteTracks[index];
		if (track && remoteStreamKey(track) === null) return;
		const sorted = [...remoteTracks].sort(compareDiscTrack);
		const sortedIdx = track ? sorted.indexOf(track) : -1;
		launchRemotePlayback(sorted, Math.max(sortedIdx, 0), false, meta);
	}

	function getTrackMeta(): TrackMeta {
		return {
			albumId: mbid ?? albumId,
			albumName,
			artistName,
			coverUrl: albumCoverUrl || null,
			artistId: artistMbid ?? undefined
		};
	}

	function remoteTrackSlot(
		track: RemoteTrack
	): Pick<TrackSourceData, 'jellyfinTrack' | 'navidromeTrack' | 'plexTrack'> {
		if (track.source === 'jellyfin') return { jellyfinTrack: track };
		if (track.source === 'navidrome') return { navidromeTrack: track };
		return { plexTrack: track };
	}

	function buildTrackQueueItem(index: number): QueueItem | null {
		const track = remoteTracks[index];
		if (!track) return null;
		const sourceData: TrackSourceData = {
			trackPosition: track.track_number ?? 0,
			discNumber: normalizeDiscNumber(track.disc_number),
			trackTitle: track.title,
			trackLength: track.duration_secs ?? 0,
			...remoteTrackSlot(track)
		};
		return buildQueueItem(getTrackMeta(), sourceData);
	}

	function buildAlbumQueueItems(): QueueItem[] {
		return buildRemoteQueueItems([...remoteTracks].sort(compareDiscTrack), getTrackMeta());
	}

	/** Close this album modal synchronously before opening the global playlist dialog. */
	function closeAndOpenPlaylist(items: QueueItem[]): void {
		if (items.length === 0) return;
		flushSync(() => handleClose());
		openGlobalPlaylistModal(items);
	}

	function addAllToPlaylist(): void {
		closeAndOpenPlaylist(buildAlbumQueueItems());
	}

	function addTrackToPlaylist(index: number): void {
		const queueItem = buildTrackQueueItem(index);
		if (!queueItem) return;
		closeAndOpenPlaylist([queueItem]);
	}

	function getBulkMenuItems(): MenuItem[] {
		return [
			...queueMenuItems(buildAlbumQueueItems, { all: true }),
			{ label: 'Add All to Playlist', icon: ListMusic, onclick: addAllToPlaylist }
		];
	}

	function getTrackContextMenuItems(index: number): MenuItem[] {
		const queueItem = buildTrackQueueItem(index);
		const hasQueueItem = queueItem !== null;
		return [
			...queueMenuItems(() => (queueItem ? [queueItem] : []), { disabled: !hasQueueItem }),
			{
				label: 'Add to Playlist',
				icon: ListMusic,
				onclick: () => addTrackToPlaylist(index),
				disabled: !hasQueueItem
			}
		];
	}

	function getTrackName(index: number): string {
		return remoteTracks[index]?.title ?? '';
	}

	function getTrackNumber(index: number): number {
		return remoteTracks[index]?.track_number ?? 0;
	}

	function getTrackDiscNumber(index: number): number {
		return normalizeDiscNumber(remoteTracks[index]?.disc_number);
	}

	function isTrackPlaying(trackNum: number, discNumber: number = 1): boolean {
		return (
			playerStore.nowPlaying?.albumId === (mbid ?? albumId) &&
			(playerStore.currentQueueItem?.discNumber ?? 1) === discNumber &&
			playerStore.currentQueueItem?.trackNumber === trackNum &&
			playerStore.isPlaying
		);
	}
</script>

{#snippet trackListBody()}
	{#if loadingTracks}
		<div
			class="flex flex-col gap-2.5 py-2"
			role="status"
			aria-busy="true"
			aria-label="Loading tracks"
		>
			{#each Array(6) as _, i (i)}
				<div class="flex items-center gap-3 py-1">
					<div class="skeleton skeleton-shimmer h-4 w-6 shrink-0"></div>
					<div class="skeleton skeleton-shimmer h-4 flex-1"></div>
					<div class="skeleton skeleton-shimmer h-4 w-10 shrink-0"></div>
				</div>
			{/each}
		</div>
	{:else if trackError}
		<div
			role="alert"
			class="sam-alert flex flex-wrap items-center justify-between gap-3 rounded-box border border-error/50 bg-error/10 p-3 text-sm text-base-content"
		>
			<span>{trackError}</span>
			<Button variant="outline" size="sm" onclick={() => void tracksQuery.refetch()}>
				Try again
			</Button>
		</div>
	{:else if trackCount > 0}
		<div class="divide-y divide-line">
			{#each { length: trackCount } as _, i (`track-${i}`)}
				{@const trackNum = getTrackNumber(i)}
				{@const discNum = getTrackDiscNumber(i)}
				{@const playing = isTrackPlaying(trackNum, discNum)}
				<div
					class="sam-row flex w-full items-center gap-2 px-1 py-0.5 transition-colors {playing
						? 'bg-selected'
						: 'hover:bg-neutral'}"
				>
					<button
						type="button"
						class="sam-track group/track flex min-w-0 flex-1 cursor-pointer items-center gap-3 rounded-lg px-1.5 py-2 text-left"
						onclick={() => playTrack(i)}
					>
						<span
							class="w-6 shrink-0 text-right font-mono text-sm tabular-nums {playing
								? 'text-primary'
								: 'text-muted'}"
						>
							{#if playing}
								<NowPlayingIndicator color="bg-primary" />
							{:else}
								{trackNum}
							{/if}
						</span>
						<span class="flex-1 truncate text-sm font-medium {playing ? 'text-primary' : ''}">
							{getTrackName(i)}
						</span>
						{#if remoteTracks[i]?.duration_secs}
							<span class="shrink-0 font-mono text-xs text-muted tabular-nums">
								{formatDurationSec(remoteTracks[i].duration_secs, '')}
							</span>
						{/if}
						<span class="text-primary">
							<Play
								class="sam-play h-4 w-4 shrink-0 fill-current transition-opacity {playing
									? 'opacity-100'
									: 'opacity-0 group-hover/track:opacity-100 [@media(hover:none)]:opacity-100'}"
								aria-hidden="true"
							/>
						</span>
					</button>
					<div class="sam-menu shrink-0">
						<ContextMenu
							items={getTrackContextMenuItems(i)}
							position="end"
							size="xs"
							label="More actions for {getTrackName(i)}"
						/>
					</div>
				</div>
			{/each}
		</div>
	{:else}
		<p class="py-6 text-center text-sm text-muted">No tracks found for this album.</p>
	{/if}
{/snippet}

{#if album}
	<Modal bind:open title={albumName} titleHref={albumHref} size="xl" closeButton {onclose}>
		<div class="flex gap-4 sm:gap-5">
			<div class="shrink-0">
				{#if canNavigate}
					<button
						type="button"
						onclick={goToAlbum}
						class="block cursor-pointer overflow-hidden rounded-lg border border-line transition-colors hover:border-edge"
						aria-label="Go to album"
					>
						<AlbumImage
							mbid={mbid ?? albumId}
							customUrl={coverUrl || null}
							alt={albumName}
							size="xl"
							requestSize={250}
							rounded="none"
							className="h-28 w-28 sm:h-36 sm:w-36"
						/>
					</button>
				{:else}
					<div class="overflow-hidden rounded-lg border border-line">
						<AlbumImage
							mbid={albumId}
							customUrl={coverUrl || null}
							alt={albumName}
							size="xl"
							requestSize={250}
							rounded="none"
							className="h-28 w-28 sm:h-36 sm:w-36"
						/>
					</div>
				{/if}
			</div>

			<div class="flex min-w-0 flex-1 flex-col justify-center">
				{#if canNavigateArtist}
					<button
						type="button"
						onclick={goToArtist}
						class="sam-artist cursor-pointer truncate text-left text-base text-muted transition-colors hover:text-primary"
					>
						{artistName}
					</button>
				{:else}
					<p class="truncate text-base text-muted">{artistName}</p>
				{/if}
				<div class="mt-2.5 flex flex-wrap items-center gap-2">
					{#if year}
						<span class="font-mono text-xs text-muted tabular-nums">{year}</span>
					{/if}
					<StatusChip tone={sourceBadge.tone} size="xs">{sourceBadge.label}</StatusChip>
					{#if !mbid && albumName}
						<StatusChip tone="info" size="xs">Search result</StatusChip>
					{/if}
				</div>
			</div>
		</div>

		{#if trackCount > 0}
			<div class="sam-actions mt-4 flex flex-wrap items-center gap-2">
				<Button variant="primary" size="sm" onclick={() => playAll(false)}>
					<Play class="size-4 fill-current" aria-hidden="true" />
					Play All
				</Button>
				<Button variant="outline" size="sm" icon={Shuffle} onclick={() => playAll(true)}>
					Shuffle
				</Button>
				{#if effectiveSource === 'jellyfin'}
					<Button
						variant="outline"
						size="sm"
						icon={Radio}
						loading={mixLoading}
						onclick={launchInstantMix}
					>
						Instant Mix
					</Button>
				{/if}
				<ContextMenu
					items={getBulkMenuItems()}
					position="end"
					size="sm"
					triggerVariant="neutral"
					label="More actions for {albumName}"
				/>
			</div>
		{/if}

		{#if hasAlbumInfo}
			<div class="sam-tabs mt-4 border-t border-line">
				<Tabs
					{tabs}
					selected={activeTab}
					onselect={(next) => (activeTab = next)}
					label="Album views"
					idPrefix="source-album-modal"
					look="caps"
					class="border-b border-line"
					panelClass="sam-panel overflow-y-auto pt-3"
				>
					{#if activeTab === 'tracks'}
						{@render trackListBody()}
					{:else}
						<MetadataPanel
							title={albumName}
							notes={infoQuery.data?.biography ?? ''}
							imageUrl={infoQuery.data?.image_url ?? ''}
							lastfmUrl={infoQuery.data?.lastfm_url ?? ''}
							musicbrainzId={infoQuery.data?.musicbrainz_id ?? ''}
							loading={infoQuery.isPending || (infoQuery.isFetching && !infoQuery.data)}
							error={infoError}
							onretry={() => void infoQuery.refetch()}
						/>
					{/if}
				</Tabs>
			</div>
		{:else}
			<div class="sam-panel mt-4 overflow-y-auto border-t border-line pt-3">
				{@render trackListBody()}
			</div>
		{/if}
	</Modal>
{/if}

<style>
	.sam-panel,
	.sam-tabs :global(.sam-panel) {
		max-height: 28rem;
	}

	.sam-row:focus-within :global(.sam-play) {
		opacity: 1;
	}

	@media (pointer: coarse) {
		.sam-artist {
			display: inline-flex;
			align-items: center;
			min-height: 2.75rem;
		}
		.sam-actions :global(.btn),
		.sam-alert :global(.btn) {
			--size: 2.75rem;
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
		.sam-track {
			min-height: 2.75rem;
		}
		.sam-menu :global(summary) {
			--size: 2.75rem;
			width: 2.75rem;
			height: 2.75rem;
		}
	}
</style>

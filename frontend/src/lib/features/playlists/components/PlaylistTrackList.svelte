<script lang="ts">
	import { tick } from 'svelte';
	import type { Component } from 'svelte';
	import type { PlaylistDetail, PlaylistTrack } from '$lib/api/playlists';
	import {
		createClearPlaylistAlbumMatchMutation,
		createRemovePlaylistTrackV3Mutation,
		createRemovePlaylistTracksV3Mutation,
		createReorderPlaylistTrackV3Mutation,
		createKeepSpotifyAlbumMutation,
		createRequestPlaylistMissingMutation,
		createRequestPlaylistSongMutation,
		createRequestPlaylistTracksMutation,
		createUpdatePlaylistTrackV3Mutation
	} from '$lib/features/playlists/queries/PlaylistV3Mutations.svelte';
	import {
		getPlaylistRequestStateQuery,
		type PlaylistRequestStateV3
	} from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import { ENTRY_CHIPS, pressMessage, trackPressMessage } from './requestStates';
	import { refusalMessage } from './syncStates';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { createUuid } from '$lib/utils/uuid';
	import { readonlySet } from '$lib/utils/collections';
	import { toPageTrack } from '$lib/features/playlists/queries/playlistV3Adapter';
	import {
		playlistRowSource,
		playlistTrackToQueueItem
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { isAlreadyInLibrary } from '$lib/api/errors';
	import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
	import { formatDurationSec, isValidMbid } from '$lib/utils/formatting';
	import {
		hasOpenModal,
		hasShortcutModifier,
		isTypingOrScopedTarget,
		resolveEventTarget
	} from '$lib/utils/keyboard';
	import { withBasePath } from '$lib/utils/basePath';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import TrackPlayCell from '$lib/media/TrackPlayCell.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import FavoriteHeart from '$lib/features/library/components/FavoriteHeart.svelte';
	import {
		cachedTrackRatings,
		createSetRatingMutation,
		warmTrackRatings
	} from '$lib/features/library/queries/ratings.svelte';
	import SourcePickerDropdown from '$lib/features/playlists/components/SourcePickerDropdown.svelte';
	import PlaylistSelectionBar from './PlaylistSelectionBar.svelte';
	import { createPlaylistTrackFavorites } from './playlistTrackFavorites.svelte';
	import { GripVertical } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import { trackMenuItems } from './playlistTrackMenu';
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import {
		createAddSongsToLibraryMutation,
		createAddToLibraryMutation
	} from '$lib/features/library/queries/LibraryPlaces.svelte';
	import VinylRecord from '$lib/ui/VinylRecord.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import VirtualRows, { type VirtualRange } from '$lib/ui/VirtualRows.svelte';
	import { SvelteSet } from 'svelte/reactivity';

	interface Props {
		playlist: PlaylistDetail;
		ontrackchange: () => void;
		onplaylistupdate?: (updated: PlaylistDetail) => void;
		onsourcechange?: () => void;
		onplaytrack?: (index: number) => void;
		readonly?: boolean;
		/** The owner or an editor: missing songs show what they wait for and can be asked for. */
		canRequest?: boolean;
		/** The owner: a song the sync moved can be put back on Spotify's album. */
		isOwner?: boolean;
	}

	let {
		playlist,
		ontrackchange,
		onplaylistupdate,
		onsourcechange,
		onplaytrack,
		readonly = false,
		canRequest = false,
		isOwner = false
	}: Props = $props();

	function updatePlaylist(
		patch: Partial<Pick<PlaylistDetail, 'tracks' | 'track_count' | 'total_duration'>>
	) {
		if (onplaylistupdate) {
			onplaylistupdate({ ...playlist, ...patch });
			return;
		}
		if (patch.tracks !== undefined) playlist.tracks = patch.tracks;
		if (patch.track_count !== undefined) playlist.track_count = patch.track_count;
		if (patch.total_duration !== undefined) playlist.total_duration = patch.total_duration;
	}

	// The banner polls this answer; the rows read the same one.
	const requestState = getPlaylistRequestStateQuery(
		() => playlist.id,
		() => canRequest,
		false
	);
	const pressMutation = createRequestPlaylistMissingMutation();
	const songMutation = createRequestPlaylistSongMutation();
	const tracksMutation = createRequestPlaylistTracksMutation();
	const keepMutation = createKeepSpotifyAlbumMutation();
	const clearAlbumMatchMutation = createClearPlaylistAlbumMatchMutation();
	const addAlbum = createAddToLibraryMutation();
	const addSongs = createAddSongsToLibraryMutation();

	type EntryState = PlaylistRequestStateV3['entries'][number];
	type PlaylistAlbumMatchModalComponent = Component<{
		playlistId: string;
		entryId: string;
		trackName: string;
		artistName: string;
		albumName?: string | null;
		spotifyAlbumId?: string | null;
		spotifyAlbumSongs?: number;
		spotifyAlbumCompilation?: boolean;
		spotifyAlbumOverride?: boolean;
		manualMatch?: boolean;
		onclose: () => void;
	}>;
	let MatchModal = $state.raw<PlaylistAlbumMatchModalComponent | null>(null);
	let matchTrack = $state.raw<PlaylistTrack | null>(null);
	let matchEntry = $state.raw<EntryState | null>(null);

	async function openAlbumMatch(track: PlaylistTrack) {
		const entry = entries.get(track.id);
		if (!entry) return;
		if (!MatchModal) {
			try {
				const mod = await import('./PlaylistAlbumMatchModal.svelte');
				MatchModal = mod.default;
			} catch (error) {
				toastStore.fromError(error, "Couldn't open the album picker");
				return;
			}
		}
		matchTrack = track;
		matchEntry = entry;
	}

	function closeAlbumMatch() {
		matchTrack = null;
		matchEntry = null;
	}

	async function clearAlbumMatch(track: PlaylistTrack) {
		try {
			await clearAlbumMatchMutation.mutateAsync({
				playlistId: playlist.id,
				entryId: track.id
			});
			toastStore.show({ message: 'Reset to automatic match.', type: 'success' });
		} catch (error) {
			requestFailed(error, "Couldn't reset the album match");
		}
	}
	// Keyed on the entry, so only the rows the server names carry a state.
	const entries = $derived(
		new Map((requestState.data?.entries ?? []).map((entry) => [entry.entry_id, entry]))
	);

	function requestFailed(error: unknown, fallback: string) {
		toastStore.fromError(error, fallback);
	}

	async function requestAlbum(track: PlaylistTrack) {
		try {
			const result = await pressMutation.mutateAsync({
				playlistId: playlist.id,
				idempotencyKey: createUuid(),
				entryId: track.id
			});
			toastStore.show({ message: pressMessage(result), type: 'success' });
		} catch (error) {
			requestFailed(error, "Couldn't ask for that album");
		}
	}

	async function keepSpotifyAlbum(track: PlaylistTrack) {
		try {
			await keepMutation.mutateAsync({ playlistId: playlist.id, entryId: track.id });
			toastStore.show({
				message: `${track.track_name} is back on Spotify's album.`,
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, "Couldn't move that song back", {
				message: refusalMessage(error)
			});
		}
	}

	async function requestSong(track: PlaylistTrack) {
		try {
			const result = await songMutation.mutateAsync({
				playlistId: playlist.id,
				entryId: track.id
			});
			toastStore.show({
				message:
					result.status === 'awaiting_approval'
						? `Asked for ${track.track_name}, waiting for approval.`
						: `Asked for ${track.track_name}.`,
				type: 'success'
			});
		} catch (error) {
			if (isAlreadyInLibrary(error)) toastStore.show({ message: error.message, type: 'info' });
			else requestFailed(error, "Couldn't ask for that song");
		}
	}

	let dragIndex = $state<number | null>(null);
	let dragOverIndex = $state<number | null>(null);
	let removingTrackIds = $state<Set<string>>(new Set());
	let liveMessage = $state('');
	let virtualList = $state<VirtualRows>();
	let range = $state<VirtualRange>({ start: 0, end: 0, top: 0 });
	const ROW_PITCH = 60;

	const visibleLocalIds = $derived.by(() => {
		const start = Math.max(0, range.start);
		const end = Math.min(playlist.tracks.length, range.end);
		const seen = readonlySet<string>();
		const ids: string[] = [];
		for (let idx = start; idx < end; idx++) {
			const id = playlist.tracks[idx]?.library_file_id;
			if (id && !seen.has(id)) {
				seen.add(id);
				ids.push(id);
			}
		}
		return ids;
	});
	const ratings = $derived(cachedTrackRatings(visibleLocalIds));
	$effect(() => {
		if (visibleLocalIds.length > 0) warmTrackRatings(visibleLocalIds);
	});
	const rate = createSetRatingMutation();
	const hasLocalTracks = $derived(playlist.tracks.some((t) => Boolean(t.library_file_id)));
	const favorites = createPlaylistTrackFavorites(() => hasLocalTracks);

	let reorderTimeout: ReturnType<typeof setTimeout> | null = null;
	let pendingReorderTrackId: string | null = null;
	let pendingReorderPosition: number | null = null;
	let preKeyboardTracks: PlaylistTrack[] | null = null;

	let selectedIds = new SvelteSet<string>();
	let lastClickedIndex = $state<number | null>(null);
	let bulkRemoving = $state(false);
	let selectionMode = $derived(selectedIds.size > 0);
	const selectedRequestableIds = $derived(
		canRequest
			? [...selectedIds].filter((id) => {
					const state = entries.get(id)?.state;
					return state === 'requestable' || state === 'album_in_library';
				})
			: []
	);

	async function requestSelectedTracks() {
		if (tracksMutation.isPending || selectedRequestableIds.length === 0) return;
		const entryIds = [...selectedRequestableIds];
		try {
			const result = await tracksMutation.mutateAsync({
				playlistId: playlist.id,
				idempotencyKey: createUuid(),
				entryIds
			});
			clearSelection();
			toastStore.show({ message: trackPressMessage(result), type: 'success' });
		} catch (error) {
			requestFailed(error, "Couldn't ask for those songs");
		}
	}

	const removeTrackMutation = createRemovePlaylistTrackV3Mutation();
	const removeTracksMutation = createRemovePlaylistTracksV3Mutation();
	const updateTrackMutation = createUpdatePlaylistTrackV3Mutation();
	const reorderTrackMutation = createReorderPlaylistTrackV3Mutation();

	function toggleTrackSelection(trackId: string, index: number, shiftKey: boolean) {
		if (shiftKey && lastClickedIndex !== null) {
			const from = Math.min(lastClickedIndex, index);
			const to = Math.max(lastClickedIndex, index);
			for (let j = from; j <= to; j++) {
				selectedIds.add(playlist.tracks[j].id);
			}
		} else if (selectedIds.has(trackId)) {
			selectedIds.delete(trackId);
		} else {
			selectedIds.add(trackId);
		}
		lastClickedIndex = index;
	}

	function toggleSelectAll() {
		if (selectedIds.size === playlist.tracks.length) {
			selectedIds.clear();
		} else {
			playlist.tracks.forEach((t) => selectedIds.add(t.id));
		}
	}

	function clearSelection() {
		selectedIds.clear();
		lastClickedIndex = null;
	}

	async function removeSelectedTracks() {
		if (bulkRemoving || selectedIds.size === 0) return;
		const ids = [...selectedIds];
		const count = ids.length;
		const prevTracks = [...playlist.tracks];
		const prevDuration = playlist.total_duration;
		const prevCount = playlist.track_count;

		bulkRemoving = true;
		const removedDuration = prevTracks
			.filter((t) => selectedIds.has(t.id))
			.reduce((sum, t) => sum + (t.duration ?? 0), 0);
		const nextTracks = playlist.tracks.filter((t) => !selectedIds.has(t.id));
		updatePlaylist({
			tracks: nextTracks,
			track_count: nextTracks.length,
			total_duration: Math.max(0, (playlist.total_duration ?? 0) - removedDuration)
		});
		clearSelection();

		try {
			await removeTracksMutation.mutateAsync({ id: playlist.id, trackIds: ids });
			toastStore.show({ message: `Removed ${count} track${count === 1 ? '' : 's'}`, type: 'info' });
			liveMessage = `${count} track${count === 1 ? '' : 's'} removed from playlist`;
			ontrackchange();
		} catch (error) {
			updatePlaylist({
				tracks: prevTracks,
				track_count: prevCount,
				total_duration: prevDuration
			});
			toastStore.fromError(error, "Couldn't remove those tracks");
		} finally {
			bulkRemoving = false;
		}
	}

	function handleWindowKeydown(e: KeyboardEvent) {
		if (!selectionMode) return;
		if (
			e.defaultPrevented ||
			hasShortcutModifier(e) ||
			hasOpenModal() ||
			isTypingOrScopedTarget(resolveEventTarget(e))
		) {
			return;
		}
		if (e.key === 'Delete' || e.key === 'Backspace') {
			e.preventDefault();
			void removeSelectedTracks();
		}
		if (e.key === 'Escape') {
			e.preventDefault();
			clearSelection();
		}
	}

	async function removeTrack(track: PlaylistTrack) {
		if (removingTrackIds.has(track.id)) return;
		const prevTracks = [...playlist.tracks];
		const prevDuration = playlist.total_duration;
		removingTrackIds.add(track.id);
		const nextTracks = playlist.tracks.filter((t) => t.id !== track.id);
		updatePlaylist({
			tracks: nextTracks,
			track_count: nextTracks.length,
			total_duration: Math.max(0, (playlist.total_duration ?? 0) - (track.duration ?? 0))
		});
		try {
			await removeTrackMutation.mutateAsync({ id: playlist.id, trackId: track.id });
			toastStore.show({ message: `Removed "${track.track_name}"`, type: 'info' });
			liveMessage = `${track.track_name} removed from playlist`;
			ontrackchange();
		} catch (error) {
			updatePlaylist({
				tracks: prevTracks,
				track_count: prevTracks.length,
				total_duration: prevDuration
			});
			toastStore.fromError(error, "Couldn't remove that track");
		} finally {
			removingTrackIds.delete(track.id);
		}
	}

	/** A row's song for the queue, as one from this playlist, or none once it has said it can't play. */
	function rowItems(track: PlaylistTrack): QueueItem[] {
		const item = playlistTrackToQueueItem(track);
		if (item) return [{ ...item, playedFrom: { kind: 'playlist', id: playlist.id } }];
		toastStore.show({ message: 'Track is not playable', type: 'error' });
		return [];
	}

	/** The sources the row's chip offers: only Local while its library file plays. */
	function chipSources(track: PlaylistTrack): string[] {
		if (track.library_file_id && playlistRowSource(track) === 'local') return ['local'];
		return track.available_sources ?? [track.source_type];
	}

	function patchTrack(trackId: string, patch: Partial<PlaylistTrack>) {
		if (onplaylistupdate) {
			updatePlaylist({
				tracks: playlist.tracks.map((t) => (t.id === trackId ? { ...t, ...patch } : t))
			});
			return;
		}
		const target = playlist.tracks.find((t) => t.id === trackId);
		if (target) Object.assign(target, patch);
	}

	async function handleSourceChange(track: PlaylistTrack, newSourceType: string) {
		const prevSource = track.source_type;
		const prevSourceId = track.track_source_id;
		const prevFormat = track.format;
		patchTrack(track.id, { source_type: newSourceType });
		try {
			const retargeted = await updateTrackMutation.mutateAsync({
				id: playlist.id,
				trackId: track.id,
				sourceType: newSourceType
			});
			const updated = toPageTrack(retargeted);
			const patch: Partial<PlaylistTrack> = {
				track_source_id: updated.track_source_id,
				source_type: updated.source_type,
				format: updated.format,
				recording_mbid: updated.recording_mbid
			};
			if (updated.available_sources) {
				patch.available_sources = updated.available_sources;
			}
			patchTrack(track.id, patch);
			if (updated.track_source_id) {
				playerStore.updateQueueItemByPlaylistTrackId(
					track.id,
					updated.source_type as SourceType,
					updated.track_source_id,
					updated.format ?? undefined,
					updated.plex_rating_key ?? undefined
				);
			}
			onsourcechange?.();
		} catch (error) {
			patchTrack(track.id, {
				source_type: prevSource,
				track_source_id: prevSourceId,
				format: prevFormat
			});
			toastStore.fromError(error, "Couldn't switch the source");
		}
	}

	function handleDragStart(e: DragEvent, index: number) {
		if (e.dataTransfer) {
			e.dataTransfer.effectAllowed = 'move';
			e.dataTransfer.setData('text/plain', String(index));
		}
		dragIndex = index;
	}

	function handleDragOver(e: DragEvent, index: number) {
		e.preventDefault();
		dragOverIndex = index;
	}

	function handleDragLeave() {
		dragOverIndex = null;
	}

	async function handleDrop(e: DragEvent, toIndex: number) {
		e.preventDefault();
		if (dragIndex === null || dragIndex === toIndex) {
			dragIndex = null;
			dragOverIndex = null;
			return;
		}

		const fromIndex = dragIndex;
		const track = playlist.tracks[fromIndex];
		const prevTracks = [...playlist.tracks];

		const newTracks = [...playlist.tracks];
		newTracks.splice(fromIndex, 1);
		newTracks.splice(toIndex, 0, track);
		updatePlaylist({ tracks: newTracks });

		dragIndex = null;
		dragOverIndex = null;

		try {
			await reorderTrackMutation.mutateAsync({
				id: playlist.id,
				trackId: track.id,
				newPosition: toIndex
			});
			liveMessage = `Track moved to position ${toIndex + 1}`;
		} catch (error) {
			updatePlaylist({ tracks: prevTracks });
			toastStore.fromError(error, "Couldn't reorder that track");
		}
	}

	function handleDragEnd() {
		dragIndex = null;
		dragOverIndex = null;
	}

	async function handleTrackKeydown(e: KeyboardEvent, index: number) {
		let newIndex: number | null = null;
		if (e.key === 'ArrowUp' && index > 0) {
			e.preventDefault();
			e.stopPropagation();
			newIndex = index - 1;
		} else if (e.key === 'ArrowDown' && index < playlist.tracks.length - 1) {
			e.preventDefault();
			e.stopPropagation();
			newIndex = index + 1;
		}
		if (newIndex === null) return;

		const track = playlist.tracks[index];

		if (preKeyboardTracks === null) {
			preKeyboardTracks = [...playlist.tracks];
		}

		const newTracks = [...playlist.tracks];
		newTracks.splice(index, 1);
		newTracks.splice(newIndex, 0, track);
		updatePlaylist({ tracks: newTracks });

		const movedTo = newIndex;
		tick().then(() => {
			const row = document.querySelector<HTMLElement>(`[data-track-index="${movedTo}"]`);
			const rect = row?.getBoundingClientRect();
			if (!rect || rect.top < 80 || rect.bottom > window.innerHeight) {
				virtualList?.scrollToIndex(movedTo);
			}
			tick().then(() => {
				const handle = document.querySelector<HTMLElement>(
					`[data-track-index="${movedTo}"] [aria-label="Drag to reorder"]`
				);
				handle?.focus();
			});
		});

		liveMessage = `Track moved to position ${newIndex + 1}`;
		pendingReorderTrackId = track.id;
		pendingReorderPosition = newIndex;

		if (reorderTimeout) clearTimeout(reorderTimeout);
		reorderTimeout = setTimeout(async () => {
			const savedTracks = preKeyboardTracks;
			const trackId = pendingReorderTrackId!;
			const position = pendingReorderPosition!;
			preKeyboardTracks = null;
			pendingReorderTrackId = null;
			pendingReorderPosition = null;
			reorderTimeout = null;
			try {
				await reorderTrackMutation.mutateAsync({
					id: playlist.id,
					trackId,
					newPosition: position
				});
			} catch (error) {
				if (savedTracks) updatePlaylist({ tracks: savedTracks });
				toastStore.fromError(error, "Couldn't reorder that track");
			}
		}, 400);
	}

	const integrations = useIntegrationStatus();

	function getTrackMenuItems(track: PlaylistTrack): MenuItem[] {
		return trackMenuItems({
			track,
			entry: entries.get(track.id),
			isOwner,
			readonly,
			soundAnalysis: integrations.current.sound_analysis,
			isFavorite: (localTrackId) => favorites.isFavorite(localTrackId),
			toggleFavorite: (localTrackId, favorited) => favorites.toggle(localTrackId, favorited),
			addAlbum: (albumId) => addAlbum.mutate([albumId]),
			addSong: (songId) => addSongs.mutate([songId]),
			requestAlbum: (target) => void requestAlbum(target),
			requestSong: (target) => void requestSong(target),
			openAlbumMatch: (target) => void openAlbumMatch(target),
			clearAlbumMatch: (target) => void clearAlbumMatch(target),
			keepSpotifyAlbum: (target) => void keepSpotifyAlbum(target),
			removeTrack: (target) => void removeTrack(target),
			rowItems
		});
	}

	export function clearReorderState() {
		if (reorderTimeout) {
			clearTimeout(reorderTimeout);
			reorderTimeout = null;
		}
		preKeyboardTracks = null;
		pendingReorderTrackId = null;
		pendingReorderPosition = null;
	}

	export function clearSelectionState() {
		clearSelection();
	}
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if playlist.tracks.length === 0}
	<PaperPanel>
		<div class="flex flex-col items-center gap-2 px-6 pt-8 pb-12 text-center">
			<VinylRecord label class="mb-3 w-36" />
			<h2 class="text-2xl text-paper-content sm:text-3xl">This playlist is empty</h2>
			<p class="text-sm text-muted">Add tracks from album pages using the context menu</p>
		</div>
	</PaperPanel>
{:else}
	<PaperPanel>
		{#snippet head()}
			<div class="pl-row pl-row--head">
				{#if !readonly}
					<span class="pl-row__grip" aria-hidden="true"></span>
					<span class="pl-row__check">
						{#if playlist.tracks.length > 1}
							<input
								type="checkbox"
								class="checkbox checkbox-sm"
								title="Select all"
								aria-label="Select all"
								checked={selectedIds.size === playlist.tracks.length}
								indeterminate={selectedIds.size > 0 && selectedIds.size < playlist.tracks.length}
								onchange={toggleSelectAll}
							/>
						{/if}
					</span>
				{/if}
				<span class="pl-row__num">#</span>
				<span class="pl-row__cover" aria-hidden="true"></span>
				<span class="pl-row__title">Title</span>
				<span class="pl-row__album">Album</span>
				{#if hasLocalTracks}
					<span class="pl-row__marks" aria-hidden="true"></span>
				{/if}
				<span class="pl-row__time">Duration</span>
				<span class="pl-row__menu" aria-hidden="true"></span>
			</div>
		{/snippet}
		{#key playlist.id}
			<VirtualRows
				bind:this={virtualList}
				count={playlist.tracks.length}
				pitch={ROW_PITCH}
				label="Playlist tracks"
				class="divide-y divide-paper-border"
				onrange={(next) => (range = next)}
			>
				{#snippet item(i)}
					{@const track = playlist.tracks[i]}
					{#if track}
						{@const isCurrentTrack =
							Boolean(playerStore.nowPlaying) &&
							(playerStore.currentQueueItem?.playlistTrackId
								? playerStore.currentQueueItem.playlistTrackId === track.id
								: playerStore.currentQueueItem?.trackSourceId === track.track_source_id &&
									playerStore.currentQueueItem?.sourceType === track.source_type)}
						{@const isCurrentlyPlaying = isCurrentTrack && playerStore.isPlaying}
						{@const isCurrentlyPaused = isCurrentTrack && !playerStore.isPlaying}
						{@const albumLinked = isValidMbid(track.album_id)}
						{@const entry = entries.get(track.id)}
						{@const chip = entry ? ENTRY_CHIPS[entry.state] : null}
						{@const waits = track.place === 'waiting'}
						<div
							data-track-index={i}
							class="pl-row group {selectedIds.has(track.id)
								? 'pl-row--selected'
								: isCurrentTrack
									? 'pl-row--playing'
									: ''}"
							class:opacity-50={dragIndex === i}
							class:pl-row--drop={dragOverIndex === i && dragIndex !== null && dragIndex !== i}
							class:pl-row--waiting={waits}
							draggable={!selectionMode && !readonly}
							ondragstart={(e) => handleDragStart(e, i)}
							ondragover={(e) => handleDragOver(e, i)}
							ondragleave={handleDragLeave}
							ondrop={(e) => void handleDrop(e, i)}
							ondragend={handleDragEnd}
							role="cell"
							tabindex={-1}
							aria-roledescription="sortable"
						>
							{#if !readonly}
								<button
									type="button"
									class="pl-row__grip cursor-grab touch-none transition-opacity active:cursor-grabbing {selectionMode
										? 'pointer-events-none opacity-0'
										: 'pl-reveal'}"
									aria-label="Drag to reorder"
									onkeydown={(e) => void handleTrackKeydown(e, i)}
									tabindex={selectionMode ? -1 : 0}
									aria-hidden={selectionMode ? 'true' : undefined}
								>
									<GripVertical class="size-4" />
								</button>

								<span class="pl-row__check">
									<input
										type="checkbox"
										class="checkbox checkbox-sm transition-opacity {selectionMode
											? ''
											: 'pl-reveal'}"
										checked={selectedIds.has(track.id)}
										onclick={(e: MouseEvent) => {
											e.stopPropagation();
											toggleTrackSelection(track.id, i, e.shiftKey);
										}}
										aria-label="Select {track.track_name}"
									/>
								</span>
							{/if}

							<TrackPlayCell
								index={i + 1}
								playing={isCurrentlyPlaying}
								paused={isCurrentlyPaused}
								playable={!waits}
								disabledButton={waits}
								disabledLabel="Can't play yet"
								label={`Play ${track.track_name}`}
								pauseLabel={`Pause ${track.track_name}`}
								onclick={() => (isCurrentTrack ? playerStore.togglePlay() : onplaytrack?.(i))}
							/>

							<AlbumImage
								customUrl={track.cover_url ?? null}
								alt=""
								size="full"
								requestSize={250}
								rounded="sm"
								className="pl-row__art size-10 shrink-0"
							/>

							<span class="pl-row__title">
								{#if albumLinked}
									<a href={withBasePath(`/album/${track.album_id}`)} class="pl-row__name">
										{track.track_name}
									</a>
								{:else}
									<span class="pl-row__name">{track.track_name}</span>
								{/if}
								{#if waits}
									<StatusChip look="waiting" class="self-start">Waiting for approval</StatusChip>
								{:else if chip || entry?.manual_match || (isOwner && entry?.state === 'no_album_yet')}
									<span class="flex flex-wrap items-center gap-1.5 self-start">
										{#if chip}
											<StatusChip tone={chip.tone} size="xs">
												{chip.label}
											</StatusChip>
										{/if}
										{#if entry?.manual_match}
											<StatusChip tone="neutral" size="xs">
												{isOwner ? 'Matched by you' : 'Matched manually'}
											</StatusChip>
										{/if}
										{#if isOwner && entry?.state === 'no_album_yet'}
											<Button
												variant="outline"
												size="xs"
												onclick={() => void openAlbumMatch(track)}
											>
												Match album
											</Button>
										{/if}
									</span>
								{/if}
								<span class="pl-row__sub">
									{#if track.artist_id}
										<a href={withBasePath(`/artist/${track.artist_id}`)} class="hover:underline">
											{track.artist_name}
										</a>
									{:else}
										{track.artist_name}
									{/if}
									{#if track.album_name}
										<span class="md:hidden">
											<span aria-hidden="true"> · </span>
											{#if albumLinked}
												<a href={withBasePath(`/album/${track.album_id}`)} class="hover:underline">
													{track.album_name}
												</a>
											{:else}
												{track.album_name}
											{/if}
										</span>
									{/if}
								</span>
								{#if track.place === 'on_server'}
									<PlaceMark place="on_server" quiet class="md:hidden" />
								{/if}
								{#if entry?.listed_on}
									<span class="pl-row__listed pl-row__listed--phone">
										Spotify lists it on {entry.listed_on}
									</span>
								{/if}
							</span>

							{#if !readonly}
								<span class="pl-row__source">
									<!-- A song with no source yet has none to show or switch. -->
									{#if track.source_type}
										<SourcePickerDropdown
											currentSource={playlistRowSource(track) ?? track.source_type}
											availableSources={chipSources(track)}
											onchange={(src) => void handleSourceChange(track, src)}
										/>
									{/if}
								</span>
							{/if}

							<span class="pl-row__album">
								{#if track.album_name}
									{#if albumLinked}
										<a href={withBasePath(`/album/${track.album_id}`)} class="hover:underline">
											{track.album_name}
										</a>
									{:else}
										{track.album_name}
									{/if}
								{/if}
								{#if track.place === 'on_server'}
									<PlaceMark place="on_server" quiet />
								{/if}
								{#if entry?.listed_on}
									<span class="pl-row__listed">Spotify lists it on {entry.listed_on}</span>
								{/if}
							</span>

							{#if hasLocalTracks}
								<span
									class="pl-row__marks"
									role="presentation"
									draggable="true"
									ondragstart={(e) => {
										e.preventDefault();
										e.stopPropagation();
									}}
								>
									{#if track.library_file_id && !waits}
										{@const localId = track.library_file_id}
										<RatingStars
											quiet
											value={ratings.get(localId) ?? 0}
											label={track.track_name}
											onchange={(rating) => rate.mutate({ kind: 'track', itemId: localId, rating })}
										/>
										<FavoriteHeart
											quiet
											favorite={favorites.isFavorite(localId)}
											onchange={(favorited) => favorites.toggle(localId, favorited)}
										/>
									{/if}
								</span>
							{/if}

							<span class="pl-row__time">{formatDurationSec(track.duration)}</span>

							<span class="pl-row__menu">
								<ContextMenu
									items={getTrackMenuItems(track)}
									position="end"
									size="xs"
									label="More actions for {track.track_name}"
								/>
							</span>
						</div>
					{/if}
				{/snippet}
			</VirtualRows>
		{/key}
	</PaperPanel>

	{#if selectionMode}
		<PlaylistSelectionBar
			selectedCount={selectedIds.size}
			requestableCount={selectedRequestableIds.length}
			{canRequest}
			requesting={tracksMutation.isPending}
			removing={bulkRemoving}
			onrequest={() => void requestSelectedTracks()}
			onclear={clearSelection}
			onremove={() => void removeSelectedTracks()}
		/>
	{/if}
{/if}

{#if matchTrack && matchEntry && MatchModal}
	<MatchModal
		playlistId={playlist.id}
		entryId={matchTrack.id}
		trackName={matchTrack.track_name}
		artistName={matchTrack.artist_name}
		albumName={matchTrack.album_name}
		spotifyAlbumId={matchEntry.spotify_album_id}
		spotifyAlbumSongs={matchEntry.spotify_album_songs ?? 0}
		spotifyAlbumCompilation={matchEntry.spotify_album_compilation ?? false}
		spotifyAlbumOverride={matchEntry.spotify_album_override ?? false}
		manualMatch={matchEntry.manual_match ?? false}
		onclose={closeAlbumMatch}
	/>
{/if}

<div class="sr-only" aria-live="polite" role="status">{liveMessage}</div>

<style>
	.pl-row {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-height: 3.75rem;
		padding: 0.5rem 0.75rem;
		transition: background-color 150ms;
	}
	.pl-row:not(.pl-row--head):hover {
		background-color: color-mix(in oklab, var(--dn-paper-content) 5%, transparent);
	}
	.pl-row:not(.pl-row--head):is(:hover, :focus-within) {
		--dn-quiet-ink: currentColor;
	}
	.pl-row--playing,
	.pl-row--playing:not(.pl-row--head):hover {
		background-color: var(--dn-selected);
	}
	.pl-row--selected,
	.pl-row--selected:not(.pl-row--head):hover {
		background-color: color-mix(in oklab, var(--color-primary) 12%, transparent);
	}
	.pl-row--drop {
		box-shadow: inset 0 2px 0 var(--color-primary);
	}

	.pl-row--head {
		min-height: 2.75rem;
		padding-block: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.16em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	.pl-row__grip {
		display: grid;
		flex: none;
		place-items: center;
		width: 1.25rem;
		color: color-mix(in oklab, var(--dn-paper-content) 50%, transparent);
	}
	.pl-row__check {
		display: grid;
		flex: none;
		place-items: center;
		width: 1.25rem;
	}
	/* the owner's handle and tick show on a pointed or focused row; a touch
	   screen, with no hover, always shows them */
	@media (hover: hover) {
		.pl-row :global(.pl-reveal) {
			opacity: 0;
		}
		.pl-row:hover :global(.pl-reveal),
		.pl-row :global(.pl-reveal:focus-visible) {
			opacity: 1;
		}
	}

	.pl-row__num {
		display: grid;
		flex: none;
		place-items: center;
		width: 2rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	@media (pointer: coarse) {
		.pl-row__num {
			min-width: 2.75rem;
		}
	}

	.pl-row--head .pl-row__cover {
		width: 2.5rem;
		flex: none;
	}

	.pl-row__title {
		display: flex;
		min-width: 0;
		flex: 1 1 0;
		flex-direction: column;
		gap: 0.125rem;
	}
	.pl-row__name {
		overflow: hidden;
		font-size: 0.9375rem;
		font-weight: 650;
		line-height: 1.3;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	a.pl-row__name:hover {
		text-decoration: underline;
	}
	/* a song waiting for approval: muted ink, never faded */
	.pl-row--waiting :is(.pl-row__name, .pl-row__album) {
		color: var(--dn-muted);
	}
	.pl-row--playing .pl-row__name {
		color: var(--color-primary);
	}
	.pl-row__sub {
		overflow: hidden;
		font-size: 0.8125rem;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--dn-muted);
	}

	.pl-row__album {
		display: none;
		min-width: 0;
		flex: 0 1 28%;
		overflow: hidden;
		font-size: 0.875rem;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--dn-muted);
	}
	@media (min-width: 768px) {
		.pl-row__album {
			display: block;
		}
	}
	/* where Spotify files a song the sync asks for on the artist's own album */
	.pl-row__listed {
		display: block;
		overflow: hidden;
		font-size: 0.75rem;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--dn-muted);
	}
	@media (min-width: 768px) {
		.pl-row__listed--phone {
			display: none;
		}
	}

	/* the source column keeps one width, so the album column lines up */
	.pl-row__source {
		display: flex;
		flex: none;
		justify-content: flex-end;
		min-width: 6.5rem;
	}

	.pl-row__marks {
		display: flex;
		flex: none;
		align-items: center;
		justify-content: flex-end;
		width: 9.25rem;
	}

	.pl-row__time {
		flex: none;
		width: 4.25rem;
		font-family: var(--font-mono);
		font-size: 0.875rem;
		font-variant-numeric: tabular-nums;
		text-align: right;
	}
	.pl-row--head :is(.pl-row__time, .pl-row__album) {
		font-size: 0.6875rem;
		color: var(--dn-muted);
	}

	.pl-row__menu {
		display: grid;
		flex: none;
		place-items: center;
		width: 1.75rem;
	}
	@media (pointer: coarse) {
		.pl-row__menu {
			min-width: 2.75rem;
		}
		.pl-row__menu :global(summary) {
			width: 2.75rem;
			height: 2.75rem;
		}
	}

	/* A phone keeps the number, the title, the duration and the menu: the
	   cover, the handle (touch screens cannot drag), inline marks (heart sits in
	   the row menu) and a source with nothing to choose give the title their room. */
	@media (max-width: 639px) {
		.pl-row :global(.pl-row__art),
		.pl-row--head .pl-row__cover,
		.pl-row__grip,
		.pl-row__marks {
			display: none;
		}
		.pl-row__source:not(:has(button)) {
			display: none;
		}
	}

	@media (max-width: 479px) {
		.pl-row {
			gap: 0.5rem;
			padding-inline: 0.5rem;
		}
		.pl-row__time {
			width: auto;
		}
		.pl-row__source {
			min-width: 0;
		}
		.pl-row--head .pl-row__time {
			width: 3rem;
		}
	}
</style>

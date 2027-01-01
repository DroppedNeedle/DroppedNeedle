<script lang="ts">
	import { goto } from '$app/navigation';
	import { onDestroy, tick, untrack } from 'svelte';
	import type { PlaylistDetail } from '$lib/api/playlists';
	import {
		playlistTrackToQueueItem,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { toastStore } from '$lib/stores/toast';
	import {
		getPlaylistDetailV3Query,
		getPlaylistSourcesV3Query,
		type PlaylistDetailV3
	} from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import {
		createDeletePlaylistV3Mutation,
		createLeavePlaylistV3Mutation,
		forgetPlaylistSources
	} from '$lib/features/playlists/queries/PlaylistV3Mutations.svelte';
	import {
		privatePlaylistLine,
		privatePlaylistStub,
		toPageDetail
	} from '$lib/features/playlists/queries/playlistV3Adapter';
	import { readonlySet } from '$lib/utils/collections';
	import { withBasePath } from '$lib/utils/basePath';
	import { Music, Lock, LogOut } from 'lucide-svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import type { PageData } from './$types';
	import PlaylistHeader from '$lib/features/playlists/components/PlaylistHeader.svelte';
	import PlaylistTrackList from '$lib/features/playlists/components/PlaylistTrackList.svelte';
	import PlaylistSuggestedSongs from '$lib/features/playlists/components/PlaylistSuggestedSongs.svelte';
	import DeletePlaylistModal from '$lib/features/playlists/components/DeletePlaylistModal.svelte';
	import SharePlaylistModal from '$lib/features/playlists/components/SharePlaylistModal.svelte';
	import PlaylistNotice from '$lib/features/playlists/components/PlaylistNotice.svelte';
	import PlaylistRequestBanner from '$lib/features/playlists/components/PlaylistRequestBanner.svelte';
	import PlaylistSyncBand from '$lib/features/playlists/components/PlaylistSyncBand.svelte';
	import RotationBand from '$lib/features/playlists/components/RotationBand.svelte';

	let { data }: { data: PageData } = $props();

	let emptySourcesDroppedFor = $state<string | null>(null);
	let visitStartedAt = $state(Date.now());
	let lastPlaylistId = untrack(() => data.playlistId);
	let lastCheckedEmptyKey = '';

	// Run before TanStack Query's $effect.pre observers so visitStartedAt and
	// emptySourcesDroppedFor reset before a new playlist's resolve-sources starts.
	$effect.pre(() => {
		const currentId = data.playlistId;
		if (currentId === lastPlaylistId) return;
		lastPlaylistId = currentId;
		emptySourcesDroppedFor = null;
		lastCheckedEmptyKey = '';
		visitStartedAt = Date.now();
	});

	const detailQuery = getPlaylistDetailV3Query(
		() => data.playlistId,
		() => true
	);
	// Resolve playable sources in parallel with the playlist detail read instead of
	// waiting a full RTT behind detailQuery (and never re-fetch detail afterwards).
	const sourcesQuery = getPlaylistSourcesV3Query(
		() => data.playlistId,
		() => !detailQuery.isError && emptySourcesDroppedFor !== data.playlistId
	);
	const leaveMutation = createLeavePlaylistV3Mutation();
	const deleteMutation = createDeletePlaylistV3Mutation();

	// Optimistic override from child edits (rename, cover, reorder, remove), scoped
	// to the detail snapshot it started from so fresh server data supersedes it cleanly.
	let playlistOverride = $state.raw<{ base: PlaylistDetailV3; detail: PlaylistDetail } | null>(
		null
	);
	let deleting = $state(false);

	let deleteModal = $state<ReturnType<typeof DeletePlaylistModal> | null>(null);
	let shareModal = $state<ReturnType<typeof SharePlaylistModal> | null>(null);
	let leaveOpen = $state(false);
	let trackList = $state<ReturnType<typeof PlaylistTrackList> | null>(null);
	let header = $state<ReturnType<typeof PlaylistHeader> | null>(null);

	let loading = $derived(detailQuery.isLoading);
	let locked = $derived(privatePlaylistStub(detailQuery.error));
	let loadError = $derived.by(() => {
		if (!detailQuery.isError) return null;
		const msg = detailQuery.error instanceof Error ? detailQuery.error.message : '';
		return /404|not found/i.test(msg) ? 'Playlist not found' : "Couldn't load this playlist";
	});

	const baseDetail = $derived(detailQuery.data ? toPageDetail(detailQuery.data) : null);
	const effectiveBase = $derived(
		playlistOverride && playlistOverride.base === detailQuery.data
			? playlistOverride.detail
			: baseDetail
	);
	const playlist = $derived.by<PlaylistDetail | null>(() => {
		if (!effectiveBase) return null;
		const sources = sourcesQuery.data;
		if (!sources) return effectiveBase;
		// Only cached sources from an earlier visit act as gap-fillers; a fresh
		// parallel resolve from this visit may finish before detailQuery and still
		// carries newly healed sources.
		const onlyMissing =
			sourcesQuery.dataUpdatedAt > 0 &&
			sourcesQuery.dataUpdatedAt < visitStartedAt &&
			sourcesQuery.dataUpdatedAt < detailQuery.dataUpdatedAt;
		let changed = false;
		const mergedTracks = effectiveBase.tracks.map((track) => {
			const resolved = sources[track.id];
			if (!resolved || resolved.length === 0) return track;
			if (onlyMissing) {
				const hasLive =
					(track.available_sources && track.available_sources.length > 0) ||
					Boolean(track.library_file_id);
				if (hasLive) return track;
			}
			if (
				track.available_sources &&
				track.available_sources.length === resolved.length &&
				track.available_sources.every((s, i) => s === resolved[i])
			) {
				return track;
			}
			changed = true;
			return { ...track, available_sources: resolved };
		});
		return changed ? { ...effectiveBase, tracks: mergedTracks } : effectiveBase;
	});

	let isOwner = $derived(playlist?.is_owner ?? false);
	let canDelete = $derived(playlist?.can_delete ?? false);

	// The owner and editors see what missing songs wait for and ask for them.
	let canRequest = $derived(isOwner || (playlist?.can_edit ?? false));

	function hasUsableSourcesForPlaylist(
		sources: Record<string, string[]>,
		trackIds: ReadonlySet<string>
	): boolean {
		for (const [id, value] of Object.entries(sources)) {
			if (trackIds.has(id) && Array.isArray(value) && value.length > 0) return true;
		}
		return false;
	}

	async function forgetSources(playlistId: string) {
		try {
			await forgetPlaylistSources(playlistId);
		} catch {
			// the kept answer only goes stale on its own later
		}
	}

	let lastSyncedData: PlaylistDetailV3 | undefined;
	$effect(() => {
		const d = detailQuery.data;
		if (d === lastSyncedData) return;
		lastSyncedData = d;
		untrack(() => {
			trackList?.clearReorderState();
			header?.cleanupPreview();
		});
	});

	$effect(() => {
		const detail = detailQuery.data;
		const sources = sourcesQuery.data;
		if (!detail || !sources || detail.id !== data.playlistId || sourcesQuery.isFetching) return;
		const checkKey = `${detail.id}:${sourcesQuery.dataUpdatedAt}`;
		if (checkKey === lastCheckedEmptyKey) return;
		lastCheckedEmptyKey = checkKey;
		const ids = readonlySet(detail.tracks.map((t) => t.id));
		if (!hasUsableSourcesForPlaylist(sources, ids)) {
			// Nothing usable is never fresh: disable this visit's observer before dropping
			// the cache entry so the next visit asks again without re-firing immediately.
			emptySourcesDroppedFor = detail.id;
			void tick().then(() => forgetSources(detail.id));
		}
	});

	function playAll() {
		if (!playlist || playlist.tracks.length === 0) return;
		const items = playlist.tracks
			.map(playlistTrackToQueueItem)
			.filter((item): item is NonNullable<typeof item> => item !== null);
		if (items.length === 0) {
			toastStore.show({ message: 'Nothing here can be played right now', type: 'info' });
			return;
		}
		playerStore.playQueue(withPlayedFrom(items, { kind: 'playlist', id: playlist.id }), 0, false);
	}

	function shuffleAll() {
		if (!playlist || playlist.tracks.length < 2) return;
		const items = playlist.tracks
			.map(playlistTrackToQueueItem)
			.filter((item): item is NonNullable<typeof item> => item !== null);
		if (items.length === 0) {
			toastStore.show({ message: 'Nothing here can be played right now', type: 'info' });
			return;
		}
		playerStore.playQueue(withPlayedFrom(items, { kind: 'playlist', id: playlist.id }), 0, true);
	}

	function playFromTrack(index: number) {
		if (!playlist || playlist.tracks.length === 0) return;
		const rowItems = playlist.tracks.map(playlistTrackToQueueItem);
		if (!rowItems[index]) {
			toastStore.show({ message: 'Track is not playable', type: 'error' });
			return;
		}
		const items = rowItems.filter((item): item is NonNullable<typeof item> => item !== null);
		// Rows with no file are not queued, so count only the playable rows above this one.
		const startIndex = rowItems.slice(0, index).filter((item) => item !== null).length;
		playerStore.playQueue(
			withPlayedFrom(items, { kind: 'playlist', id: playlist.id }),
			startIndex,
			false
		);
	}

	function handleSourceChange() {
		if (!playlist) return;
		if (emptySourcesDroppedFor === playlist.id) emptySourcesDroppedFor = null;
		lastCheckedEmptyKey = '';
		visitStartedAt = Date.now();
		void forgetSources(playlist.id);
	}

	function handlePlaylistUpdate(updatedPlaylist: PlaylistDetail) {
		if (detailQuery.data) {
			playlistOverride = { base: detailQuery.data, detail: updatedPlaylist };
		}
	}

	// A failure throws, so the dialog stays open and shows it.
	async function leave() {
		if (!playlist) return;
		await leaveMutation.mutateAsync(playlist.id);
		toastStore.show({ message: 'You left the playlist', type: 'success' });
		await goto(withBasePath('/playlists'));
	}

	async function confirmDelete() {
		if (!playlist || deleting) return;
		deleting = true;
		try {
			await deleteMutation.mutateAsync(playlist.id);
			toastStore.show({ message: 'Playlist deleted', type: 'success' });
			await goto(withBasePath('/playlists'));
		} catch (error) {
			toastStore.fromError(error, "Couldn't delete the playlist");
		} finally {
			deleting = false;
		}
	}

	onDestroy(() => {
		trackList?.clearReorderState();
		header?.cleanupPreview();
	});
</script>

<svelte:head>
	<title>{locked ? 'Private playlist' : (playlist?.name ?? 'Playlist')} - DroppedNeedle</title>
</svelte:head>

<div class="w-full">
	{#if loading}
		<div class="mx-auto max-w-7xl space-y-8 px-4 py-5 sm:px-6 lg:px-8" aria-busy="true">
			<div class="skeleton size-12 rounded-full"></div>
			<div class="flex flex-col gap-8 md:flex-row md:items-center">
				<div class="skeleton aspect-square w-full max-w-72 shrink-0 rounded-md lg:max-w-80"></div>
				<div class="flex flex-1 flex-col gap-4">
					<div class="skeleton h-16 w-3/4"></div>
					<div class="skeleton h-4 w-48"></div>
					<div class="skeleton h-4 w-64"></div>
					<div class="mt-4 flex gap-3">
						<div class="skeleton h-12 w-36"></div>
						<div class="skeleton h-12 w-32"></div>
					</div>
				</div>
			</div>
			<div class="space-y-2">
				{#each Array(4) as _, i (`loading-track-${i}`)}
					<div class="skeleton h-14 w-full"></div>
				{/each}
			</div>
		</div>
	{:else if locked}
		<PlaylistNotice icon={Lock} title="Private playlist" message={privatePlaylistLine(locked)} />
	{:else if loadError}
		<PlaylistNotice
			icon={Music}
			title="Couldn't load this playlist"
			message={loadError}
			onretry={() => void detailQuery.refetch()}
		/>
	{:else if !playlist}
		<PlaylistNotice icon={Music} title="Playlist not found" />
	{:else}
		<PlaylistHeader
			bind:this={header}
			{playlist}
			canEdit={isOwner && !playlist.rotation}
			{canDelete}
			onplayall={playAll}
			onshuffleall={shuffleAll}
			ondeleteclick={() => deleteModal?.showModal()}
			onplaylistupdate={handlePlaylistUpdate}
			onshare={() => shareModal?.showModal()}
			onleave={() => (leaveOpen = true)}
		/>

		<div class="mx-auto max-w-7xl space-y-6 px-4 pb-10 sm:px-6 lg:px-8">
			{#if playlist.rotation && isOwner}
				<RotationBand playlistId={playlist.id} rotation={playlist.rotation} />
			{:else if canRequest}
				<PlaylistSyncBand playlistId={playlist.id} {isOwner} />
				<PlaylistRequestBanner playlistId={playlist.id} />
			{/if}

			<PlaylistTrackList
				bind:this={trackList}
				{playlist}
				readonly={!playlist.can_edit}
				{canRequest}
				{isOwner}
				ontrackchange={() => {}}
				onplaylistupdate={handlePlaylistUpdate}
				onsourcechange={handleSourceChange}
				onplaytrack={playFromTrack}
			/>

			{#if playlist.can_edit && !playlist.rotation && playlist.tracks.length > 0}
				<PlaylistSuggestedSongs {playlist} />
			{/if}
		</div>

		{#if isOwner}
			<SharePlaylistModal
				bind:this={shareModal}
				playlistId={playlist.id}
				isPublic={playlist.is_public}
				onsaved={(isPublic) => {
					if (playlist) handlePlaylistUpdate({ ...playlist, is_public: isPublic });
				}}
			/>
		{/if}

		{#if !isOwner}
			<ConfirmDialog
				bind:open={leaveOpen}
				title="Leave playlist"
				icon={LogOut}
				tone="warning"
				confirmLabel="Leave"
				pending={leaveMutation.isPending}
				message="You'll stop seeing {playlist.name} until {playlist.owner_name ??
					'its owner'} shares it with you again."
				onconfirm={leave}
			/>
		{/if}

		<DeletePlaylistModal
			bind:this={deleteModal}
			playlistName={playlist.name}
			{deleting}
			onconfirm={confirmDelete}
		/>
	{/if}
</div>

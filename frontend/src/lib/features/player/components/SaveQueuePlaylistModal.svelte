<!--
	Compact session capture modal ("Save queue as playlist"), lazily loaded by
	QueueList on first click. Captures either the current + upcoming tracks or
	the whole queue session in active play order into a new personal playlist,
	reporting any skipped 30-second previews transparently and preserving a
	created playlist id across partial track-add failures so retrying never
	creates duplicate empty playlists.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { ListPlus, TriangleAlert } from 'lucide-svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
	import { queueDjLabel, queueDjModeChoice } from '$lib/features/player/state/queueDjMode.svelte';
	import {
		defaultSessionTitle,
		mapQueueToPlaylistTracks,
		MAX_PLAYLIST_NAME_LEN,
		PLAYLIST_TRACK_CHUNK_SIZE,
		type QueueSaveScope,
		type TrackInputV3
	} from '$lib/features/player/state/queueToPlaylist';
	import { radioSession } from '$lib/features/player/state/radioSession.svelte';
	import {
		createAddPlaylistTracksV3Mutation,
		createPlaylistV3Mutation
	} from '$lib/features/playlists/queries/PlaylistV3Mutations.svelte';
	import { safeErrorMessage, toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	interface Props {
		open?: boolean;
		onclose?: () => void;
	}

	let { open = $bindable(false), onclose }: Props = $props();

	const formId = $props.id();
	const createPlaylist = createPlaylistV3Mutation();
	const addTracks = createAddPlaylistTracksV3Mutation();
	const integrations = useIntegrationStatus();

	let name = $state('');
	let scope = $state<QueueSaveScope>('upcoming');
	let saving = $state(false);
	let saveError = $state<string | null>(null);
	// Retained when playlist creation succeeded but a track-add batch failed,
	// so retry adds only the remaining tracks and never creates a duplicate.
	let createdPlaylist = $state<{ id: string; name: string } | null>(null);
	let pendingTracks = $state.raw<TrackInputV3[]>([]);
	let nextChunkOffset = $state(0);

	const activeShuffleOrder = $derived(playerStore.shuffleEnabled ? playerStore.shuffleOrder : null);

	const stationLabel = $derived.by(() => {
		if (playerStore.shared?.name) return playerStore.shared.name;
		const radioTitle = radioSession.station?.title?.trim();
		if (radioTitle) return radioTitle;
		if (radioSession.active) return 'Radio station';
		if (integrations.current.sound_analysis && queueDjModeChoice.value !== 'off') {
			return `Queue DJ - ${queueDjLabel(queueDjModeChoice.value)}`;
		}
		return null;
	});

	const upcomingMapped = $derived(
		mapQueueToPlaylistTracks(
			playerStore.queue,
			playerStore.currentIndex,
			'upcoming',
			activeShuffleOrder
		)
	);
	const allMapped = $derived(
		mapQueueToPlaylistTracks(playerStore.queue, playerStore.currentIndex, 'all', activeShuffleOrder)
	);
	const activeMapped = $derived(scope === 'upcoming' ? upcomingMapped : allMapped);

	const upcomingTotal = $derived(upcomingMapped.tracks.length + upcomingMapped.skippedPreviews);
	const allTotal = $derived(allMapped.tracks.length + allMapped.skippedPreviews);
	const scopeOptions = $derived([
		{ value: 'upcoming' as const, label: `Upcoming (${upcomingTotal})` },
		{ value: 'all' as const, label: `All tracks (${allTotal})` }
	]);

	const allPreviews = $derived(
		activeMapped.tracks.length === 0 && activeMapped.skippedPreviews > 0
	);
	const receiptNote = $derived.by(() => {
		const { tracks, skippedPreviews } = activeMapped;
		if (tracks.length === 0 && skippedPreviews > 0) {
			return "30-second previews can't be saved to a playlist";
		}
		if (skippedPreviews > 0) {
			const previews = skippedPreviews === 1 ? 'preview' : 'previews';
			const added = tracks.length === 1 ? 'track' : 'tracks';
			return `${skippedPreviews} ${previews} can't be saved - ${tracks.length} ${added} will be added`;
		}
		if (tracks.length === 0) {
			return 'Queue has no tracks to save';
		}
		const added = tracks.length === 1 ? '1 track' : `${tracks.length} tracks`;
		return playerStore.shuffleEnabled
			? `${added} will be added in shuffled order`
			: `${added} will be added in play order`;
	});

	const canSubmit = $derived(
		!saving &&
			(createdPlaylist !== null
				? nextChunkOffset < pendingTracks.length
				: name.trim().length > 0 && activeMapped.tracks.length > 0)
	);

	// Seed title and reset transient recovery state once each time the modal opens.
	let seeded = false;
	$effect(() => {
		if (!open) {
			seeded = false;
			return;
		}
		if (seeded) return;
		seeded = true;
		name = defaultSessionTitle(new Date(), stationLabel);
		scope = 'upcoming';
		saveError = null;
		createdPlaylist = null;
		pendingTracks = [];
		nextChunkOffset = 0;
	});

	function openSavedPlaylist(playlistId: string): void {
		open = false;
		playerDrawer.sheetOpen = false;
		playerDrawer.open = false;
		onclose?.();
		void goto(withBasePath(`/playlists/${playlistId}`));
	}

	async function handleSave(event?: SubmitEvent): Promise<void> {
		event?.preventDefault();
		if (saving) return;

		const trimmedName = name.trim();
		const tracks = createdPlaylist ? pendingTracks : activeMapped.tracks;
		if (!createdPlaylist && (!trimmedName || tracks.length === 0)) return;

		saving = true;
		saveError = null;
		try {
			let target = createdPlaylist;
			if (!target) {
				const created = await createPlaylist.mutateAsync(trimmedName);
				target = { id: created.id, name: created.name };
				createdPlaylist = target;
				pendingTracks = tracks;
				nextChunkOffset = 0;
			}

			for (
				let start = nextChunkOffset;
				start < pendingTracks.length;
				start += PLAYLIST_TRACK_CHUNK_SIZE
			) {
				await addTracks.mutateAsync({
					id: target.id,
					tracks: pendingTracks.slice(start, start + PLAYLIST_TRACK_CHUNK_SIZE)
				});
				nextChunkOffset = Math.min(start + PLAYLIST_TRACK_CHUNK_SIZE, pendingTracks.length);
			}

			const savedId = target.id;
			const savedName = target.name;
			const savedCount = pendingTracks.length;
			createdPlaylist = null;
			pendingTracks = [];
			nextChunkOffset = 0;
			open = false;
			onclose?.();

			const trackWord = savedCount === 1 ? 'track' : 'tracks';
			toastStore.show({
				message: `Saved "${savedName}" (${savedCount} ${trackWord})`,
				type: 'success',
				action: {
					label: 'Open playlist',
					run: () => {
						playerDrawer.sheetOpen = false;
						playerDrawer.open = false;
						void goto(withBasePath(`/playlists/${savedId}`));
					}
				}
			});
		} catch (error) {
			const fallback = createdPlaylist
				? "Couldn't add all tracks to the playlist"
				: "Couldn't save queue as playlist";
			saveError = safeErrorMessage(error, fallback);
			toastStore.fromError(error, fallback);
		} finally {
			saving = false;
		}
	}
</script>

<Modal
	bind:open
	title="Save queue as playlist"
	icon={ListPlus}
	iconTone="action"
	size="sm"
	focusTitle
	dismissible={!saving}
	{onclose}
>
	<form id={formId} class="flex flex-col gap-4" onsubmit={handleSave}>
		<TextField
			label="Playlist name"
			bind:value={name}
			placeholder="Playlist name"
			maxlength={MAX_PLAYLIST_NAME_LEN}
			disabled={saving || createdPlaylist !== null}
			required
		/>

		<div class="flex flex-col items-start gap-1.5">
			<span class="text-xs font-medium text-muted">Tracks to include</span>
			<SegmentedChoice
				label="Tracks to include"
				options={scopeOptions}
				bind:value={scope}
				size="sm"
				disabled={saving || createdPlaylist !== null}
			/>
		</div>

		<p
			class={[
				'flex items-start gap-2 rounded-field border border-edge bg-base-300 px-3 py-2 font-mono text-xs tabular-nums',
				allPreviews ? 'text-warning' : 'text-muted'
			]}
			role="status"
		>
			{#if allPreviews}
				<TriangleAlert class="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
			{/if}
			<span>{receiptNote}</span>
		</p>

		{#if saveError}
			<div
				role="alert"
				class="flex flex-col gap-2 rounded-field border border-error bg-base-300 px-3 py-2.5 text-xs text-base-content"
			>
				<p class="flex items-start gap-2 font-medium text-error">
					<TriangleAlert class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
					<span>{saveError}</span>
				</p>
				{#if createdPlaylist}
					{@const remaining = pendingTracks.length - nextChunkOffset}
					<p class="text-muted">
						"{createdPlaylist.name}" was created{nextChunkOffset > 0
							? ` with ${nextChunkOffset} ${nextChunkOffset === 1 ? 'track' : 'tracks'} added`
							: ''}. Retry to add the remaining {remaining === 1
							? '1 track'
							: `${remaining} tracks`}.
					</p>
					<div>
						<Button
							variant="outline"
							size="sm"
							href={withBasePath(`/playlists/${createdPlaylist.id}`)}
							class="max-md:min-h-11 pointer-coarse:min-h-11"
							onclick={(event: MouseEvent) => {
								event.preventDefault();
								if (createdPlaylist) openSavedPlaylist(createdPlaylist.id);
							}}
						>
							Open playlist
						</Button>
					</div>
				{/if}
			</div>
		{/if}
	</form>

	{#snippet actions()}
		<Button
			variant="ghost"
			disabled={saving}
			onclick={() => {
				open = false;
				onclose?.();
			}}
		>
			Cancel
		</Button>
		<AsyncButton
			type="submit"
			form={formId}
			variant="primary"
			pending={saving}
			pendingLabel="Saving..."
			disabled={!canSubmit}
		>
			{createdPlaylist ? 'Retry adding tracks' : 'Save playlist'}
		</AsyncButton>
	{/snippet}
</Modal>

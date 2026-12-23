<!--
	What a playlist's missing songs wait for, for its owner and editors: the
	missing songs and albums a press would ask for with an equal outline button
	pair ("Request N songs" and "Request M albums"), live progress while a
	background song-request job resolves tracks, songs with no album found, the
	album finder while it runs, and the Spotify import while it runs or after it
	failed. Shows nothing when none applies.
-->
<script lang="ts">
	import { Download } from 'lucide-svelte';
	import { getPlaylistRequestStateQuery } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import {
		createRequestPlaylistMissingMutation,
		createRequestPlaylistTracksMutation
	} from '$lib/features/playlists/queries/PlaylistV3Mutations.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import {
		anyDownloadChanged,
		anyRequestChanged,
		applyEffects,
		pendingApprovalsChanged,
		playlistChanged,
		userQuotaChanged
	} from '$lib/queries/effects';
	import { toastStore } from '$lib/stores/toast';
	import { createUuid } from '$lib/utils/uuid';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { importLine, pressMessage, trackJobLine, trackPressMessage } from './requestStates';

	interface Props {
		playlistId: string;
	}

	let { playlistId }: Props = $props();

	const stateQuery = getPlaylistRequestStateQuery(
		() => playlistId,
		() => true
	);
	const pressMutation = createRequestPlaylistMissingMutation();
	const tracksMutation = createRequestPlaylistTracksMutation();

	const state = $derived(stateQuery.data);
	const songs = $derived(state?.requestable_songs ?? 0);
	const albums = $derived(state?.requestable_albums ?? 0);
	const noAlbum = $derived(state?.no_album_songs ?? 0);
	const trackJob = $derived(state?.track_request_job ?? null);
	const trackJobRunning = $derived(trackJob?.state === 'running');
	const trackJobFailed = $derived(trackJobLine(state));
	const imported = $derived(importLine(state));
	const shown = $derived(
		songs > 0 ||
			albums > 0 ||
			noAlbum > 0 ||
			Boolean(state?.finding_albums) ||
			imported !== null ||
			trackJob !== null
	);

	// Once the album finder ends, read the playlist again so the albums it
	// found show their covers and links.
	let wasFinding = false;
	$effect(() => {
		const finding = state?.finding_albums ?? false;
		if (wasFinding && !finding) void applyEffects(playlistChanged(authStore.user?.id, playlistId));
		wasFinding = finding;
	});

	// Once a background song-request job ends, refresh playlist rows, requests,
	// downloads, approvals and caller quota so resolved recordings and waiting
	// asks appear.
	let wasRequestingTracks = false;
	$effect(() => {
		const running = trackJobRunning;
		if (wasRequestingTracks && !running) {
			const userId = authStore.user?.id;
			void applyEffects(
				playlistChanged(userId, playlistId),
				anyRequestChanged(),
				anyDownloadChanged(),
				pendingApprovalsChanged(userId),
				...(userId ? [userQuotaChanged(userId)] : [])
			);
		}
		wasRequestingTracks = running;
	});

	async function pressAlbums() {
		try {
			const result = await pressMutation.mutateAsync({
				playlistId,
				idempotencyKey: createUuid()
			});
			toastStore.show({ message: pressMessage(result), type: 'success' });
		} catch (error) {
			toastStore.show({
				message:
					error instanceof Error && error.message ? error.message : "Couldn't ask for those albums",
				type: 'error'
			});
		}
	}

	async function pressTracks() {
		try {
			const result = await tracksMutation.mutateAsync({
				playlistId,
				idempotencyKey: createUuid()
			});
			toastStore.show({ message: trackPressMessage(result), type: 'success' });
		} catch (error) {
			toastStore.show({
				message:
					error instanceof Error && error.message ? error.message : "Couldn't ask for those songs",
				type: 'error'
			});
		}
	}
</script>

{#if shown}
	<Card variant="note" padding="sm">
		<div class="flex flex-wrap items-center gap-x-4 gap-y-3">
			<div class="flex min-w-0 flex-1 basis-48 flex-col gap-1 text-sm">
				{#if trackJob?.state === 'running'}
					<p class="font-medium">
						Requesting <span class="font-mono tabular-nums">{trackJob.total}</span>
						{trackJob.total === 1 ? 'song' : 'songs'}...
					</p>
					<p class="text-muted">
						<span class="font-mono tabular-nums">{trackJob.resolved}</span> of
						<span class="font-mono tabular-nums">{trackJob.total}</span> checked - you can leave this
						page
					</p>
				{:else if songs > 0 && albums > 0}
					<p class="font-medium">
						<span class="font-mono tabular-nums">{songs}</span> missing
						{songs === 1 ? 'song' : 'songs'} across
						<span class="font-mono tabular-nums">{albums}</span>
						{albums === 1 ? 'album' : 'albums'}
					</p>
				{:else if songs > 0}
					<p class="font-medium">
						<span class="font-mono tabular-nums">{songs}</span> missing
						{songs === 1 ? 'song' : 'songs'}
					</p>
					<p class="text-muted">
						{songs === 1 ? 'Its album is' : 'Their albums are'} partly in the library
					</p>
				{:else if albums > 0}
					<p class="font-medium">
						<span class="font-mono tabular-nums">{albums}</span>
						{albums === 1 ? 'album' : 'albums'} to request
					</p>
				{/if}
				{#if noAlbum > 0}
					<p class="text-muted">
						<span class="font-mono tabular-nums">{noAlbum}</span>
						{noAlbum === 1 ? 'song has' : 'songs have'} no album found yet
					</p>
				{/if}
				{#if state?.finding_albums}
					<p class="text-muted">Finding albums...</p>
				{/if}
				{#if trackJobFailed}
					<p class="text-muted">{trackJobFailed}</p>
				{/if}
				{#if imported}
					<p class="text-muted">{imported}</p>
				{/if}
			</div>
			{#if !trackJobRunning && (songs > 0 || albums > 0)}
				<div
					class="flex flex-wrap items-center gap-2 max-sm:w-full max-sm:flex-col max-sm:items-stretch"
				>
					{#if songs > 0}
						<Button
							variant="outline"
							size="display-sm"
							class="max-sm:w-full"
							icon={Download}
							loading={tracksMutation.isPending}
							disabled={pressMutation.isPending}
							onclick={() => void pressTracks()}
						>
							Request {songs === 1 ? 'song' : `${songs} songs`}
						</Button>
					{/if}
					{#if albums > 0}
						<Button
							variant="outline"
							size="display-sm"
							class="max-sm:w-full"
							icon={Download}
							loading={pressMutation.isPending}
							disabled={tracksMutation.isPending}
							onclick={() => void pressAlbums()}
						>
							Request {albums === 1 ? 'album' : `${albums} albums`}
						</Button>
					{/if}
				</div>
			{/if}
		</div>
	</Card>
{/if}
